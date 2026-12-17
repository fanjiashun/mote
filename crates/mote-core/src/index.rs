use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone};
use rusqlite::{params, params_from_iter, types::Value, Connection, OpenFlags, OptionalExtension};

use crate::embedder::{
    decode_vector_le, dot_product, encode_vector_le, l2_normalize, rrf_fuse, Embedder,
};
use crate::error::Result;
use crate::model::{
    ListNotesFilter, MatchKind, NoteMeta, NoteSummary, RelatedNote, RelatedNotesResult, SearchHit,
    SearchMode, SearchQuery, StreamCard, StreamPage, StreamQuery, TaxonomyOverview, TimelineMonth,
    TitleSource, TopicInfo,
};
use crate::organize::{is_placeholder_topic, truncate_chars};
use crate::storage::sha256_hex;
use crate::tokenizer::{tokenize_for_index, tokenize_for_query};

/// 单飞加载锁：避免只读连接池并发失效时多个线程同时全量扫描 `note_embeddings` 引发缓存击穿
static VECTOR_CACHE_LOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn vector_cache_load_lock() -> &'static Mutex<()> {
    VECTOR_CACHE_LOAD_LOCK.get_or_init(|| Mutex::new(()))
}

const MAX_AUX_VECTOR_CACHE_ENTRIES: usize = 4096;
const MAX_FTS_QUERY_TOKENS: usize = 32;
const MAX_INCREMENTAL_VEC_REV_GAP: i64 = 256;

/// 向量缓存行级元数据位标志（用于语义/混合检索零 SQL 回表位过滤）：
pub const NOTE_FLAG_IMAGE: u8 = 1 << 0;
pub const NOTE_FLAG_CODE: u8 = 1 << 1;
pub const NOTE_FLAG_TODO: u8 = 1 << 2;
pub const NOTE_FLAG_LINK: u8 = 1 << 3;
pub const NOTE_FLAG_AUDIO: u8 = 1 << 4;

#[inline]
pub fn pack_note_flags(
    has_image: bool,
    has_code: bool,
    has_todo: bool,
    has_link: bool,
    has_audio: bool,
) -> u8 {
    (has_image as u8)
        | ((has_code as u8) << 1)
        | ((has_todo as u8) << 2)
        | ((has_link as u8) << 3)
        | ((has_audio as u8) << 4)
}

/// 常驻内存连续向量矩阵缓存：
/// - 扁平行存储 `data`（第 i 篇笔记位于 `data[i*dims .. (i+1)*dims]`）
/// - 同步缓存 `flags_by_row`、`updated_at_ms_by_row` 与 `tags_lc_by_row`，让带特征/主题/时间过滤的混合检索完全跳过 SQLite ID 集查询与 HashSet 分配
/// - 同步增量维护 `centroid_sums` 与 `centroids_arc`，实现单篇更新 O(1) 质心维护与零拷贝读取
/// - 内嵌 `aux_vectors`（带容量上限）缓存纠偏样本与候选流名向量
#[derive(Debug, Default)]
pub struct VectorMatrixCache {
    pub model_id: String,
    pub dims: usize,
    pub data: Vec<f32>,
    pub ids: Vec<String>,
    pub id_to_row: HashMap<String, usize>,
    pub topics_by_row: Vec<Vec<String>>,
    pub locked_by_row: Vec<bool>,
    pub centroids: HashMap<String, Vec<f32>>,
    pub centroids_dirty: bool,
    pub loaded: bool,
    pub db_rev: i64,
    pub aux_vectors: HashMap<(String, String), (String, Vec<f32>)>,
    /// 行级特征位标志（image/code/todo/link/audio）
    flags_by_row: Vec<u8>,
    /// 行级更新毫秒时间戳（用于 since/until 零 SQL 过滤）
    updated_at_ms_by_row: Vec<i64>,
    /// 行级小写标签列表（用于 tag 零 SQL 过滤）
    tags_lc_by_row: Vec<Vec<String>>,
    /// 各主题未归一化向量和 + 计数，用于 O(1) 增量质心维护
    centroid_sums: HashMap<String, (Vec<f32>, usize)>,
    /// 供 `load_topic_centroids_arc` 零拷贝读取的质心快照
    centroids_arc: Arc<HashMap<String, Vec<f32>>>,
}

impl VectorMatrixCache {
    pub fn clear_matrix(&mut self) {
        self.dims = 0;
        self.data.clear();
        self.ids.clear();
        self.id_to_row.clear();
        self.topics_by_row.clear();
        self.locked_by_row.clear();
        self.flags_by_row.clear();
        self.updated_at_ms_by_row.clear();
        self.tags_lc_by_row.clear();
        self.centroids.clear();
        self.centroid_sums.clear();
        self.centroids_arc = Arc::new(HashMap::new());
        self.centroids_dirty = false;
        self.loaded = false;
    }

    fn apply_centroid_delta(
        &mut self,
        topics: &[String],
        vec: &[f32],
        add: bool,
        affected: &mut HashSet<String>,
    ) {
        if self.dims == 0 || vec.len() != self.dims || topics.is_empty() {
            return;
        }
        for topic in topics {
            if topic.is_empty() {
                continue;
            }
            if add {
                let entry = self
                    .centroid_sums
                    .entry(topic.clone())
                    .or_insert_with(|| (vec![0.0f32; self.dims], 0));
                for (acc, &v) in entry.0.iter_mut().zip(vec.iter()) {
                    *acc += v;
                }
                entry.1 += 1;
                affected.insert(topic.clone());
            } else if let Some(entry) = self.centroid_sums.get_mut(topic) {
                if entry.1 <= 1 {
                    self.centroid_sums.remove(topic);
                } else {
                    for (acc, &v) in entry.0.iter_mut().zip(vec.iter()) {
                        *acc -= v;
                    }
                    entry.1 -= 1;
                }
                affected.insert(topic.clone());
            }
        }
    }

    fn refresh_affected_centroids(&mut self, affected: &HashSet<String>) {
        if affected.is_empty() {
            return;
        }
        for topic in affected {
            if let Some((sum_vec, count)) = self.centroid_sums.get(topic) {
                if *count > 0 {
                    let mut norm_vec = sum_vec.clone();
                    let inv = 1.0 / (*count as f32);
                    for v in &mut norm_vec {
                        *v *= inv;
                    }
                    l2_normalize(&mut norm_vec);
                    self.centroids.insert(topic.clone(), norm_vec);
                    continue;
                }
            }
            self.centroids.remove(topic);
        }
        self.centroids_arc = Arc::new(self.centroids.clone());
    }

    pub fn upsert_row(&mut self, id: &str, vec: &[f32], topics: Vec<String>, locked: bool) {
        self.upsert_row_full(id, vec, topics, locked, 0, 0, Vec::new());
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_row_full(
        &mut self,
        id: &str,
        vec: &[f32],
        topics: Vec<String>,
        locked: bool,
        flags: u8,
        updated_at_ms: i64,
        tags_lc: Vec<String>,
    ) {
        if vec.is_empty() {
            return;
        }
        if !self.loaded {
            return;
        }
        if self.dims == 0 {
            self.dims = vec.len();
        } else if self.dims != vec.len() {
            self.loaded = false;
            return;
        }

        let incremental = !self.centroids_dirty;
        let mut affected = HashSet::new();

        if let Some(&row) = self.id_to_row.get(id) {
            let start = row * self.dims;
            if incremental {
                let old_topics = self.topics_by_row[row].clone();
                let old_vec = self.data[start..start + self.dims].to_vec();
                self.apply_centroid_delta(&old_topics, &old_vec, false, &mut affected);
            }
            self.data[start..start + self.dims].copy_from_slice(vec);
            self.topics_by_row[row] = topics.clone();
            self.locked_by_row[row] = locked;
            if row < self.flags_by_row.len() {
                self.flags_by_row[row] = flags;
            }
            if row < self.updated_at_ms_by_row.len() {
                self.updated_at_ms_by_row[row] = updated_at_ms;
            }
            if row < self.tags_lc_by_row.len() {
                self.tags_lc_by_row[row] = tags_lc;
            }
            if incremental {
                self.apply_centroid_delta(&topics, vec, true, &mut affected);
                self.refresh_affected_centroids(&affected);
            }
        } else {
            let row = self.ids.len();
            self.ids.push(id.to_string());
            self.id_to_row.insert(id.to_string(), row);
            self.data.extend_from_slice(vec);
            self.topics_by_row.push(topics.clone());
            self.locked_by_row.push(locked);
            self.flags_by_row.push(flags);
            self.updated_at_ms_by_row.push(updated_at_ms);
            self.tags_lc_by_row.push(tags_lc);
            if incremental {
                self.apply_centroid_delta(&topics, vec, true, &mut affected);
                self.refresh_affected_centroids(&affected);
            }
        }
    }

    pub fn remove_row(&mut self, id: &str) {
        if !self.loaded {
            return;
        }
        let Some(row) = self.id_to_row.remove(id) else {
            return;
        };
        let incremental = !self.centroids_dirty;
        let mut affected = HashSet::new();
        if incremental {
            let old_topics = self.topics_by_row[row].clone();
            let old_vec = self.data[row * self.dims..(row + 1) * self.dims].to_vec();
            self.apply_centroid_delta(&old_topics, &old_vec, false, &mut affected);
        }

        let last_row = self.ids.len() - 1;
        if row != last_row {
            let last_id = self.ids[last_row].clone();
            let dst_start = row * self.dims;
            let src_start = last_row * self.dims;
            self.data
                .copy_within(src_start..src_start + self.dims, dst_start);
            self.ids[row] = last_id.clone();
            self.topics_by_row.swap(row, last_row);
            self.locked_by_row.swap(row, last_row);
            if last_row < self.flags_by_row.len() {
                self.flags_by_row.swap(row, last_row);
            }
            if last_row < self.updated_at_ms_by_row.len() {
                self.updated_at_ms_by_row.swap(row, last_row);
            }
            if last_row < self.tags_lc_by_row.len() {
                self.tags_lc_by_row.swap(row, last_row);
            }
            self.id_to_row.insert(last_id, row);
        }
        self.ids.pop();
        self.topics_by_row.pop();
        self.locked_by_row.pop();
        self.flags_by_row.pop();
        self.updated_at_ms_by_row.pop();
        self.tags_lc_by_row.pop();
        self.data.truncate(self.ids.len() * self.dims);

        if incremental {
            self.refresh_affected_centroids(&affected);
        }
    }

    #[inline]
    pub fn row_matches_search_filter(&self, row: usize, q: &SearchQuery) -> bool {
        let flags = self.flags_by_row.get(row).copied().unwrap_or(0);
        if let Some(v) = q.has_image {
            if ((flags & NOTE_FLAG_IMAGE) != 0) != v {
                return false;
            }
        }
        if let Some(v) = q.has_code {
            if ((flags & NOTE_FLAG_CODE) != 0) != v {
                return false;
            }
        }
        if let Some(v) = q.has_todo {
            if ((flags & NOTE_FLAG_TODO) != 0) != v {
                return false;
            }
        }
        if let Some(v) = q.has_link {
            if ((flags & NOTE_FLAG_LINK) != 0) != v {
                return false;
            }
        }
        if let Some(since) = q.since {
            let ms = self.updated_at_ms_by_row.get(row).copied().unwrap_or(0);
            if ms < since.timestamp_millis() {
                return false;
            }
        }
        if let Some(until) = q.until {
            let ms = self.updated_at_ms_by_row.get(row).copied().unwrap_or(0);
            if ms > until.timestamp_millis() {
                return false;
            }
        }
        if q.uncategorized_only && !self.topics_by_row[row].is_empty() {
            return false;
        }
        if let Some(ref topic) = q.topic {
            if !self.topics_by_row[row].iter().any(|t| t == topic) {
                return false;
            }
        }
        if let Some(ref tag) = q.tag {
            let tag_lc = tag.to_lowercase();
            let tags = &self.tags_lc_by_row[row];
            if !tags.iter().any(|t| t == &tag_lc) {
                return false;
            }
        }
        true
    }

    #[inline]
    pub fn row_matches_stream_filter(&self, row: usize, q: &StreamQuery) -> bool {
        let flags = self.flags_by_row.get(row).copied().unwrap_or(0);
        if let Some(v) = q.has_image {
            if ((flags & NOTE_FLAG_IMAGE) != 0) != v {
                return false;
            }
        }
        if let Some(v) = q.has_code {
            if ((flags & NOTE_FLAG_CODE) != 0) != v {
                return false;
            }
        }
        if let Some(v) = q.has_todo {
            if ((flags & NOTE_FLAG_TODO) != 0) != v {
                return false;
            }
        }
        if let Some(v) = q.has_link {
            if ((flags & NOTE_FLAG_LINK) != 0) != v {
                return false;
            }
        }
        if q.uncategorized_only && !self.topics_by_row[row].is_empty() {
            return false;
        }
        if let Some(ref topic) = q.topic {
            if !self.topics_by_row[row].iter().any(|t| t == topic) {
                return false;
            }
        }
        if let Some(ref tag) = q.tag {
            let tag_lc = tag.to_lowercase();
            let tags = &self.tags_lc_by_row[row];
            if !tags.iter().any(|t| t == &tag_lc) {
                return false;
            }
        }
        true
    }

    pub fn update_row_meta(&mut self, id: &str, topics: Vec<String>, locked: bool) {
        if !self.loaded {
            return;
        }
        if let Some(&row) = self.id_to_row.get(id) {
            let topics_changed = self.topics_by_row[row] != topics;
            if topics_changed && !self.centroids_dirty {
                let mut affected = HashSet::new();
                let old_topics = self.topics_by_row[row].clone();
                let row_vec = self.data[row * self.dims..(row + 1) * self.dims].to_vec();
                self.apply_centroid_delta(&old_topics, &row_vec, false, &mut affected);
                self.topics_by_row[row] = topics.clone();
                self.apply_centroid_delta(&topics, &row_vec, true, &mut affected);
                self.refresh_affected_centroids(&affected);
            } else {
                self.topics_by_row[row] = topics;
                if topics_changed {
                    self.centroids_dirty = true;
                }
            }
            self.locked_by_row[row] = locked;
        }
    }

    pub fn update_row_meta_deferred(&mut self, id: &str, topics: Vec<String>, locked: bool) {
        if !self.loaded {
            return;
        }
        if let Some(&row) = self.id_to_row.get(id) {
            if self.topics_by_row[row] != topics {
                self.topics_by_row[row] = topics;
                self.centroids_dirty = true;
            }
            self.locked_by_row[row] = locked;
        }
    }

    pub fn rebuild_centroids_if_dirty(&mut self) {
        if !self.centroids_dirty {
            return;
        }
        self.centroids.clear();
        self.centroid_sums.clear();
        if self.dims == 0 || self.ids.is_empty() {
            self.centroids_arc = Arc::new(HashMap::new());
            self.centroids_dirty = false;
            return;
        }

        let dims = self.dims;
        let mut sums: HashMap<String, (Vec<f32>, usize)> = HashMap::new();
        for row in 0..self.ids.len() {
            let topics = &self.topics_by_row[row];
            if topics.is_empty() {
                continue;
            }
            let row_vec = &self.data[row * dims..(row + 1) * dims];
            for topic in topics {
                if topic.is_empty() {
                    continue;
                }
                let entry = sums
                    .entry(topic.clone())
                    .or_insert_with(|| (vec![0.0f32; dims], 0));
                for (acc, &v) in entry.0.iter_mut().zip(row_vec.iter()) {
                    *acc += v;
                }
                entry.1 += 1;
            }
        }

        self.centroids.reserve(sums.len());
        for (topic, (sum_vec, count)) in &sums {
            if *count > 0 {
                let mut norm_vec = sum_vec.clone();
                let inv = 1.0 / (*count as f32);
                for v in &mut norm_vec {
                    *v *= inv;
                }
                l2_normalize(&mut norm_vec);
                self.centroids.insert(topic.clone(), norm_vec);
            }
        }
        self.centroid_sums = sums;
        self.centroids_arc = Arc::new(self.centroids.clone());
        self.centroids_dirty = false;
    }
}

pub type SharedVectorCache = Arc<RwLock<VectorMatrixCache>>;

pub fn new_shared_vector_cache() -> SharedVectorCache {
    Arc::new(RwLock::new(VectorMatrixCache::default()))
}

/// 批量重索引入库条目（未预分词，向后兼容）
pub struct BatchNoteItem<'a> {
    pub meta: &'a NoteMeta,
    pub body: &'a str,
    pub transcript_text: &'a str,
    pub content_hash: &'a str,
    pub in_trash: bool,
    pub embedding: Option<&'a [f32]>,
}

/// 预分词后的高速批量重索引入库条目（分词与向量化均在 SQLite 写事务外并行完成）
pub struct PreTokenizedBatchItem<'a> {
    pub meta: &'a NoteMeta,
    pub body: &'a str,
    pub transcript_text: &'a str,
    pub content_hash: &'a str,
    pub in_trash: bool,
    pub embedding: Option<&'a [f32]>,
    pub title_tok: String,
    pub summary_tok: String,
    pub topics_tok: String,
    pub tags_tok: String,
    pub body_tok: String,
}

fn created_ym_from_ms(ms: i64, fallback_rfc3339: &str) -> String {
    if let Some(dt) = DateTime::from_timestamp_millis(ms) {
        return dt.with_timezone(&Local).format("%Y-%m").to_string();
    }
    if fallback_rfc3339.len() >= 7 {
        fallback_rfc3339[..7].to_string()
    } else {
        String::new()
    }
}

/// 构造用于向量语义编码的正文摘要文本：
/// 故意**不包含 `meta.topics`**，彻底解耦主题分类与内容向量，确保重洗/删流/改名流完全无需重算向量。
pub fn build_embed_text(meta: &NoteMeta, body: &str, transcript_text: &str) -> String {
    let title_part = if !meta.title.is_empty()
        && !(meta.title_source == TitleSource::Auto && is_placeholder_topic(&meta.title))
        && !body.contains(&meta.title)
    {
        meta.title.as_str()
    } else {
        ""
    };
    let transcript_excerpt: String = if transcript_text.trim().is_empty() {
        String::new()
    } else {
        transcript_text.chars().take(1500).collect()
    };
    format!(
        "{}\n{}\n{}\n{}",
        title_part,
        meta.tags.join(" "),
        body,
        transcript_excerpt
    )
}

pub struct IndexDb {
    conn: Connection,
    vector_cache: SharedVectorCache,
    read_only: bool,
}

impl IndexDb {
    /// 打开或初始化 SQLite 索引库（带独立常驻向量缓存）：
    /// 强制 WAL 模式 + busy_timeout=5000ms，支持 GUI / CLI / MCP 多进程安全并发读写
    pub fn open(db_path: &Path) -> Result<Self> {
        Self::open_with_cache(db_path, new_shared_vector_cache())
    }

    /// 打开或初始化 SQLite 索引库并共享外部常驻向量缓存
    pub fn open_with_cache(db_path: &Path, cache: SharedVectorCache) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;
            PRAGMA foreign_keys = ON;
            PRAGMA cache_size = -16000;
            PRAGMA temp_store = MEMORY;
            PRAGMA mmap_size = 268435456;
            ",
        )?;

        let db = Self {
            conn,
            vector_cache: cache,
            read_only: false,
        };
        db.init_schema()?;
        Ok(db)
    }

    /// 只读模式打开 SQLite 索引库（供 Tauri 只读连接池并发服务读请求，彻底摆脱写锁阻塞）
    pub fn open_read_only(db_path: &Path, cache: SharedVectorCache) -> Result<Self> {
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch(
            "
            PRAGMA query_only = ON;
            PRAGMA busy_timeout = 5000;
            PRAGMA cache_size = -16000;
            PRAGMA temp_store = MEMORY;
            PRAGMA mmap_size = 268435456;
            ",
        )?;
        Ok(Self {
            conn,
            vector_cache: cache,
            read_only: true,
        })
    }

    pub fn vector_cache(&self) -> SharedVectorCache {
        Arc::clone(&self.vector_cache)
    }

    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS notes_meta (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                title_source TEXT NOT NULL,
                summary TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL DEFAULT 0,
                updated_at_ms INTEGER NOT NULL DEFAULT 0,
                created_ym TEXT NOT NULL DEFAULT '',
                deleted_at TEXT,
                version INTEGER NOT NULL,
                topics_json TEXT NOT NULL,
                topics_locked INTEGER NOT NULL DEFAULT 0,
                tags_json TEXT NOT NULL,
                has_image INTEGER NOT NULL DEFAULT 0,
                has_code INTEGER NOT NULL DEFAULT 0,
                has_todo INTEGER NOT NULL DEFAULT 0,
                has_link INTEGER NOT NULL DEFAULT 0,
                has_audio INTEGER NOT NULL DEFAULT 0,
                recording_count INTEGER NOT NULL DEFAULT 0,
                body_raw TEXT NOT NULL,
                transcript_text TEXT NOT NULL DEFAULT '',
                content_hash TEXT NOT NULL,
                in_trash INTEGER NOT NULL DEFAULT 0,
                last_touched_at TEXT,
                touch_count INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS note_topics (
                note_id TEXT NOT NULL,
                topic TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL DEFAULT 0,
                in_trash INTEGER NOT NULL DEFAULT 0,
                flags INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (topic, note_id),
                FOREIGN KEY(note_id) REFERENCES notes_meta(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_note_topics_note ON note_topics(note_id);

            CREATE TABLE IF NOT EXISTS note_tags (
                note_id TEXT NOT NULL,
                tag_lc TEXT NOT NULL,
                tag_raw TEXT NOT NULL,
                PRIMARY KEY (tag_lc, note_id),
                FOREIGN KEY(note_id) REFERENCES notes_meta(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_note_tags_note ON note_tags(note_id);

            CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
                note_id UNINDEXED,
                title_tok,
                summary_tok,
                topics_tok,
                tags_tok,
                body_tok
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS notes_topics_fts USING fts5(
                note_id UNINDEXED,
                topics_tok
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS notes_trigram USING fts5(
                title,
                body_text,
                tokenize = 'trigram'
            );

            CREATE TABLE IF NOT EXISTS note_embeddings (
                note_id TEXT PRIMARY KEY,
                model_id TEXT NOT NULL,
                dims INTEGER NOT NULL,
                vector BLOB NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY(note_id) REFERENCES notes_meta(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS auxiliary_embeddings (
                cache_key TEXT NOT NULL,
                model_id TEXT NOT NULL,
                text_hash TEXT NOT NULL,
                vector BLOB NOT NULL,
                PRIMARY KEY (cache_key, model_id)
            );

            CREATE TABLE IF NOT EXISTS index_meta (
                key TEXT PRIMARY KEY,
                val INTEGER NOT NULL DEFAULT 0
            );
            INSERT OR IGNORE INTO index_meta (key, val) VALUES ('vec_rev', 1);

            CREATE TABLE IF NOT EXISTS vec_changelog (
                rev INTEGER PRIMARY KEY,
                note_id TEXT NOT NULL,
                op TEXT NOT NULL
            );
            ",
        )?;
        self.migrate_schema()?;
        Ok(())
    }

    /// 兼容旧版 index.db：幂等补充缺失列、毫秒时间戳、`created_ym`、关联表、FTS rowid 对齐与新索引
    fn migrate_schema(&self) -> Result<()> {
        let mut stmt = self.conn.prepare("PRAGMA table_info(notes_meta)")?;
        let cols: HashSet<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        if !cols.contains("last_touched_at") {
            self.conn
                .execute("ALTER TABLE notes_meta ADD COLUMN last_touched_at TEXT", [])?;
            self.conn.execute(
                "UPDATE notes_meta SET last_touched_at = updated_at WHERE last_touched_at IS NULL",
                [],
            )?;
        }
        if !cols.contains("touch_count") {
            self.conn.execute(
                "ALTER TABLE notes_meta ADD COLUMN touch_count INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !cols.contains("has_audio") {
            self.conn.execute(
                "ALTER TABLE notes_meta ADD COLUMN has_audio INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !cols.contains("recording_count") {
            self.conn.execute(
                "ALTER TABLE notes_meta ADD COLUMN recording_count INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !cols.contains("transcript_text") {
            self.conn.execute(
                "ALTER TABLE notes_meta ADD COLUMN transcript_text TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        if !cols.contains("created_at_ms") {
            self.conn.execute(
                "ALTER TABLE notes_meta ADD COLUMN created_at_ms INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !cols.contains("updated_at_ms") {
            self.conn.execute(
                "ALTER TABLE notes_meta ADD COLUMN updated_at_ms INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !cols.contains("created_ym") {
            self.conn.execute(
                "ALTER TABLE notes_meta ADD COLUMN created_ym TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }

        // 回填旧行的毫秒时间戳与 created_ym
        let needs_ms_backfill: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM notes_meta WHERE created_at_ms = 0 OR updated_at_ms = 0 OR created_ym = ''",
            [],
            |r| r.get(0),
        )?;
        if needs_ms_backfill > 0 {
            let rows_to_fix: Vec<(String, String, String, i64, i64)> = {
                let mut s = self.conn.prepare(
                    "SELECT id, created_at, updated_at, created_at_ms, updated_at_ms
                     FROM notes_meta
                     WHERE created_at_ms = 0 OR updated_at_ms = 0 OR created_ym = ''",
                )?;
                let iter = s.query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?;
                iter.filter_map(|r| r.ok()).collect()
            };
            self.conn.execute_batch("BEGIN IMMEDIATE;")?;
            let tx_res = (|| -> Result<()> {
                let mut upd = self.conn.prepare(
                    "UPDATE notes_meta SET created_at_ms = ?2, updated_at_ms = ?3, created_ym = ?4 WHERE id = ?1",
                )?;
                for (id, c_str, u_str, old_c_ms, old_u_ms) in rows_to_fix {
                    let c_ms = if old_c_ms != 0 {
                        old_c_ms
                    } else {
                        DateTime::parse_from_rfc3339(&c_str)
                            .map(|d| d.timestamp_millis())
                            .unwrap_or(0)
                    };
                    let u_ms = if old_u_ms != 0 {
                        old_u_ms
                    } else {
                        DateTime::parse_from_rfc3339(&u_str)
                            .map(|d| d.timestamp_millis())
                            .unwrap_or(c_ms)
                    };
                    let ym = created_ym_from_ms(c_ms, &c_str);
                    upd.execute(params![id, c_ms, u_ms, ym])?;
                }
                Ok(())
            })();
            match tx_res {
                Ok(()) => self.conn.execute_batch("COMMIT;")?,
                Err(e) => {
                    let _ = self.conn.execute_batch("ROLLBACK;");
                    return Err(e);
                }
            }
        }

        // 清理已废弃的字符串时间索引，减少写入放大；补建覆盖索引与稀疏特征部分索引
        self.conn.execute_batch(
            "
            DROP INDEX IF EXISTS idx_notes_updated;
            DROP INDEX IF EXISTS idx_notes_created;
            CREATE INDEX IF NOT EXISTS idx_notes_stream_cursor
                ON notes_meta(in_trash, created_at_ms DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_notes_updated_ms
                ON notes_meta(in_trash, updated_at_ms DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_notes_created_ym
                ON notes_meta(in_trash, created_ym DESC, created_at_ms DESC);
            CREATE INDEX IF NOT EXISTS idx_notes_has_todo
                ON notes_meta(created_at_ms DESC, id DESC) WHERE in_trash = 0 AND has_todo = 1;
            CREATE INDEX IF NOT EXISTS idx_notes_has_image
                ON notes_meta(created_at_ms DESC, id DESC) WHERE in_trash = 0 AND has_image = 1;
            CREATE INDEX IF NOT EXISTS idx_notes_has_code
                ON notes_meta(created_at_ms DESC, id DESC) WHERE in_trash = 0 AND has_code = 1;
            CREATE INDEX IF NOT EXISTS idx_notes_has_link
                ON notes_meta(created_at_ms DESC, id DESC) WHERE in_trash = 0 AND has_link = 1;
            CREATE INDEX IF NOT EXISTS idx_notes_has_audio
                ON notes_meta(created_at_ms DESC, id DESC) WHERE in_trash = 0 AND has_audio = 1;
            ",
        )?;

        // 回填 note_topics 与 note_tags 关联表（仅老库迁移一次）
        let assoc_migrated: i64 = self
            .conn
            .query_row(
                "SELECT val FROM index_meta WHERE key = 'assoc_migrated'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);

        if assoc_migrated == 0 {
            let meta_count: i64 =
                self.conn
                    .query_row("SELECT COUNT(*) FROM notes_meta", [], |r| r.get(0))?;
            if meta_count > 0 {
                let rows: Vec<(String, String, String)> = {
                    let mut s = self
                        .conn
                        .prepare("SELECT id, topics_json, tags_json FROM notes_meta")?;
                    let iter = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                    iter.filter_map(|r| r.ok()).collect()
                };
                self.conn.execute_batch("BEGIN IMMEDIATE;")?;
                let tx_res = (|| -> Result<()> {
                    let mut ins_topic = self.conn.prepare(
                        "INSERT OR IGNORE INTO note_topics (note_id, topic) VALUES (?1, ?2)",
                    )?;
                    let mut ins_tag = self.conn.prepare(
                        "INSERT OR IGNORE INTO note_tags (note_id, tag_lc, tag_raw) VALUES (?1, ?2, ?3)",
                    )?;
                    for (id, topics_json, tags_json) in rows {
                        let topics: Vec<String> =
                            serde_json::from_str(&topics_json).unwrap_or_default();
                        for topic in topics {
                            let t = topic.trim();
                            if !t.is_empty() {
                                ins_topic.execute(params![id, t])?;
                            }
                        }
                        let tags: Vec<String> =
                            serde_json::from_str(&tags_json).unwrap_or_default();
                        for tag in tags {
                            let t = tag.trim();
                            if !t.is_empty() {
                                ins_tag.execute(params![id, t.to_lowercase(), t])?;
                            }
                        }
                    }
                    self.conn.execute(
                        "INSERT OR REPLACE INTO index_meta (key, val) VALUES ('assoc_migrated', 1)",
                        [],
                    )?;
                    Ok(())
                })();
                match tx_res {
                    Ok(()) => self.conn.execute_batch("COMMIT;")?,
                    Err(e) => {
                        let _ = self.conn.execute_batch("ROLLBACK;");
                        return Err(e);
                    }
                }
            } else {
                self.conn.execute(
                    "INSERT OR REPLACE INTO index_meta (key, val) VALUES ('assoc_migrated', 1)",
                    [],
                )?;
            }
        }

        // note_topics 反范式覆盖列迁移（让 topic + feature 过滤分页与 COUNT(*) 直接走覆盖索引，无需回表扫万行）
        {
            let mut stmt_nt = self.conn.prepare("PRAGMA table_info(note_topics)")?;
            let nt_cols: HashSet<String> = stmt_nt
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(|r| r.ok())
                .collect();
            drop(stmt_nt);

            let mut need_nt_backfill = false;
            if !nt_cols.contains("created_at_ms") {
                self.conn.execute(
                    "ALTER TABLE note_topics ADD COLUMN created_at_ms INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
                need_nt_backfill = true;
            }
            if !nt_cols.contains("in_trash") {
                self.conn.execute(
                    "ALTER TABLE note_topics ADD COLUMN in_trash INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
                need_nt_backfill = true;
            }
            if !nt_cols.contains("flags") {
                self.conn.execute(
                    "ALTER TABLE note_topics ADD COLUMN flags INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
                need_nt_backfill = true;
            }
            if need_nt_backfill {
                self.conn.execute(
                    "UPDATE note_topics
                     SET created_at_ms = COALESCE((SELECT m.created_at_ms FROM notes_meta m WHERE m.id = note_topics.note_id), 0),
                         in_trash = COALESCE((SELECT m.in_trash FROM notes_meta m WHERE m.id = note_topics.note_id), 0),
                         flags = COALESCE((SELECT (m.has_image | (m.has_code << 1) | (m.has_todo << 2) | (m.has_link << 3) | (m.has_audio << 4)) FROM notes_meta m WHERE m.id = note_topics.note_id), 0)",
                    [],
                )?;
            }
            self.conn.execute_batch(
                "
                CREATE INDEX IF NOT EXISTS idx_note_topics_stream
                    ON note_topics(topic, in_trash, created_at_ms DESC, note_id DESC, flags);
                ",
            )?;
        }

        // FTS v2 迁移：将 notes_fts / notes_topics_fts / notes_trigram 严格对齐到 notes_meta.rowid（仅老库执行一次）
        let fts_v2_migrated: i64 = self
            .conn
            .query_row(
                "SELECT val FROM index_meta WHERE key = 'fts_v2_migrated'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);

        if fts_v2_migrated == 0 {
            let active_count: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM notes_meta WHERE in_trash = 0",
                [],
                |r| r.get(0),
            )?;
            if active_count > 0 {
                let rows: Vec<(i64, String, String, String, String, String, String, String)> = {
                    let mut s = self.conn.prepare(
                        "SELECT rowid, id, title, summary, topics_json, tags_json, body_raw, transcript_text
                         FROM notes_meta WHERE in_trash = 0",
                    )?;
                    let iter = s.query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    })?;
                    iter.filter_map(|r| r.ok()).collect()
                };
                self.conn.execute_batch("BEGIN IMMEDIATE;")?;
                let tx_res = (|| -> Result<()> {
                    self.conn.execute_batch(
                        "
                        DELETE FROM notes_fts;
                        DELETE FROM notes_topics_fts;
                        DELETE FROM notes_trigram;
                        ",
                    )?;
                    let mut ins_fts = self.conn.prepare(
                        "INSERT INTO notes_fts (rowid, note_id, title_tok, summary_tok, topics_tok, tags_tok, body_tok)
                         VALUES (?1, ?2, ?3, ?4, '', ?5, ?6)",
                    )?;
                    let mut ins_topics_fts = self.conn.prepare(
                        "INSERT INTO notes_topics_fts (rowid, note_id, topics_tok) VALUES (?1, ?2, ?3)",
                    )?;
                    let mut ins_tri = self.conn.prepare(
                        "INSERT INTO notes_trigram (rowid, title, body_text) VALUES (?1, ?2, ?3)",
                    )?;
                    for (rowid, id, title, summary, topics_json, tags_json, body, transcript) in rows {
                        let topics: Vec<String> =
                            serde_json::from_str(&topics_json).unwrap_or_default();
                        let tags: Vec<String> =
                            serde_json::from_str(&tags_json).unwrap_or_default();
                        let title_tok = tokenize_for_index(&title);
                        let summary_tok = tokenize_for_index(&summary);
                        let topics_tok = tokenize_for_index(&topics.join(" "));
                        let tags_tok = tokenize_for_index(&tags.join(" "));
                        let body_for_fts = if transcript.trim().is_empty() {
                            body.clone()
                        } else {
                            format!("{}\n{}", body, transcript)
                        };
                        let body_tok = tokenize_for_index(&body_for_fts);
                        ins_fts.execute(params![
                            rowid,
                            id,
                            title_tok,
                            summary_tok,
                            tags_tok,
                            body_tok
                        ])?;
                        if !topics_tok.is_empty() {
                            ins_topics_fts.execute(params![rowid, id, topics_tok])?;
                        }
                        ins_tri.execute(params![rowid, title, body_for_fts])?;
                    }
                    self.conn.execute(
                        "INSERT OR REPLACE INTO index_meta (key, val) VALUES ('fts_v2_migrated', 1)",
                        [],
                    )?;
                    Ok(())
                })();
                match tx_res {
                    Ok(()) => self.conn.execute_batch("COMMIT;")?,
                    Err(e) => {
                        let _ = self.conn.execute_batch("ROLLBACK;");
                        return Err(e);
                    }
                }
            } else {
                self.conn.execute(
                    "INSERT OR REPLACE INTO index_meta (key, val) VALUES ('fts_v2_migrated', 1)",
                    [],
                )?;
            }
        }

        // 写路径按需禁用 FTS5 自动大合并（SQLite 写 1 篇时若触发 FTS5 后台全量段合并会导致偶发 15~25ms 尖刺，
        // 统一在 reindex / 批量重洗后显式 optimize）
        let _ = self.conn.execute_batch(
            "
            INSERT INTO notes_fts(notes_fts, rank) VALUES('automerge', 0);
            INSERT INTO notes_topics_fts(notes_topics_fts, rank) VALUES('automerge', 0);
            INSERT INTO notes_trigram(notes_trigram, rank) VALUES('automerge', 0);
            ",
        );
        Ok(())
    }

    fn current_db_rev(&self) -> i64 {
        self.conn
            .prepare_cached("SELECT val FROM index_meta WHERE key = 'vec_rev'")
            .and_then(|mut s| s.query_row([], |r| r.get::<_, i64>(0)))
            .unwrap_or(0)
    }

    fn bump_db_rev(&self) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO index_meta (key, val) VALUES ('vec_rev', 1)
             ON CONFLICT(key) DO UPDATE SET val = val + 1",
            [],
        )?;
        Ok(self.current_db_rev())
    }

    fn record_vec_changelog(&self, rev: i64, note_id: &str, op: &str) -> Result<()> {
        let mut stmt = self.conn.prepare_cached(
            "INSERT OR REPLACE INTO vec_changelog (rev, note_id, op) VALUES (?1, ?2, ?3)",
        )?;
        stmt.execute(params![rev, note_id, op])?;
        if rev % 128 == 0 {
            let mut prune = self
                .conn
                .prepare_cached("DELETE FROM vec_changelog WHERE rev < ?1")?;
            let _ = prune.execute(params![rev - 1024]);
        }
        Ok(())
    }

    fn run_in_immediate_tx<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce() -> Result<T>,
    {
        if self.conn.is_autocommit() {
            self.conn.execute_batch("BEGIN IMMEDIATE;")?;
            match f() {
                Ok(v) => {
                    self.conn.execute_batch("COMMIT;")?;
                    Ok(v)
                }
                Err(e) => {
                    let _ = self.conn.execute_batch("ROLLBACK;");
                    Err(e)
                }
            }
        } else {
            self.conn.execute_batch("SAVEPOINT mote_inner;")?;
            match f() {
                Ok(v) => {
                    self.conn.execute_batch("RELEASE SAVEPOINT mote_inner;")?;
                    Ok(v)
                }
                Err(e) => {
                    let _ = self.conn.execute_batch(
                        "ROLLBACK TO SAVEPOINT mote_inner; RELEASE SAVEPOINT mote_inner;",
                    );
                    Err(e)
                }
            }
        }
    }

    /// 确保常驻向量矩阵缓存已针对当前 `model_id` 与数据库版本号就绪：
    /// - 单飞互斥避免并发只读池缓存击穿；
    /// - 跨进程小步增量更新走 `vec_changelog` O(Δ) 同步，无需全量重载；
    /// - 全量加载使用单一读事务 + `as_blob()` 零拷贝解码 + 精确预分配，并防止 `db_rev` 倒退。
    pub fn ensure_vector_cache_loaded(&self, model_id: &str) -> Result<()> {
        let fast_rev = self.current_db_rev();
        {
            let guard = self.vector_cache.read().unwrap_or_else(|e| e.into_inner());
            if guard.loaded && guard.model_id == model_id && guard.db_rev == fast_rev {
                return Ok(());
            }
        }

        // 单飞互斥锁：防止多个并发只读连接同时触发全表重载
        let _load_guard = vector_cache_load_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // 二次检查（可能已被前一个拿到锁的线程加载完毕）
        let (cached_loaded, cached_same_model, cached_rev) = {
            let guard = self.vector_cache.read().unwrap_or_else(|e| e.into_inner());
            (guard.loaded, guard.model_id == model_id, guard.db_rev)
        };

        // 在单一读事务中同时读取 db_rev 与数据，保证快照完全一致
        let started_read_tx = self.conn.is_autocommit();
        if started_read_tx {
            self.conn.execute_batch("BEGIN DEFERRED;")?;
        }
        let load_res = (|| -> Result<()> {
            let db_rev = self.current_db_rev();
            if cached_loaded && cached_same_model && cached_rev == db_rev {
                return Ok(());
            }

            // 尝试 O(Δ) 增量追平（同模型、缓存已加载且版本差在阈值内）
            if cached_loaded
                && cached_same_model
                && cached_rev > 0
                && db_rev > cached_rev
                && (db_rev - cached_rev) <= MAX_INCREMENTAL_VEC_REV_GAP
            {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT note_id, op FROM vec_changelog WHERE rev > ?1 AND rev <= ?2 ORDER BY rev ASC",
                )?;
                let changes: Vec<(String, String)> = stmt
                    .query_map(params![cached_rev, db_rev], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .filter_map(|r| r.ok())
                    .collect();

                let needs_full = changes.is_empty()
                    || changes.iter().any(|(_, op)| op == "R")
                    || changes.len() > MAX_INCREMENTAL_VEC_REV_GAP as usize;

                if !needs_full {
                    let mut touched_ids: HashSet<String> = HashSet::with_capacity(changes.len());
                    for (nid, _) in &changes {
                        if !nid.is_empty() {
                            touched_ids.insert(nid.clone());
                        }
                    }

                    let mut latest_rows: HashMap<
                        String,
                        (Vec<String>, bool, u8, i64, Vec<String>, Option<Vec<f32>>),
                    > = HashMap::with_capacity(touched_ids.len());
                    let mut fetch_stmt = self.conn.prepare_cached(
                        "SELECT m.topics_json, m.topics_locked, m.in_trash,
                                m.has_image, m.has_code, m.has_todo, m.has_link, m.has_audio,
                                m.updated_at_ms, m.tags_json, e.vector
                         FROM notes_meta m
                         LEFT JOIN note_embeddings e ON e.note_id = m.id AND e.model_id = ?2
                         WHERE m.id = ?1",
                    )?;
                    for nid in &touched_ids {
                        let row_opt = fetch_stmt
                            .query_row(params![nid, model_id], |r| {
                                let topics_json: String = r.get(0)?;
                                let locked: i64 = r.get(1)?;
                                let in_trash: i64 = r.get(2)?;
                                let flags = pack_note_flags(
                                    r.get::<_, i64>(3)? != 0,
                                    r.get::<_, i64>(4)? != 0,
                                    r.get::<_, i64>(5)? != 0,
                                    r.get::<_, i64>(6)? != 0,
                                    r.get::<_, i64>(7)? != 0,
                                );
                                let updated_at_ms: i64 = r.get(8)?;
                                let tags_json: String = r.get(9)?;
                                let blob_opt: Option<Vec<u8>> = r.get(10)?;
                                Ok((
                                    topics_json,
                                    locked != 0,
                                    in_trash != 0,
                                    flags,
                                    updated_at_ms,
                                    tags_json,
                                    blob_opt,
                                ))
                            })
                            .optional()?;
                        if let Some((
                            topics_json,
                            locked,
                            in_trash,
                            flags,
                            updated_at_ms,
                            tags_json,
                            blob_opt,
                        )) = row_opt
                        {
                            if !in_trash {
                                let topics: Vec<String> =
                                    serde_json::from_str(&topics_json).unwrap_or_default();
                                let tags_lc: Vec<String> =
                                    serde_json::from_str::<Vec<String>>(&tags_json)
                                        .unwrap_or_default()
                                        .into_iter()
                                        .map(|t| t.to_lowercase())
                                        .collect();
                                let vec_opt = blob_opt.map(|b| decode_vector_le(&b));
                                latest_rows.insert(
                                    nid.clone(),
                                    (topics, locked, flags, updated_at_ms, tags_lc, vec_opt),
                                );
                            }
                        }
                    }

                    let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
                    if guard.loaded && guard.model_id == model_id && db_rev >= guard.db_rev {
                        for nid in touched_ids {
                            if let Some((topics, locked, flags, updated_at_ms, tags_lc, Some(vec))) =
                                latest_rows.remove(&nid)
                            {
                                if !vec.is_empty() {
                                    guard.upsert_row_full(
                                        &nid,
                                        &vec,
                                        topics,
                                        locked,
                                        flags,
                                        updated_at_ms,
                                        tags_lc,
                                    );
                                } else {
                                    guard.remove_row(&nid);
                                }
                            } else {
                                guard.remove_row(&nid);
                            }
                        }
                        guard.db_rev = db_rev;
                        return Ok(());
                    }
                }
            }

            // 全量加载：先查行数与维度精确预分配，再使用 get_ref().as_blob() 零拷贝直写扁平矩阵
            let (est_rows, est_dims): (i64, i64) = self
                .conn
                .prepare_cached(
                    "SELECT COUNT(*), COALESCE(MAX(e.dims), 0)
                     FROM notes_meta m
                     JOIN note_embeddings e ON e.note_id = m.id
                     WHERE m.in_trash = 0 AND e.model_id = ?1",
                )?
                .query_row(params![model_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let est_rows = est_rows.max(0) as usize;
            let est_dims = est_dims.max(0) as usize;

            let mut stmt = self.conn.prepare_cached(
                "
                SELECT m.id, m.topics_json, m.topics_locked, e.dims, e.vector,
                       m.has_image, m.has_code, m.has_todo, m.has_link, m.has_audio,
                       m.updated_at_ms, m.tags_json
                FROM notes_meta m
                JOIN note_embeddings e ON e.note_id = m.id
                WHERE m.in_trash = 0 AND e.model_id = ?1
                ",
            )?;

            let mut ids = Vec::with_capacity(est_rows);
            let mut id_to_row = HashMap::with_capacity(est_rows);
            let mut data = Vec::with_capacity(est_rows.saturating_mul(est_dims));
            let mut topics_by_row = Vec::with_capacity(est_rows);
            let mut locked_by_row = Vec::with_capacity(est_rows);
            let mut flags_by_row = Vec::with_capacity(est_rows);
            let mut updated_at_ms_by_row = Vec::with_capacity(est_rows);
            let mut tags_lc_by_row = Vec::with_capacity(est_rows);
            let mut matrix_dims = 0usize;

            let mut rows = stmt.query(params![model_id])?;
            while let Some(row) = rows.next()? {
                let blob = row
                    .get_ref(4)?
                    .as_blob()
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Blob, Box::new(e)))?;
                let vec_len = blob.len() / 4;
                if vec_len == 0 || blob.len() % 4 != 0 {
                    continue;
                }
                let dims_hint = row.get::<_, i64>(3)?.max(0) as usize;
                if matrix_dims == 0 {
                    matrix_dims = if dims_hint > 0 && dims_hint == vec_len {
                        dims_hint
                    } else {
                        vec_len
                    };
                } else if vec_len != matrix_dims {
                    continue;
                }

                let id: String = row.get(0)?;
                let topics_json: String = row.get(1)?;
                let locked = row.get::<_, i64>(2)? != 0;
                let flags = pack_note_flags(
                    row.get::<_, i64>(5)? != 0,
                    row.get::<_, i64>(6)? != 0,
                    row.get::<_, i64>(7)? != 0,
                    row.get::<_, i64>(8)? != 0,
                    row.get::<_, i64>(9)? != 0,
                );
                let updated_at_ms: i64 = row.get(10)?;
                let tags_json: String = row.get(11)?;

                let row_idx = ids.len();
                ids.push(id.clone());
                id_to_row.insert(id, row_idx);
                for chunk in blob.chunks_exact(4) {
                    data.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
                }
                let topics: Vec<String> = serde_json::from_str(&topics_json).unwrap_or_default();
                let tags_lc: Vec<String> = serde_json::from_str::<Vec<String>>(&tags_json)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|t| t.to_lowercase())
                    .collect();
                topics_by_row.push(topics);
                locked_by_row.push(locked);
                flags_by_row.push(flags);
                updated_at_ms_by_row.push(updated_at_ms);
                tags_lc_by_row.push(tags_lc);
            }

            let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
            // 防止并发写已完成更高版本号时被旧快照倒退覆盖
            if !guard.loaded || guard.model_id != model_id || db_rev >= guard.db_rev {
                guard.model_id = model_id.to_string();
                guard.dims = matrix_dims;
                guard.data = data;
                guard.ids = ids;
                guard.id_to_row = id_to_row;
                guard.topics_by_row = topics_by_row;
                guard.locked_by_row = locked_by_row;
                guard.flags_by_row = flags_by_row;
                guard.updated_at_ms_by_row = updated_at_ms_by_row;
                guard.tags_lc_by_row = tags_lc_by_row;
                guard.centroids.clear();
                guard.centroid_sums.clear();
                guard.centroids_arc = Arc::new(HashMap::new());
                guard.centroids_dirty = true;
                guard.loaded = true;
                guard.db_rev = db_rev;
            }
            Ok(())
        })();

        if started_read_tx {
            let _ = self.conn.execute_batch("COMMIT;");
        }
        load_res
    }

    pub fn invalidate_vector_cache(&self) {
        let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
        guard.clear_matrix();
    }

    pub fn clear_all(&self) -> Result<()> {
        let rev = self.run_in_immediate_tx(|| {
            self.conn.execute_batch(
                "
                DELETE FROM note_embeddings;
                DELETE FROM note_topics;
                DELETE FROM note_tags;
                DELETE FROM notes_fts;
                DELETE FROM notes_topics_fts;
                DELETE FROM notes_trigram;
                DELETE FROM notes_meta;
                ",
            )?;
            let rev = self.bump_db_rev()?;
            self.record_vec_changelog(rev, "", "R")?;
            Ok(rev)
        })?;
        let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
        guard.clear_matrix();
        guard.db_rev = rev;
        Ok(())
    }

    pub fn upsert_note(
        &self,
        meta: &NoteMeta,
        body: &str,
        content_hash: &str,
        in_trash: bool,
        embedder: &dyn Embedder,
    ) -> Result<()> {
        self.upsert_note_with_precomputed_vector(
            meta,
            body,
            "",
            content_hash,
            in_trash,
            embedder,
            None,
            false,
        )
    }

    pub fn upsert_note_with_transcript(
        &self,
        meta: &NoteMeta,
        body: &str,
        transcript_text: &str,
        content_hash: &str,
        in_trash: bool,
        embedder: &dyn Embedder,
    ) -> Result<()> {
        self.upsert_note_with_precomputed_vector(
            meta,
            body,
            transcript_text,
            content_hash,
            in_trash,
            embedder,
            None,
            false,
        )
    }

    /// 写入单篇笔记全量索引：支持传入预计算向量（一算两用）或跳过向量计算（远端异步补算）
    pub fn upsert_note_with_precomputed_vector(
        &self,
        meta: &NoteMeta,
        body: &str,
        transcript_text: &str,
        content_hash: &str,
        in_trash: bool,
        embedder: &dyn Embedder,
        precomputed_vec: Option<Vec<f32>>,
        skip_embedding: bool,
    ) -> Result<()> {
        let topics_json = serde_json::to_string(&meta.topics)?;
        let tags_json = serde_json::to_string(&meta.tags)?;
        let title_source = match meta.title_source {
            TitleSource::User => "user",
            TitleSource::Auto => "auto",
        };
        let created_at = meta.created_at.to_rfc3339();
        let updated_at = meta.updated_at.to_rfc3339();
        let created_at_ms = meta.created_at.timestamp_millis();
        let updated_at_ms = meta.updated_at.timestamp_millis();
        let created_ym = created_ym_from_ms(created_at_ms, &created_at);
        let deleted_at = meta.deleted_at.map(|d| d.to_rfc3339());
        let has_audio = meta.has_audio || !meta.recordings.is_empty();
        let recording_count = meta.recordings.len() as i64;
        let note_flags = pack_note_flags(
            meta.has_image,
            meta.has_code,
            meta.has_todo,
            meta.has_link,
            has_audio,
        );

        // 向量计算与 FTS 分词均放在 SQLite 事务之外，最大限度缩短写锁持有时间
        let computed_vec: Option<Vec<f32>> = if in_trash || skip_embedding {
            None
        } else {
            match precomputed_vec {
                Some(v) if !v.is_empty() => Some(v),
                _ => {
                    let embed_text = build_embed_text(meta, body, transcript_text);
                    embedder.try_embed_document(&embed_text)
                }
            }
        };

        let fts_tokens = if !in_trash {
            let title_tok = tokenize_for_index(&meta.title);
            let summary_tok = tokenize_for_index(&meta.summary);
            let topics_tok = tokenize_for_index(&meta.topics.join(" "));
            let tags_tok = tokenize_for_index(&meta.tags.join(" "));
            let body_for_fts = if transcript_text.trim().is_empty() {
                body.to_string()
            } else {
                format!("{}\n{}", body, transcript_text)
            };
            let body_tok = tokenize_for_index(&body_for_fts);
            Some((
                title_tok,
                summary_tok,
                topics_tok,
                tags_tok,
                body_tok,
                body_for_fts,
            ))
        } else {
            None
        };

        let rev = self.run_in_immediate_tx(|| {
            let mut stmt_meta = self.conn.prepare_cached(
                "
                INSERT INTO notes_meta (
                    id, title, title_source, summary, created_at, updated_at,
                    created_at_ms, updated_at_ms, created_ym, deleted_at,
                    version, topics_json, topics_locked, tags_json,
                    has_image, has_code, has_todo, has_link, has_audio, recording_count,
                    body_raw, transcript_text, content_hash, in_trash, last_touched_at, touch_count
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10,
                    ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17, ?18, ?19, ?20,
                    ?21, ?22, ?23, ?24, ?25, 0
                )
                ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title,
                    title_source = excluded.title_source,
                    summary = excluded.summary,
                    created_at = excluded.created_at,
                    updated_at = excluded.updated_at,
                    created_at_ms = excluded.created_at_ms,
                    updated_at_ms = excluded.updated_at_ms,
                    created_ym = excluded.created_ym,
                    deleted_at = excluded.deleted_at,
                    version = excluded.version,
                    topics_json = excluded.topics_json,
                    topics_locked = excluded.topics_locked,
                    tags_json = excluded.tags_json,
                    has_image = excluded.has_image,
                    has_code = excluded.has_code,
                    has_todo = excluded.has_todo,
                    has_link = excluded.has_link,
                    has_audio = excluded.has_audio,
                    recording_count = excluded.recording_count,
                    body_raw = excluded.body_raw,
                    transcript_text = excluded.transcript_text,
                    content_hash = excluded.content_hash,
                    in_trash = excluded.in_trash,
                    last_touched_at = CASE
                        WHEN notes_meta.content_hash != excluded.content_hash THEN excluded.updated_at
                        ELSE COALESCE(notes_meta.last_touched_at, excluded.updated_at)
                    END
                ",
            )?;
            let existed_rowid: Option<i64> = self
                .conn
                .prepare_cached("SELECT rowid FROM notes_meta WHERE id = ?1")?
                .query_row(params![meta.id], |r| r.get(0))
                .optional()?;

            stmt_meta.execute(params![
                meta.id,
                meta.title,
                title_source,
                meta.summary,
                created_at,
                updated_at,
                created_at_ms,
                updated_at_ms,
                created_ym,
                deleted_at,
                meta.version as i64,
                topics_json,
                meta.topics_locked as i64,
                tags_json,
                meta.has_image as i64,
                meta.has_code as i64,
                meta.has_todo as i64,
                meta.has_link as i64,
                has_audio as i64,
                recording_count,
                body,
                transcript_text,
                content_hash,
                in_trash as i64,
                updated_at,
            ])?;

            let meta_rowid: i64 = match existed_rowid {
                Some(r) => r,
                None => self.conn.last_insert_rowid(),
            };

            // 同步关联表 note_topics / note_tags（新建笔记跳过无谓 DELETE，直接 INSERT）
            if existed_rowid.is_some() {
                self.conn
                    .prepare_cached("DELETE FROM note_topics WHERE note_id = ?1")?
                    .execute(params![meta.id])?;
                self.conn
                    .prepare_cached("DELETE FROM note_tags WHERE note_id = ?1")?
                    .execute(params![meta.id])?;
                // O(log N) 按 rowid 精准清理旧 FTS5 记录（彻底消除 UNINDEXED 全表扫描）
                self.conn
                    .prepare_cached("DELETE FROM notes_fts WHERE rowid = ?1")?
                    .execute(params![meta_rowid])?;
                self.conn
                    .prepare_cached("DELETE FROM notes_topics_fts WHERE rowid = ?1")?
                    .execute(params![meta_rowid])?;
                self.conn
                    .prepare_cached("DELETE FROM notes_trigram WHERE rowid = ?1")?
                    .execute(params![meta_rowid])?;
            }
            {
                let mut ins_topic = self.conn.prepare_cached(
                    "INSERT OR IGNORE INTO note_topics (note_id, topic, created_at_ms, in_trash, flags)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for topic in &meta.topics {
                    let t = topic.trim();
                    if !t.is_empty() {
                        ins_topic.execute(params![
                            meta.id,
                            t,
                            created_at_ms,
                            in_trash as i64,
                            note_flags as i64
                        ])?;
                    }
                }
            }
            {
                let mut ins_tag = self.conn.prepare_cached(
                    "INSERT OR IGNORE INTO note_tags (note_id, tag_lc, tag_raw) VALUES (?1, ?2, ?3)",
                )?;
                for tag in &meta.tags {
                    let t = tag.trim();
                    if !t.is_empty() {
                        ins_tag.execute(params![meta.id, t.to_lowercase(), t])?;
                    }
                }
            }

            if let Some((title_tok, summary_tok, topics_tok, tags_tok, body_tok, body_for_fts)) =
                fts_tokens
            {
                self.conn
                    .prepare_cached(
                        "INSERT INTO notes_fts (rowid, note_id, title_tok, summary_tok, topics_tok, tags_tok, body_tok)
                         VALUES (?1, ?2, ?3, ?4, '', ?5, ?6)",
                    )?
                    .execute(params![
                        meta_rowid,
                        meta.id,
                        title_tok,
                        summary_tok,
                        tags_tok,
                        body_tok
                    ])?;
                if !topics_tok.is_empty() {
                    self.conn
                        .prepare_cached(
                            "INSERT INTO notes_topics_fts (rowid, note_id, topics_tok) VALUES (?1, ?2, ?3)",
                        )?
                        .execute(params![meta_rowid, meta.id, topics_tok])?;
                }
                self.conn
                    .prepare_cached(
                        "INSERT INTO notes_trigram (rowid, title, body_text) VALUES (?1, ?2, ?3)",
                    )?
                    .execute(params![meta_rowid, meta.title, body_for_fts])?;

                if let Some(ref vec) = computed_vec {
                    let blob = encode_vector_le(vec);
                    self.conn
                        .prepare_cached(
                            "
                            INSERT INTO note_embeddings (note_id, model_id, dims, vector, updated_at)
                            VALUES (?1, ?2, ?3, ?4, ?5)
                            ON CONFLICT(note_id) DO UPDATE SET
                                model_id = excluded.model_id,
                                dims = excluded.dims,
                                vector = excluded.vector,
                                updated_at = excluded.updated_at
                            ",
                        )?
                        .execute(params![
                            meta.id,
                            embedder.model_id(),
                            vec.len() as i64,
                            blob,
                            updated_at
                        ])?;
                } else if !skip_embedding {
                    // 非远端跳过模式下若本次未产出有效向量，清理陈旧向量避免按旧正文误召回
                    self.conn
                        .prepare_cached("DELETE FROM note_embeddings WHERE note_id = ?1")?
                        .execute(params![meta.id])?;
                }
            } else {
                self.conn
                    .prepare_cached("DELETE FROM note_embeddings WHERE note_id = ?1")?
                    .execute(params![meta.id])?;
            }

            let rev = self.bump_db_rev()?;
            self.record_vec_changelog(rev, &meta.id, if in_trash { "D" } else { "U" })?;
            Ok(rev)
        })?;

        // 增量同步常驻向量矩阵缓存（O(1) 质心维护 + 元数据位标志同步）
        let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.loaded && guard.model_id == embedder.model_id() {
            if in_trash {
                guard.remove_row(&meta.id);
            } else if let Some(ref vec) = computed_vec {
                let tags_lc: Vec<String> = meta.tags.iter().map(|t| t.to_lowercase()).collect();
                guard.upsert_row_full(
                    &meta.id,
                    vec,
                    meta.topics.clone(),
                    meta.topics_locked,
                    note_flags,
                    updated_at_ms,
                    tags_lc,
                );
            } else if skip_embedding {
                guard.update_row_meta(&meta.id, meta.topics.clone(), meta.topics_locked);
            } else {
                guard.remove_row(&meta.id);
            }
            if rev >= guard.db_rev {
                guard.db_rev = rev;
            }
        }
        Ok(())
    }

    /// 仅更新单篇笔记的向量（供远端 HTTP Embedding 后台异步补算调用）
    pub fn update_note_embedding_only(
        &self,
        note_id: &str,
        model_id: &str,
        vec: &[f32],
        updated_at: DateTime<Local>,
    ) -> Result<()> {
        if vec.is_empty() {
            return Ok(());
        }
        let blob = encode_vector_le(vec);
        let updated_str = updated_at.to_rfc3339();

        let (rev, meta_info) = self.run_in_immediate_tx(|| {
            let meta_row: Option<(String, i64, i64, u8, i64, String)> = self
                .conn
                .prepare_cached(
                    "SELECT topics_json, topics_locked, in_trash,
                            has_image, has_code, has_todo, has_link, has_audio,
                            updated_at_ms, tags_json
                     FROM notes_meta WHERE id = ?1",
                )?
                .query_row(params![note_id], |r| {
                    let flags = pack_note_flags(
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, i64>(4)? != 0,
                        r.get::<_, i64>(5)? != 0,
                        r.get::<_, i64>(6)? != 0,
                        r.get::<_, i64>(7)? != 0,
                    );
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        flags,
                        r.get(8)?,
                        r.get(9)?,
                    ))
                })
                .optional()?;

            let Some((topics_json, locked, in_trash, flags, updated_at_ms, tags_json)) = meta_row else {
                let rev = self.current_db_rev();
                return Ok((rev, None));
            };
            if in_trash != 0 {
                let rev = self.current_db_rev();
                return Ok((
                    rev,
                    Some((topics_json, locked != 0, true, flags, updated_at_ms, tags_json)),
                ));
            }

            self.conn
                .prepare_cached(
                    "
                    INSERT INTO note_embeddings (note_id, model_id, dims, vector, updated_at)
                    VALUES (?1, ?2, ?3, ?4, ?5)
                    ON CONFLICT(note_id) DO UPDATE SET
                        model_id = excluded.model_id,
                        dims = excluded.dims,
                        vector = excluded.vector,
                        updated_at = excluded.updated_at
                    ",
                )?
                .execute(params![
                    note_id,
                    model_id,
                    vec.len() as i64,
                    blob,
                    updated_str
                ])?;
            let rev = self.bump_db_rev()?;
            self.record_vec_changelog(rev, note_id, "U")?;
            Ok((
                rev,
                Some((topics_json, locked != 0, false, flags, updated_at_ms, tags_json)),
            ))
        })?;

        if let Some((topics_json, locked, in_trash, flags, updated_at_ms, tags_json)) = meta_info {
            if !in_trash {
                let topics: Vec<String> =
                    serde_json::from_str(&topics_json).unwrap_or_default();
                let tags_lc: Vec<String> = serde_json::from_str::<Vec<String>>(&tags_json)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|t| t.to_lowercase())
                    .collect();
                let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
                if guard.loaded && guard.model_id == model_id {
                    guard.upsert_row_full(
                        note_id,
                        vec,
                        topics,
                        locked,
                        flags,
                        updated_at_ms,
                        tags_lc,
                    );
                    if rev >= guard.db_rev {
                        guard.db_rev = rev;
                    }
                }
            }
        }
        Ok(())
    }

    /// 批量写入一批笔记（向后兼容接口：在事务外先完成分词再委托 `upsert_pretokenized_batch`）
    pub fn upsert_notes_batch(&self, items: &[BatchNoteItem<'_>], model_id: &str) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let pretokenized: Vec<PreTokenizedBatchItem<'_>> = items
            .iter()
            .map(|item| {
                if item.in_trash {
                    PreTokenizedBatchItem {
                        meta: item.meta,
                        body: item.body,
                        transcript_text: item.transcript_text,
                        content_hash: item.content_hash,
                        in_trash: true,
                        embedding: item.embedding,
                        title_tok: String::new(),
                        summary_tok: String::new(),
                        topics_tok: String::new(),
                        tags_tok: String::new(),
                        body_tok: String::new(),
                    }
                } else {
                    let body_for_fts = if item.transcript_text.trim().is_empty() {
                        item.body.to_string()
                    } else {
                        format!("{}\n{}", item.body, item.transcript_text)
                    };
                    PreTokenizedBatchItem {
                        meta: item.meta,
                        body: item.body,
                        transcript_text: item.transcript_text,
                        content_hash: item.content_hash,
                        in_trash: false,
                        embedding: item.embedding,
                        title_tok: tokenize_for_index(&item.meta.title),
                        summary_tok: tokenize_for_index(&item.meta.summary),
                        topics_tok: tokenize_for_index(&item.meta.topics.join(" ")),
                        tags_tok: tokenize_for_index(&item.meta.tags.join(" ")),
                        body_tok: tokenize_for_index(&body_for_fts),
                    }
                }
            })
            .collect();
        self.upsert_pretokenized_batch(&pretokenized, model_id, false)
    }

    fn insert_pretokenized_items_in_tx(
        &self,
        items: &[PreTokenizedBatchItem<'_>],
        model_id: &str,
        skip_delete_existing: bool,
    ) -> Result<()> {
        let mut stmt_meta = self.conn.prepare_cached(
            "
            INSERT INTO notes_meta (
                id, title, title_source, summary, created_at, updated_at,
                created_at_ms, updated_at_ms, created_ym, deleted_at,
                version, topics_json, topics_locked, tags_json,
                has_image, has_code, has_todo, has_link, has_audio, recording_count,
                body_raw, transcript_text, content_hash, in_trash, last_touched_at, touch_count
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19, ?20,
                ?21, ?22, ?23, ?24, ?25, 0
            )
            ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                title_source = excluded.title_source,
                summary = excluded.summary,
                created_at = excluded.created_at,
                updated_at = excluded.updated_at,
                created_at_ms = excluded.created_at_ms,
                updated_at_ms = excluded.updated_at_ms,
                created_ym = excluded.created_ym,
                deleted_at = excluded.deleted_at,
                version = excluded.version,
                topics_json = excluded.topics_json,
                topics_locked = excluded.topics_locked,
                tags_json = excluded.tags_json,
                has_image = excluded.has_image,
                has_code = excluded.has_code,
                has_todo = excluded.has_todo,
                has_link = excluded.has_link,
                has_audio = excluded.has_audio,
                recording_count = excluded.recording_count,
                body_raw = excluded.body_raw,
                transcript_text = excluded.transcript_text,
                content_hash = excluded.content_hash,
                in_trash = excluded.in_trash
            ",
        )?;
        let mut stmt_rowid = self
            .conn
            .prepare_cached("SELECT rowid FROM notes_meta WHERE id = ?1")?;
        let mut stmt_del_topics = self
            .conn
            .prepare_cached("DELETE FROM note_topics WHERE note_id = ?1")?;
        let mut stmt_ins_topic = self.conn.prepare_cached(
            "INSERT OR IGNORE INTO note_topics (note_id, topic, created_at_ms, in_trash, flags)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        let mut stmt_del_tags = self
            .conn
            .prepare_cached("DELETE FROM note_tags WHERE note_id = ?1")?;
        let mut stmt_ins_tag = self.conn.prepare_cached(
            "INSERT OR IGNORE INTO note_tags (note_id, tag_lc, tag_raw) VALUES (?1, ?2, ?3)",
        )?;
        let mut stmt_del_fts = self
            .conn
            .prepare_cached("DELETE FROM notes_fts WHERE rowid = ?1")?;
        let mut stmt_ins_fts = self.conn.prepare_cached(
            "INSERT INTO notes_fts (rowid, note_id, title_tok, summary_tok, topics_tok, tags_tok, body_tok)
             VALUES (?1, ?2, ?3, ?4, '', ?5, ?6)",
        )?;
        let mut stmt_del_topics_fts = self
            .conn
            .prepare_cached("DELETE FROM notes_topics_fts WHERE rowid = ?1")?;
        let mut stmt_ins_topics_fts = self.conn.prepare_cached(
            "INSERT INTO notes_topics_fts (rowid, note_id, topics_tok) VALUES (?1, ?2, ?3)",
        )?;
        let mut stmt_del_tri = self
            .conn
            .prepare_cached("DELETE FROM notes_trigram WHERE rowid = ?1")?;
        let mut stmt_ins_tri = self.conn.prepare_cached(
            "INSERT INTO notes_trigram (rowid, title, body_text) VALUES (?1, ?2, ?3)",
        )?;
        let mut stmt_del_emb = self
            .conn
            .prepare_cached("DELETE FROM note_embeddings WHERE note_id = ?1")?;
        let mut stmt_ins_emb = self.conn.prepare_cached(
            "INSERT INTO note_embeddings (note_id, model_id, dims, vector, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(note_id) DO UPDATE SET
                model_id = excluded.model_id,
                dims = excluded.dims,
                vector = excluded.vector,
                updated_at = excluded.updated_at",
        )?;

        for item in items {
            let meta = item.meta;
            let topics_json = serde_json::to_string(&meta.topics)?;
            let tags_json = serde_json::to_string(&meta.tags)?;
            let title_source = match meta.title_source {
                TitleSource::User => "user",
                TitleSource::Auto => "auto",
            };
            let created_at = meta.created_at.to_rfc3339();
            let updated_at = meta.updated_at.to_rfc3339();
            let created_at_ms = meta.created_at.timestamp_millis();
            let updated_at_ms = meta.updated_at.timestamp_millis();
            let created_ym = created_ym_from_ms(created_at_ms, &created_at);
            let deleted_at = meta.deleted_at.map(|d| d.to_rfc3339());
            let has_audio = meta.has_audio || !meta.recordings.is_empty();
            let recording_count = meta.recordings.len() as i64;

            stmt_meta.execute(params![
                meta.id,
                meta.title,
                title_source,
                meta.summary,
                created_at,
                updated_at,
                created_at_ms,
                updated_at_ms,
                created_ym,
                deleted_at,
                meta.version as i64,
                topics_json,
                meta.topics_locked as i64,
                tags_json,
                meta.has_image as i64,
                meta.has_code as i64,
                meta.has_todo as i64,
                meta.has_link as i64,
                has_audio as i64,
                recording_count,
                item.body,
                item.transcript_text,
                item.content_hash,
                item.in_trash as i64,
                updated_at,
            ])?;

            let meta_rowid: i64 = stmt_rowid.query_row(params![meta.id], |r| r.get(0))?;

            if !skip_delete_existing {
                stmt_del_topics.execute(params![meta.id])?;
                stmt_del_tags.execute(params![meta.id])?;
                stmt_del_fts.execute(params![meta_rowid])?;
                stmt_del_topics_fts.execute(params![meta_rowid])?;
                stmt_del_tri.execute(params![meta_rowid])?;
            }

            let note_flags = pack_note_flags(
                meta.has_image,
                meta.has_code,
                meta.has_todo,
                meta.has_link,
                has_audio,
            );
            for topic in &meta.topics {
                let t = topic.trim();
                if !t.is_empty() {
                    stmt_ins_topic.execute(params![
                        meta.id,
                        t,
                        created_at_ms,
                        item.in_trash as i64,
                        note_flags as i64
                    ])?;
                }
            }
            for tag in &meta.tags {
                let t = tag.trim();
                if !t.is_empty() {
                    stmt_ins_tag.execute(params![meta.id, t.to_lowercase(), t])?;
                }
            }

            if !item.in_trash {
                stmt_ins_fts.execute(params![
                    meta_rowid,
                    meta.id,
                    item.title_tok,
                    item.summary_tok,
                    item.tags_tok,
                    item.body_tok,
                ])?;
                if !item.topics_tok.is_empty() {
                    stmt_ins_topics_fts.execute(params![meta_rowid, meta.id, item.topics_tok])?;
                }
                if item.transcript_text.trim().is_empty() {
                    stmt_ins_tri.execute(params![meta_rowid, meta.title, item.body])?;
                } else {
                    let combined = format!("{}\n{}", item.body, item.transcript_text);
                    stmt_ins_tri.execute(params![meta_rowid, meta.title, combined])?;
                }

                if let Some(vec) = item.embedding {
                    if !vec.is_empty() {
                        let blob = encode_vector_le(vec);
                        stmt_ins_emb.execute(params![
                            meta.id,
                            model_id,
                            vec.len() as i64,
                            blob,
                            updated_at,
                        ])?;
                    }
                }
            } else if !skip_delete_existing {
                stmt_del_emb.execute(params![meta.id])?;
            }
        }
        Ok(())
    }

    /// 预分词批量写入（单事务，支持增量更新或纯插入）
    pub fn upsert_pretokenized_batch(
        &self,
        items: &[PreTokenizedBatchItem<'_>],
        model_id: &str,
        skip_delete_existing: bool,
    ) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let rev = self.run_in_immediate_tx(|| {
            self.insert_pretokenized_items_in_tx(items, model_id, skip_delete_existing)?;
            let rev = self.bump_db_rev()?;
            if items.len() <= 32 {
                for item in items {
                    self.record_vec_changelog(
                        rev,
                        &item.meta.id,
                        if item.in_trash { "D" } else { "U" },
                    )?;
                }
            } else {
                self.record_vec_changelog(rev, "", "R")?;
            }
            Ok(rev)
        })?;

        let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.loaded && guard.model_id == model_id {
            if items.len() <= 64 {
                for item in items {
                    if item.in_trash {
                        guard.remove_row(&item.meta.id);
                    } else if let Some(vec) = item.embedding {
                        if !vec.is_empty() {
                            let flags = pack_note_flags(
                                item.meta.has_image,
                                item.meta.has_code,
                                item.meta.has_todo,
                                item.meta.has_link,
                                item.meta.has_audio || !item.meta.recordings.is_empty(),
                            );
                            let tags_lc: Vec<String> =
                                item.meta.tags.iter().map(|t| t.to_lowercase()).collect();
                            guard.upsert_row_full(
                                &item.meta.id,
                                vec,
                                item.meta.topics.clone(),
                                item.meta.topics_locked,
                                flags,
                                item.meta.updated_at.timestamp_millis(),
                                tags_lc,
                            );
                        }
                    }
                }
                if rev >= guard.db_rev {
                    guard.db_rev = rev;
                }
            } else {
                guard.clear_matrix();
            }
        }
        Ok(())
    }

    /// 原子全量重建索引：在单一 `BEGIN IMMEDIATE ... COMMIT` 事务内完成清空、批量纯插入与 FTS5 优化，
    /// WAL 模式下只读连接在 COMMIT 前始终看到完整旧快照，彻底消除重建期间的归零闪屏，且失败/取消时自动回滚。
    pub fn replace_all_pretokenized(
        &self,
        items: &[PreTokenizedBatchItem<'_>],
        model_id: &str,
    ) -> Result<()> {
        let rev = self.run_in_immediate_tx(|| {
            self.conn.execute_batch(
                "
                DELETE FROM note_embeddings;
                DELETE FROM note_topics;
                DELETE FROM note_tags;
                DELETE FROM notes_fts;
                DELETE FROM notes_topics_fts;
                DELETE FROM notes_trigram;
                DELETE FROM notes_meta;
                ",
            )?;
            if !items.is_empty() {
                // 避免同批次中同时存在 notes/ 与 .trash/ 同 ID 撞主键，skip_delete_existing 按是否有重复决定
                let mut seen_ids = HashSet::with_capacity(items.len());
                let has_dup = items.iter().any(|it| !seen_ids.insert(it.meta.id.as_str()));
                self.insert_pretokenized_items_in_tx(items, model_id, !has_dup)?;
                let _ = self.conn.execute_batch(
                    "
                    INSERT INTO notes_fts(notes_fts) VALUES('optimize');
                    INSERT INTO notes_topics_fts(notes_topics_fts) VALUES('optimize');
                    INSERT INTO notes_trigram(notes_trigram) VALUES('optimize');
                    ANALYZE;
                    ",
                );
            }
            let rev = self.bump_db_rev()?;
            self.record_vec_changelog(rev, "", "R")?;
            Ok(rev)
        })?;

        // 直接用内存中的预计算向量热填充常驻 VectorMatrixCache，省去重建后再全表读 SQLite BLOB！
        let mut active_count = 0usize;
        let mut matrix_dims = 0usize;
        for item in items {
            if !item.in_trash {
                if let Some(vec) = item.embedding {
                    if !vec.is_empty() {
                        if matrix_dims == 0 {
                            matrix_dims = vec.len();
                        }
                        if vec.len() == matrix_dims {
                            active_count += 1;
                        }
                    }
                }
            }
        }

        let mut ids = Vec::with_capacity(active_count);
        let mut id_to_row = HashMap::with_capacity(active_count);
        let mut data = Vec::with_capacity(active_count.saturating_mul(matrix_dims));
        let mut topics_by_row = Vec::with_capacity(active_count);
        let mut locked_by_row = Vec::with_capacity(active_count);
        let mut flags_by_row = Vec::with_capacity(active_count);
        let mut updated_at_ms_by_row = Vec::with_capacity(active_count);
        let mut tags_lc_by_row = Vec::with_capacity(active_count);

        if matrix_dims > 0 {
            for item in items {
                if item.in_trash {
                    continue;
                }
                let Some(vec) = item.embedding else {
                    continue;
                };
                if vec.len() != matrix_dims {
                    continue;
                }
                let flags = pack_note_flags(
                    item.meta.has_image,
                    item.meta.has_code,
                    item.meta.has_todo,
                    item.meta.has_link,
                    item.meta.has_audio || !item.meta.recordings.is_empty(),
                );
                let updated_at_ms = item.meta.updated_at.timestamp_millis();
                let tags_lc: Vec<String> =
                    item.meta.tags.iter().map(|t| t.to_lowercase()).collect();
                if let Some(&existing_row) = id_to_row.get(&item.meta.id) {
                    let start = existing_row * matrix_dims;
                    data[start..start + matrix_dims].copy_from_slice(vec);
                    topics_by_row[existing_row] = item.meta.topics.clone();
                    locked_by_row[existing_row] = item.meta.topics_locked;
                    flags_by_row[existing_row] = flags;
                    updated_at_ms_by_row[existing_row] = updated_at_ms;
                    tags_lc_by_row[existing_row] = tags_lc;
                } else {
                    let row = ids.len();
                    ids.push(item.meta.id.clone());
                    id_to_row.insert(item.meta.id.clone(), row);
                    data.extend_from_slice(vec);
                    topics_by_row.push(item.meta.topics.clone());
                    locked_by_row.push(item.meta.topics_locked);
                    flags_by_row.push(flags);
                    updated_at_ms_by_row.push(updated_at_ms);
                    tags_lc_by_row.push(tags_lc);
                }
            }
        }

        let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
        guard.model_id = model_id.to_string();
        guard.dims = matrix_dims;
        guard.data = data;
        guard.ids = ids;
        guard.id_to_row = id_to_row;
        guard.topics_by_row = topics_by_row;
        guard.locked_by_row = locked_by_row;
        guard.flags_by_row = flags_by_row;
        guard.updated_at_ms_by_row = updated_at_ms_by_row;
        guard.tags_lc_by_row = tags_lc_by_row;
        guard.centroids.clear();
        guard.centroid_sums.clear();
        guard.centroids_arc = Arc::new(HashMap::new());
        guard.centroids_dirty = true;
        guard.loaded = true;
        guard.db_rev = rev;
        drop(guard);
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        Ok(())
    }

    /// 纯元数据批处理（供重洗 / 删流 / 改名流）：
    /// - 事务外按唯一主题集合缓存 JSON 序列化与 jieba 分词（9,700 篇仅分词 ~24 次）；
    /// - 事务内仅更新 `notes_meta`、`note_topics` 与轻量 `notes_topics_fts`（完全不触碰重型 `notes_fts` 正文倒排表！）；
    /// - 所有 rowid 查询均在 `BEGIN IMMEDIATE` 事务内执行，杜绝并发漂移。
    pub fn update_notes_topics_batch(
        &self,
        updates: &[(String, Vec<String>, bool, u64, String)],
    ) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }

        // 在事务外按唯一主题集合缓存 JSON 与分词结果，消除 99%+ 重复分词与序列化
        let mut topic_cache: HashMap<&[String], (String, String)> = HashMap::new();
        for (_, new_topics, _, _, _) in updates {
            let key = new_topics.as_slice();
            if !topic_cache.contains_key(key) {
                let topics_json = serde_json::to_string(new_topics)?;
                let topics_tok = if new_topics.is_empty() {
                    String::new()
                } else {
                    tokenize_for_index(&new_topics.join(" "))
                };
                topic_cache.insert(key, (topics_json, topics_tok));
            }
        }

        let rev = self.run_in_immediate_tx(|| {
            let mut stmt_rowid = self.conn.prepare_cached(
                "SELECT rowid, created_at_ms, in_trash,
                        (has_image | (has_code << 1) | (has_todo << 2) | (has_link << 3) | (has_audio << 4))
                 FROM notes_meta WHERE id = ?1",
            )?;
            let mut stmt_meta = self.conn.prepare_cached(
                "UPDATE notes_meta
                 SET topics_json = ?2, topics_locked = ?3, version = ?4, content_hash = ?5
                 WHERE id = ?1",
            )?;
            let mut stmt_del_topics = self
                .conn
                .prepare_cached("DELETE FROM note_topics WHERE note_id = ?1")?;
            let mut stmt_ins_topic = self.conn.prepare_cached(
                "INSERT OR IGNORE INTO note_topics (note_id, topic, created_at_ms, in_trash, flags)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            let mut stmt_del_topics_fts = self
                .conn
                .prepare_cached("DELETE FROM notes_topics_fts WHERE rowid = ?1")?;
            let mut stmt_ins_topics_fts = self.conn.prepare_cached(
                "INSERT INTO notes_topics_fts (rowid, note_id, topics_tok) VALUES (?1, ?2, ?3)",
            )?;

            for (id, new_topics, topics_locked, new_version, new_hash) in updates {
                let (topics_json, topics_tok) = &topic_cache[new_topics.as_slice()];
                stmt_meta.execute(params![
                    id,
                    topics_json,
                    *topics_locked as i64,
                    *new_version as i64,
                    new_hash,
                ])?;
                stmt_del_topics.execute(params![id])?;
                if let Some((rowid, created_at_ms, in_trash, flags)) = stmt_rowid
                    .query_row(params![id], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, i64>(3)?,
                        ))
                    })
                    .optional()?
                {
                    for topic in new_topics {
                        let t = topic.trim();
                        if !t.is_empty() {
                            stmt_ins_topic.execute(params![
                                id,
                                t,
                                created_at_ms,
                                in_trash,
                                flags
                            ])?;
                        }
                    }
                    stmt_del_topics_fts.execute(params![rowid])?;
                    if !topics_tok.is_empty() {
                        stmt_ins_topics_fts.execute(params![rowid, id, topics_tok])?;
                    }
                }
            }

            let rev = self.bump_db_rev()?;
            if updates.len() <= 32 {
                for (id, _, _, _, _) in updates {
                    self.record_vec_changelog(rev, id, "U")?;
                }
            } else {
                self.record_vec_changelog(rev, "", "R")?;
            }
            Ok(rev)
        })?;

        let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.loaded {
            if updates.len() <= 64 {
                for (id, new_topics, topics_locked, _, _) in updates {
                    guard.update_row_meta(id, new_topics.clone(), *topics_locked);
                }
            } else {
                for (id, new_topics, topics_locked, _, _) in updates {
                    guard.update_row_meta_deferred(id, new_topics.clone(), *topics_locked);
                }
            }
            if rev >= guard.db_rev {
                guard.db_rev = rev;
            }
        }
        if updates.len() >= 500 {
            let _ = self.conn.execute_batch("ANALYZE; PRAGMA wal_checkpoint(PASSIVE);");
        }
        Ok(())
    }

    pub fn remove_note(&self, id: &str) -> Result<()> {
        let rev = self.run_in_immediate_tx(|| {
            if let Some(rowid) = self
                .conn
                .prepare_cached("SELECT rowid FROM notes_meta WHERE id = ?1")?
                .query_row(params![id], |r| r.get::<_, i64>(0))
                .optional()?
            {
                self.conn
                    .prepare_cached("DELETE FROM notes_fts WHERE rowid = ?1")?
                    .execute(params![rowid])?;
                self.conn
                    .prepare_cached("DELETE FROM notes_topics_fts WHERE rowid = ?1")?
                    .execute(params![rowid])?;
                self.conn
                    .prepare_cached("DELETE FROM notes_trigram WHERE rowid = ?1")?
                    .execute(params![rowid])?;
            }
            self.conn
                .prepare_cached("DELETE FROM note_embeddings WHERE note_id = ?1")?
                .execute(params![id])?;
            self.conn
                .prepare_cached("DELETE FROM note_topics WHERE note_id = ?1")?
                .execute(params![id])?;
            self.conn
                .prepare_cached("DELETE FROM note_tags WHERE note_id = ?1")?
                .execute(params![id])?;
            self.conn
                .prepare_cached("DELETE FROM notes_meta WHERE id = ?1")?
                .execute(params![id])?;
            let rev = self.bump_db_rev()?;
            self.record_vec_changelog(rev, id, "D")?;
            Ok(rev)
        })?;

        let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.loaded {
            guard.remove_row(id);
            if rev >= guard.db_rev {
                guard.db_rev = rev;
            }
        }
        Ok(())
    }

    /// 刷新卡片活跃度（仅更新 SQLite 索引，绝不改动磁盘 Markdown 文件），用于“纸张氧化”重新点亮
    pub fn touch_note(&self, id: &str) -> Result<()> {
        let now = Local::now().to_rfc3339();
        self.conn
            .prepare_cached(
                "UPDATE notes_meta SET last_touched_at = ?2, touch_count = COALESCE(touch_count, 0) + 1 WHERE id = ?1",
            )?
            .execute(params![id, now])?;
        Ok(())
    }

    /// 快速统计回收站笔记数量（O(1) 索引计数，避免为角标数字拉取整份回收站列表）
    pub fn count_trash(&self) -> Result<usize> {
        let cnt: i64 = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM notes_meta WHERE in_trash = 1")?
            .query_row([], |r| r.get(0))?;
        Ok(cnt.max(0) as usize)
    }

    /// 轻量查询当前所有活跃主题去重列表（供 `collect_candidate_streams` 替代重型 `taxonomy_overview`）
    pub fn list_distinct_topics(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT nt.topic
             FROM note_topics nt
             JOIN notes_meta m ON m.id = nt.note_id
             WHERE m.in_trash = 0
             ORDER BY nt.topic ASC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_content_hash(&self, id: &str) -> Result<Option<String>> {
        let res = self
            .conn
            .prepare_cached("SELECT content_hash FROM notes_meta WHERE id = ?1")?
            .query_row(params![id], |row| row.get(0))
            .optional()?;
        Ok(res)
    }

    pub fn get_note_created_at(&self, id: &str) -> Result<Option<DateTime<Local>>> {
        let raw: Option<String> = self
            .conn
            .prepare_cached("SELECT created_at FROM notes_meta WHERE id = ?1")?
            .query_row(params![id], |row| row.get(0))
            .optional()?;
        Ok(raw.and_then(|s| {
            DateTime::parse_from_rfc3339(&s)
                .map(|d| d.with_timezone(&Local))
                .ok()
        }))
    }

    /// 按 IDs 批量读取 StreamCard（不含 transcript_text），供前端精准局部刷新
    pub fn get_stream_cards_by_ids(&self, ids: &[String]) -> Result<Vec<StreamCard>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique_ids = Vec::with_capacity(ids.len());
        let mut seen = HashSet::new();
        for id in ids {
            if seen.insert(id.as_str()) {
                unique_ids.push(id.clone());
            }
        }

        let now = Local::now();
        let mut by_id: HashMap<String, StreamCard> = HashMap::with_capacity(unique_ids.len());

        for chunk in unique_ids.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "
                SELECT id, title, title_source, summary, created_at, updated_at, deleted_at,
                       version, topics_json, topics_locked, tags_json,
                       has_image, has_code, has_todo, has_link, has_audio, recording_count,
                       body_raw, last_touched_at, touch_count
                FROM notes_meta
                WHERE id IN ({})
                ",
                placeholders
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params: Vec<Value> = chunk.iter().cloned().map(Value::Text).collect();
            let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
                row_to_stream_card(row, now)
            })?;
            for r in rows {
                let card = r?;
                by_id.insert(card.note.id.clone(), card);
            }
        }

        let mut out = Vec::with_capacity(unique_ids.len());
        for id in unique_ids {
            if let Some(card) = by_id.remove(&id) {
                out.push(card);
            }
        }
        Ok(out)
    }

    /// 从 SQLite 直接按主题列表查找受影响的活跃笔记 ID（供删流 / 改名流 / 映射重洗精准定位）
    pub fn find_note_ids_by_topics(
        &self,
        topics: &[String],
        unlocked_only: bool,
    ) -> Result<Vec<String>> {
        if topics.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique = Vec::new();
        let mut seen = HashSet::new();
        for t in topics {
            let trimmed = t.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                unique.push(trimmed.to_string());
            }
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }

        let mut out_set = HashSet::new();
        let mut out = Vec::new();
        for chunk in unique.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let lock_clause = if unlocked_only {
                " AND m.topics_locked = 0"
            } else {
                ""
            };
            let sql = format!(
                "
                SELECT DISTINCT nt.note_id
                FROM note_topics nt
                JOIN notes_meta m ON m.id = nt.note_id
                WHERE m.in_trash = 0{} AND nt.topic IN ({})
                ",
                lock_clause, placeholders
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params: Vec<Value> = chunk.iter().cloned().map(Value::Text).collect();
            let rows = stmt.query_map(params_from_iter(params.iter()), |r| r.get::<_, String>(0))?;
            for r in rows {
                let id = r?;
                if out_set.insert(id.clone()) {
                    out.push(id);
                }
            }
        }
        Ok(out)
    }

    /// 统计活跃笔记总数与已锁定笔记数（避免重洗全盘扫目录）
    pub fn count_active_and_locked(&self) -> Result<(usize, usize)> {
        let (total, locked): (i64, i64) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN topics_locked != 0 THEN 1 ELSE 0 END), 0)
             FROM notes_meta WHERE in_trash = 0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((total.max(0) as usize, locked.max(0) as usize))
    }

    /// 按 IDs 仅查询 title 与 summary（供聚类命名代表样本使用，零正文读取）
    pub fn load_titles_and_summaries(&self, ids: &[String]) -> Result<HashMap<String, (String, String)>> {
        let mut map = HashMap::with_capacity(ids.len());
        if ids.is_empty() {
            return Ok(map);
        }
        for chunk in ids.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT id, title, summary FROM notes_meta WHERE id IN ({})",
                placeholders
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params: Vec<Value> = chunk.iter().cloned().map(Value::Text).collect();
            let rows = stmt.query_map(params_from_iter(params.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })?;
            for r in rows {
                let (id, title, summary) = r?;
                map.insert(id, (title, summary));
            }
        }
        Ok(map)
    }

    /// 按 IDs 查询当前 topics（供重洗筛出真正发生变化的笔记，未变化的连磁盘都不读）
    pub fn load_topics_by_ids(&self, ids: &[String]) -> Result<HashMap<String, Vec<String>>> {
        let mut map = HashMap::with_capacity(ids.len());
        if ids.is_empty() {
            return Ok(map);
        }
        for chunk in ids.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT id, topics_json FROM notes_meta WHERE id IN ({})",
                placeholders
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params: Vec<Value> = chunk.iter().cloned().map(Value::Text).collect();
            let rows = stmt.query_map(params_from_iter(params.iter()), |r| {
                let id: String = r.get(0)?;
                let topics_json: String = r.get(1)?;
                Ok((id, topics_json))
            })?;
            for r in rows {
                let (id, topics_json) = r?;
                let topics: Vec<String> = serde_json::from_str(&topics_json).unwrap_or_default();
                map.insert(id, topics);
            }
        }
        Ok(map)
    }

    /// 直接从常驻 `VectorMatrixCache` 提取全部未锁定活跃笔记的扁平向量矩阵
    /// 返回 `(ids, flat_vectors, dims)`，完全避免 SQLite BLOB 解码与正文加载。
    pub fn extract_unlocked_vectors_for_clustering(
        &self,
        embedder: &dyn Embedder,
    ) -> Result<(Vec<String>, Vec<f32>, usize)> {
        self.ensure_vector_cache_loaded(embedder.model_id())?;
        let guard = self.vector_cache.read().unwrap_or_else(|e| e.into_inner());
        let dims = guard.dims;
        if dims == 0 || guard.ids.is_empty() {
            return Ok((Vec::new(), Vec::new(), 0));
        }

        let mut ids = Vec::with_capacity(guard.ids.len());
        let mut flat = Vec::with_capacity(guard.data.len());
        for row in 0..guard.ids.len() {
            if guard.locked_by_row[row] {
                continue;
            }
            ids.push(guard.ids[row].clone());
            flat.extend_from_slice(&guard.data[row * dims..(row + 1) * dims]);
        }
        Ok((ids, flat, dims))
    }

    /// 读取或批量计算辅助向量（纠偏样本 / 候选流名），双层缓存（内存 + `auxiliary_embeddings` 表）按 `text_hash` 自动失效
    pub fn load_or_compute_auxiliary_vectors(
        &self,
        items: &[(String, String)], // (cache_key, text)
        embedder: &dyn Embedder,
        as_query: bool,
    ) -> Result<HashMap<String, Vec<f32>>> {
        let mut result = HashMap::with_capacity(items.len());
        if items.is_empty() {
            return Ok(result);
        }
        let model_id = embedder.model_id();

        // 1. 先查内存缓存
        let mut mem_misses: Vec<(&str, &str, String)> = Vec::new();
        {
            let guard = self.vector_cache.read().unwrap_or_else(|e| e.into_inner());
            for (key, text) in items {
                let text_hash = sha256_hex(text);
                if let Some((cached_hash, vec)) =
                    guard.aux_vectors.get(&(model_id.to_string(), key.clone()))
                {
                    if *cached_hash == text_hash {
                        result.insert(key.clone(), vec.clone());
                        continue;
                    }
                }
                mem_misses.push((key.as_str(), text.as_str(), text_hash));
            }
        }
        if mem_misses.is_empty() {
            return Ok(result);
        }

        // 2. 查 SQLite `auxiliary_embeddings`
        let mut db_hits: Vec<(String, String, Vec<f32>)> = Vec::new();
        let mut db_misses: Vec<(String, String, String)> = Vec::new();
        let mut db_found: HashMap<String, (String, Vec<u8>)> = HashMap::new();

        for chunk in mem_misses.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT cache_key, text_hash, vector FROM auxiliary_embeddings
                 WHERE model_id = ? AND cache_key IN ({})",
                placeholders
            );
            if let Ok(mut stmt) = self.conn.prepare(&sql) {
                let mut p = Vec::with_capacity(chunk.len() + 1);
                p.push(Value::Text(model_id.to_string()));
                for (k, _, _) in chunk {
                    p.push(Value::Text((*k).to_string()));
                }
                if let Ok(rows) = stmt.query_map(params_from_iter(p.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                }) {
                    for r in rows.flatten() {
                        db_found.insert(r.0, (r.1, r.2));
                    }
                }
            }
        }

        for (key, text, text_hash) in mem_misses {
            if let Some((stored_hash, blob)) = db_found.get(key) {
                if *stored_hash == text_hash {
                    let vec = decode_vector_le(blob);
                    if !vec.is_empty() {
                        result.insert(key.to_string(), vec.clone());
                        db_hits.push((key.to_string(), text_hash, vec));
                        continue;
                    }
                }
            }
            db_misses.push((key.to_string(), text.to_string(), text_hash));
        }

        // 3. 批量计算未命中项
        let mut newly_computed: Vec<(String, String, Vec<f32>)> = Vec::new();
        if !db_misses.is_empty() {
            let computed_vecs: Vec<Option<Vec<f32>>> = if as_query {
                db_misses
                    .iter()
                    .map(|(_, text, _)| embedder.try_embed_query(text))
                    .collect()
            } else {
                let texts: Vec<String> = db_misses.iter().map(|(_, t, _)| t.clone()).collect();
                embedder.try_embed_documents_batch(&texts)
            };

            for ((key, _, text_hash), maybe_vec) in db_misses.into_iter().zip(computed_vecs) {
                if let Some(vec) = maybe_vec {
                    if !vec.is_empty() {
                        result.insert(key.clone(), vec.clone());
                        newly_computed.push((key, text_hash, vec));
                    }
                }
            }
        }

        // 4. 回写 SQLite（仅读写连接）
        if !self.read_only && !newly_computed.is_empty() {
            if self.conn.execute_batch("BEGIN IMMEDIATE;").is_ok() {
                let ok = (|| -> Result<()> {
                    let mut stmt = self.conn.prepare(
                        "INSERT INTO auxiliary_embeddings (cache_key, model_id, text_hash, vector)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(cache_key, model_id) DO UPDATE SET
                            text_hash = excluded.text_hash,
                            vector = excluded.vector",
                    )?;
                    for (key, text_hash, vec) in &newly_computed {
                        let blob = encode_vector_le(vec);
                        stmt.execute(params![key, model_id, text_hash, blob])?;
                    }
                    Ok(())
                })();
                if ok.is_ok() {
                    let _ = self.conn.execute_batch("COMMIT;");
                } else {
                    let _ = self.conn.execute_batch("ROLLBACK;");
                }
            }
        }

        // 5. 回填内存缓存（带容量上限保护防无限增长）
        if !db_hits.is_empty() || !newly_computed.is_empty() {
            let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
            if guard.aux_vectors.len() + db_hits.len() + newly_computed.len()
                > MAX_AUX_VECTOR_CACHE_ENTRIES
            {
                guard.aux_vectors.clear();
            }
            for (key, text_hash, vec) in db_hits.into_iter().chain(newly_computed.into_iter()) {
                guard
                    .aux_vectors
                    .insert((model_id.to_string(), key), (text_hash, vec));
            }
        }

        Ok(result)
    }

    pub fn list_notes(&self, filter: &ListNotesFilter, in_trash: bool) -> Result<Vec<NoteSummary>> {
        let mut conditions = vec!["m.in_trash = ?".to_string()];
        let mut params: Vec<Value> = vec![Value::Integer(in_trash as i64)];

        if let Some(ref topic) = filter.topic {
            conditions.push(
                "EXISTS (SELECT 1 FROM note_topics nt WHERE nt.note_id = m.id AND nt.topic = ?)"
                    .to_string(),
            );
            params.push(Value::Text(topic.clone()));
        }
        if let Some(ref tag) = filter.tag {
            conditions.push(
                "EXISTS (SELECT 1 FROM note_tags tg WHERE tg.note_id = m.id AND tg.tag_lc = ?)"
                    .to_string(),
            );
            params.push(Value::Text(tag.to_lowercase()));
        }
        if filter.uncategorized_only {
            conditions
                .push("NOT EXISTS (SELECT 1 FROM note_topics nt WHERE nt.note_id = m.id)".to_string());
        }

        let limit = filter.limit.unwrap_or(100) as i64;
        let offset = filter.offset.unwrap_or(0) as i64;
        params.push(Value::Integer(limit));
        params.push(Value::Integer(offset));

        let sql = format!(
            "
            SELECT m.id, m.title, m.title_source, m.summary, m.created_at, m.updated_at, m.deleted_at,
                   m.version, m.topics_json, m.topics_locked, m.tags_json,
                   m.has_image, m.has_code, m.has_todo, m.has_link, m.has_audio, m.recording_count
            FROM notes_meta m
            WHERE {}
            ORDER BY m.updated_at_ms DESC, m.id DESC
            LIMIT ? OFFSET ?
            ",
            conditions.join(" AND ")
        );

        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), row_to_summary)?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }

    /// 列出回收站中全部笔记（不设 100 条截断，供回收站展示、全量清空与过期清理使用）
    pub fn list_notes_all_trash(&self) -> Result<Vec<NoteSummary>> {
        let mut stmt = self.conn.prepare_cached(
            "
            SELECT m.id, m.title, m.title_source, m.summary, m.created_at, m.updated_at, m.deleted_at,
                   m.version, m.topics_json, m.topics_locked, m.tags_json,
                   m.has_image, m.has_code, m.has_todo, m.has_link, m.has_audio, m.recording_count
            FROM notes_meta m
            WHERE m.in_trash = 1
            ORDER BY m.updated_at_ms DESC, m.id DESC
            ",
        )?;
        let rows = stmt.query_map([], row_to_summary)?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }

    /// 构造 `SearchQuery` 的结构化过滤 WHERE 子句（不含关键词条件）
    fn build_search_structured_where(q: &SearchQuery) -> (String, Vec<Value>, bool) {
        let mut conditions = vec!["m.in_trash = 0".to_string()];
        let mut params: Vec<Value> = Vec::new();
        let mut has_extra_filter = false;

        if q.uncategorized_only {
            conditions.push(
                "NOT EXISTS (SELECT 1 FROM note_topics nt WHERE nt.note_id = m.id)".to_string(),
            );
            has_extra_filter = true;
        }
        if let Some(ref topic) = q.topic {
            conditions.push(
                "EXISTS (SELECT 1 FROM note_topics nt WHERE nt.note_id = m.id AND nt.topic = ?)"
                    .to_string(),
            );
            params.push(Value::Text(topic.clone()));
            has_extra_filter = true;
        }
        if let Some(ref tag) = q.tag {
            conditions.push(
                "EXISTS (SELECT 1 FROM note_tags tg WHERE tg.note_id = m.id AND tg.tag_lc = ?)"
                    .to_string(),
            );
            params.push(Value::Text(tag.to_lowercase()));
            has_extra_filter = true;
        }
        if let Some(v) = q.has_image {
            conditions.push("m.has_image = ?".to_string());
            params.push(Value::Integer(v as i64));
            has_extra_filter = true;
        }
        if let Some(v) = q.has_code {
            conditions.push("m.has_code = ?".to_string());
            params.push(Value::Integer(v as i64));
            has_extra_filter = true;
        }
        if let Some(v) = q.has_todo {
            conditions.push("m.has_todo = ?".to_string());
            params.push(Value::Integer(v as i64));
            has_extra_filter = true;
        }
        if let Some(v) = q.has_link {
            conditions.push("m.has_link = ?".to_string());
            params.push(Value::Integer(v as i64));
            has_extra_filter = true;
        }
        if let Some(since) = q.since {
            conditions.push("m.updated_at_ms >= ?".to_string());
            params.push(Value::Integer(since.timestamp_millis()));
            has_extra_filter = true;
        }
        if let Some(until) = q.until {
            conditions.push("m.updated_at_ms <= ?".to_string());
            params.push(Value::Integer(until.timestamp_millis()));
            has_extra_filter = true;
        }

        (conditions.join(" AND "), params, has_extra_filter)
    }

    /// 混合检索（FTS5 下推 + 常驻连续向量矩阵点积 + 仅按 Top-K IDs 回表生成高亮片段）
    pub fn search(&self, q: &SearchQuery, embedder: &dyn Embedder) -> Result<Vec<SearchHit>> {
        let limit = q.limit.unwrap_or(20);
        let offset = q.offset.unwrap_or(0);
        let (where_sql, base_params, has_extra_filter) = Self::build_search_structured_where(q);

        let query_trimmed = q.query.trim();
        // 空关键词时，直接 SQL 按结构化过滤 + 最近更新时间分页返回，不碰 body_raw/transcript_text
        if query_trimmed.is_empty() {
            let mut params = base_params;
            params.push(Value::Integer(limit as i64));
            params.push(Value::Integer(offset as i64));
            let sql = format!(
                "
                SELECT m.id, m.title, m.title_source, m.summary, m.created_at, m.updated_at, m.deleted_at,
                       m.version, m.topics_json, m.topics_locked, m.tags_json,
                       m.has_image, m.has_code, m.has_todo, m.has_link, m.has_audio, m.recording_count
                FROM notes_meta m
                WHERE {}
                ORDER BY m.updated_at_ms DESC, m.id DESC
                LIMIT ? OFFSET ?
                ",
                where_sql
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(params.iter()), row_to_summary)?;
            let mut hits = Vec::new();
            for r in rows {
                let note = r?;
                let snippet = note.summary.clone();
                hits.push(SearchHit {
                    note,
                    snippet,
                    match_line: None,
                    score: 1.0,
                    match_kind: MatchKind::Keyword,
                });
            }
            return Ok(hits);
        }

        let query_tokens = tokenize_for_query(query_trimmed);

        // 1. 关键词 FTS5 检索（下推结构化过滤 + 不足 20 条时 SQL 子串兜底）
        let keyword_ranked = if q.mode != SearchMode::Semantic {
            self.run_fts_search_sql(&query_tokens, query_trimmed, &where_sql, &base_params)?
        } else {
            Vec::new()
        };

        // 2. 语义检索（直接基于常驻连续向量矩阵元数据位标志零 SQL 过滤 + NEON SIMD 点积）
        let semantic_ranked = if q.mode != SearchMode::Keyword {
            self.run_semantic_search_filtered(query_trimmed, has_extra_filter.then_some(q), embedder)?
        } else {
            Vec::new()
        };

        // 3. 排序融合
        let kw_set: HashSet<&str> = keyword_ranked.iter().map(|(id, _)| id.as_str()).collect();
        let sem_set: HashSet<&str> = semantic_ranked.iter().map(|(id, _)| id.as_str()).collect();

        let merged: Vec<(String, f64, MatchKind)> = match q.mode {
            SearchMode::Keyword => keyword_ranked
                .iter()
                .map(|(id, sc)| (id.clone(), *sc, MatchKind::Keyword))
                .collect(),
            SearchMode::Semantic => semantic_ranked
                .iter()
                .map(|(id, sc)| (id.clone(), *sc, MatchKind::Semantic))
                .collect(),
            SearchMode::Hybrid => {
                let kw_ids: Vec<String> = keyword_ranked.iter().map(|(id, _)| id.clone()).collect();
                let sem_ids: Vec<String> =
                    semantic_ranked.iter().map(|(id, _)| id.clone()).collect();
                rrf_fuse(&kw_ids, &sem_ids, 60.0)
                    .into_iter()
                    .map(|(id, sc)| {
                        let kind = match (
                            kw_set.contains(id.as_str()),
                            sem_set.contains(id.as_str()),
                        ) {
                            (true, true) => MatchKind::Hybrid,
                            (true, false) => MatchKind::Keyword,
                            _ => MatchKind::Semantic,
                        };
                        (id, sc, kind)
                    })
                    .collect()
            }
        };

        let page_items: Vec<(String, f64, MatchKind)> =
            merged.into_iter().skip(offset).take(limit).collect();
        if page_items.is_empty() {
            return Ok(Vec::new());
        }

        // 4. 仅按最终 Top-K IDs 回表读取 body_raw 和 transcript_text 生成高亮片段
        let top_ids: Vec<String> = page_items.iter().map(|(id, _, _)| id.clone()).collect();
        let placeholders = vec!["?"; top_ids.len()].join(", ");
        let fetch_sql = format!(
            "
            SELECT id, title, title_source, summary, created_at, updated_at, deleted_at,
                   version, topics_json, topics_locked, tags_json,
                   has_image, has_code, has_todo, has_link, has_audio, recording_count,
                   body_raw, transcript_text
            FROM notes_meta
            WHERE id IN ({})
            ",
            placeholders
        );
        let mut stmt = self.conn.prepare_cached(&fetch_sql)?;
        let fetch_params: Vec<Value> = top_ids.into_iter().map(Value::Text).collect();
        let rows = stmt.query_map(params_from_iter(fetch_params.iter()), |row| {
            let summary = row_to_summary(row)?;
            let body: String = row.get(17)?;
            let transcript: String = row.get::<_, Option<String>>(18)?.unwrap_or_default();
            Ok((summary, body, transcript))
        })?;

        let mut fetched_map: HashMap<String, (NoteSummary, String, String)> = HashMap::new();
        for r in rows {
            let (s, body, transcript) = r?;
            fetched_map.insert(s.id.clone(), (s, body, transcript));
        }

        let mut hits = Vec::with_capacity(page_items.len());
        for (id, score, match_kind) in page_items {
            if let Some((note, body, transcript)) = fetched_map.remove(&id) {
                let (mut snippet, match_line) =
                    build_highlighted_snippet(&note.title, &body, &query_tokens, query_trimmed);
                if match_line.is_none() && !transcript.trim().is_empty() {
                    let (t_snippet, t_line) = build_highlighted_snippet(
                        &note.title,
                        &transcript,
                        &query_tokens,
                        query_trimmed,
                    );
                    if t_line.is_some() {
                        snippet = format!("[逐字稿] {}", t_snippet);
                    }
                }
                hits.push(SearchHit {
                    note,
                    snippet,
                    match_line,
                    score,
                    match_kind,
                });
            }
        }

        Ok(hits)
    }

    fn run_fts_search_sql(
        &self,
        tokens: &[String],
        raw_query: &str,
        where_sql: &str,
        base_params: &[Value],
    ) -> Result<Vec<(String, f64)>> {
        let mut scores: HashMap<String, f64> = HashMap::new();

        // 去重、过滤空串/双引号/NUL 并限制最大词项数，防超长查询触发 FTS5 表达式溢出或卡死
        let mut unique_tokens: Vec<String> = Vec::with_capacity(tokens.len().min(MAX_FTS_QUERY_TOKENS));
        let mut seen_tok: HashSet<String> = HashSet::new();
        for t in tokens {
            let cleaned: String = t
                .chars()
                .filter(|&c| c != '"' && c != '\0')
                .collect();
            if cleaned.is_empty() {
                continue;
            }
            if seen_tok.insert(cleaned.clone()) {
                unique_tokens.push(cleaned);
                if unique_tokens.len() >= MAX_FTS_QUERY_TOKENS {
                    break;
                }
            }
        }

        if !unique_tokens.is_empty() {
            // 多词查询优先按 AND 精确缩小候选集（速度通常比 OR 快 5~20x，且相关度更高）；
            // 若 AND 命中不足 40 条，再回退 OR 保证召回率 100% 不降！
            let and_expr = if unique_tokens.len() >= 2 {
                Some(
                    unique_tokens
                        .iter()
                        .map(|t| format!("\"{}\"*", t))
                        .collect::<Vec<_>>()
                        .join(" AND "),
                )
            } else {
                None
            };
            let or_expr = unique_tokens
                .iter()
                .map(|t| format!("\"{}\"*", t))
                .collect::<Vec<_>>()
                .join(" OR ");

            let sql = format!(
                "
                SELECT m.id, bm25(notes_fts, 0.0, 4.0, 2.0, 3.0, 2.5, 1.0) AS rank
                FROM notes_fts f
                JOIN notes_meta m ON m.rowid = f.rowid
                WHERE notes_fts MATCH ? AND {}
                ORDER BY rank ASC
                LIMIT 150
                ",
                where_sql
            );

            let run_fts_query = |expr: &str, out: &mut HashMap<String, f64>, boost: f64| -> Result<()> {
                let mut params = Vec::with_capacity(base_params.len() + 1);
                params.push(Value::Text(expr.to_string()));
                params.extend(base_params.iter().cloned());
                let mut stmt = self.conn.prepare_cached(&sql)?;
                let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
                    let id: String = row.get(0)?;
                    let bm25_rank: f64 = row.get(1)?;
                    Ok((id, -bm25_rank))
                })?;
                for r in rows {
                    let (id, sc) = r?;
                    let val = (sc.max(0.01)) * boost;
                    out.entry(id)
                        .and_modify(|e| {
                            if val > *e {
                                *e = val;
                            }
                        })
                        .or_insert(val);
                }
                Ok(())
            };

            if let Some(ref expr) = and_expr {
                run_fts_query(expr, &mut scores, 1.25)?;
            }
            if scores.len() < 40 {
                run_fts_query(&or_expr, &mut scores, 1.0)?;
            }

            // 2. 独立主题 FTS5：仅当存在匹配该词项的主题名时查询
            let topics_expr = if scores.len() >= 40 {
                and_expr.as_deref().unwrap_or(or_expr.as_str())
            } else {
                or_expr.as_str()
            };
            let topics_sql = format!(
                "
                SELECT m.id, bm25(notes_topics_fts, 0.0, 3.0) AS rank
                FROM notes_topics_fts tf
                JOIN notes_meta m ON m.rowid = tf.rowid
                WHERE notes_topics_fts MATCH ? AND {}
                ORDER BY rank ASC
                LIMIT 100
                ",
                where_sql
            );
            let mut t_params = Vec::with_capacity(base_params.len() + 1);
            t_params.push(Value::Text(topics_expr.to_string()));
            t_params.extend(base_params.iter().cloned());

            if let Ok(mut t_stmt) = self.conn.prepare_cached(&topics_sql) {
                if let Ok(rows) = t_stmt.query_map(params_from_iter(t_params.iter()), |row| {
                    let id: String = row.get(0)?;
                    let bm25_rank: f64 = row.get(1)?;
                    Ok((id, (-bm25_rank).max(0.01)))
                }) {
                    for r in rows.flatten() {
                        *scores.entry(r.0).or_insert(0.0) += r.1;
                    }
                }
            }
        }

        // 3. 当 FTS5 命中不足 20 条时，用 FTS5 trigram 索引进行 O(log N) 子串兜底，彻底消灭 INSTR 全表扫描！
        let clean_raw: String = raw_query
            .chars()
            .filter(|&c| c != '\0')
            .take(128)
            .collect();
        let char_len = clean_raw.chars().count();
        if scores.len() < 20 && char_len >= 3 {
            let tri_expr = format!("\"{}\"", clean_raw.replace('"', "\"\""));
            let sql = format!(
                "
                SELECT m.id, bm25(notes_trigram, 5.0, 2.0) AS rank
                FROM notes_trigram t
                JOIN notes_meta m ON m.rowid = t.rowid
                WHERE notes_trigram MATCH ? AND {}
                ORDER BY rank ASC
                LIMIT 50
                ",
                where_sql
            );
            let mut params = Vec::with_capacity(base_params.len() + 1);
            params.push(Value::Text(tri_expr));
            params.extend(base_params.iter().cloned());

            if let Ok(mut stmt) = self.conn.prepare_cached(&sql) {
                if let Ok(rows) = stmt.query_map(params_from_iter(params.iter()), |row| {
                    let id: String = row.get(0)?;
                    let bm25_rank: f64 = row.get(1)?;
                    Ok((id, (-bm25_rank).max(0.5)))
                }) {
                    for r in rows.flatten() {
                        *scores.entry(r.0).or_insert(0.0) += r.1;
                    }
                }
            }
        } else if scores.is_empty() && !clean_raw.is_empty() && char_len < 3 && unique_tokens.is_empty() {
            // 极罕见的 1~2 字符纯符号查询：仅扫描轻量 title 列，绝不全表扫描 body_raw / transcript_text
            let raw_l = clean_raw.to_lowercase();
            let sql = format!(
                "
                SELECT m.id
                FROM notes_meta m
                WHERE {} AND instr(lower(m.title), ?) > 0
                LIMIT 30
                ",
                where_sql
            );
            let mut params = Vec::with_capacity(base_params.len() + 1);
            params.extend(base_params.iter().cloned());
            params.push(Value::Text(raw_l));
            if let Ok(mut stmt) = self.conn.prepare_cached(&sql) {
                if let Ok(rows) = stmt.query_map(params_from_iter(params.iter()), |r| {
                    r.get::<_, String>(0)
                }) {
                    for r in rows.flatten() {
                        *scores.entry(r).or_insert(0.0) += 3.0;
                    }
                }
            }
        }

        let mut ranked: Vec<(String, f64)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        Ok(ranked)
    }

    fn run_semantic_search_filtered(
        &self,
        raw_query: &str,
        search_filter: Option<&SearchQuery>,
        embedder: &dyn Embedder,
    ) -> Result<Vec<(String, f64)>> {
        let Some(q_vec) = embedder.try_embed_query(raw_query) else {
            return Ok(Vec::new());
        };
        self.ensure_vector_cache_loaded(embedder.model_id())?;
        let threshold = embedder.semantic_search_threshold();

        let guard = self.vector_cache.read().unwrap_or_else(|e| e.into_inner());
        let dims = guard.dims;
        if dims == 0 || q_vec.len() != dims || guard.ids.is_empty() {
            return Ok(Vec::new());
        }

        // 零 SQL 过滤 + 零 HashSet 分配：直接用常驻缓存的位标志/主题/标签/时间戳内联过滤，仅对 Top-50 克隆 ID
        let mut scored: Vec<(usize, f64)> = Vec::new();
        for row in 0..guard.ids.len() {
            if let Some(q) = search_filter {
                if !guard.row_matches_search_filter(row, q) {
                    continue;
                }
            }
            let row_vec = &guard.data[row * dims..(row + 1) * dims];
            let sim = dot_product(&q_vec, row_vec);
            if sim >= threshold {
                scored.push((row, sim));
            }
        }

        const TOP_K: usize = 50;
        if scored.len() > TOP_K {
            scored.select_nth_unstable_by(TOP_K, |a, b| {
                b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
            });
            scored.truncate(TOP_K);
        }
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        let ranked: Vec<(String, f64)> = scored
            .into_iter()
            .map(|(row, sim)| (guard.ids[row].clone(), sim))
            .collect();
        Ok(ranked)
    }

    fn run_semantic_search_stream_filtered(
        &self,
        raw_query: &str,
        stream_filter: Option<&StreamQuery>,
        embedder: &dyn Embedder,
    ) -> Result<Vec<(String, f64)>> {
        let Some(q_vec) = embedder.try_embed_query(raw_query) else {
            return Ok(Vec::new());
        };
        self.ensure_vector_cache_loaded(embedder.model_id())?;
        let threshold = embedder.semantic_search_threshold();

        let guard = self.vector_cache.read().unwrap_or_else(|e| e.into_inner());
        let dims = guard.dims;
        if dims == 0 || q_vec.len() != dims || guard.ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut scored: Vec<(usize, f64)> = Vec::new();
        for row in 0..guard.ids.len() {
            if let Some(q) = stream_filter {
                if !guard.row_matches_stream_filter(row, q) {
                    continue;
                }
            }
            let row_vec = &guard.data[row * dims..(row + 1) * dims];
            let sim = dot_product(&q_vec, row_vec);
            if sim >= threshold {
                scored.push((row, sim));
            }
        }

        const TOP_K: usize = 50;
        if scored.len() > TOP_K {
            scored.select_nth_unstable_by(TOP_K, |a, b| {
                b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
            });
            scored.truncate(TOP_K);
        }
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        let ranked: Vec<(String, f64)> = scored
            .into_iter()
            .map(|(row, sim)| (guard.ids[row].clone(), sim))
            .collect();
        Ok(ranked)
    }

    /// 语义相关笔记推荐（直接基于常驻连续向量矩阵高速点积 + 仅按 Top-K IDs 回表查摘要）
    pub fn related_notes(
        &self,
        note_id: &str,
        limit: usize,
        embedder: &dyn Embedder,
    ) -> Result<Vec<RelatedNote>> {
        Ok(self
            .related_notes_with_total(note_id, limit, embedder)?
            .items)
    }

    /// 语义相关笔记推荐（带真实命中总数与是否有更多标记）
    pub fn related_notes_with_total(
        &self,
        note_id: &str,
        limit: usize,
        embedder: &dyn Embedder,
    ) -> Result<RelatedNotesResult> {
        if limit == 0 {
            return Ok(RelatedNotesResult {
                items: Vec::new(),
                total: 0,
                has_more: false,
            });
        }
        self.ensure_vector_cache_loaded(embedder.model_id())?;
        let threshold = embedder.related_threshold();

        let (top_pairs, total_matched): (Vec<(String, f64)>, usize) = {
            let guard = self.vector_cache.read().unwrap_or_else(|e| e.into_inner());
            let dims = guard.dims;
            if dims == 0 {
                return Ok(RelatedNotesResult {
                    items: Vec::new(),
                    total: 0,
                    has_more: false,
                });
            }
            let Some(&target_row) = guard.id_to_row.get(note_id) else {
                return Ok(RelatedNotesResult {
                    items: Vec::new(),
                    total: 0,
                    has_more: false,
                });
            };
            let target_vec = &guard.data[target_row * dims..(target_row + 1) * dims];
            let mut scored: Vec<(usize, f64)> = Vec::new();
            for row in 0..guard.ids.len() {
                if row == target_row {
                    continue;
                }
                let row_vec = &guard.data[row * dims..(row + 1) * dims];
                let sim = dot_product(target_vec, row_vec);
                if sim >= threshold {
                    scored.push((row, sim));
                }
            }
            let total_matched = scored.len();
            if scored.len() > limit {
                scored.select_nth_unstable_by(limit, |a, b| {
                    b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
                });
                scored.truncate(limit);
            }
            scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            let top_pairs: Vec<(String, f64)> = scored
                .into_iter()
                .map(|(row, sim)| (guard.ids[row].clone(), sim))
                .collect();
            (top_pairs, total_matched)
        };

        if top_pairs.is_empty() {
            return Ok(RelatedNotesResult {
                items: Vec::new(),
                total: 0,
                has_more: false,
            });
        }

        let placeholders = vec!["?"; top_pairs.len()].join(", ");
        let sql = format!(
            "
            SELECT id, title, title_source, summary, created_at, updated_at, deleted_at,
                   version, topics_json, topics_locked, tags_json,
                   has_image, has_code, has_todo, has_link, has_audio, recording_count
            FROM notes_meta
            WHERE in_trash = 0 AND id IN ({})
            ",
            placeholders
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let params: Vec<Value> = top_pairs
            .iter()
            .map(|(id, _)| Value::Text(id.clone()))
            .collect();
        let rows = stmt.query_map(params_from_iter(params.iter()), row_to_summary)?;

        let mut summary_map: HashMap<String, NoteSummary> = HashMap::with_capacity(top_pairs.len());
        for r in rows {
            let s = r?;
            summary_map.insert(s.id.clone(), s);
        }

        let requested_count = top_pairs.len();
        let mut out = Vec::with_capacity(requested_count);
        for (id, sim) in top_pairs {
            if let Some(note) = summary_map.remove(&id) {
                out.push(RelatedNote {
                    note,
                    similarity: sim,
                    reason: format!("语义相似度 {:.0}%", sim * 100.0),
                });
            }
        }
        let missing = requested_count.saturating_sub(out.len());
        let total = total_matched.saturating_sub(missing).max(out.len());
        let has_more = total > out.len();
        Ok(RelatedNotesResult {
            items: out,
            total,
            has_more,
        })
    }

    pub fn load_embeddings_for_clustering(
        &self,
        embedder: &dyn Embedder,
    ) -> Result<Vec<(String, String, Vec<f32>)>> {
        let mut stmt = self.conn.prepare(
            "
            SELECT m.id, m.title, m.body_raw, e.vector
            FROM notes_meta m
            JOIN note_embeddings e ON e.note_id = m.id
            WHERE m.in_trash = 0 AND m.topics_locked = 0 AND e.model_id = ?1
            ",
        )?;
        let rows = stmt.query_map(params![embedder.model_id()], |row| {
            let id: String = row.get(0)?;
            let title: String = row.get(1)?;
            let body: String = row.get(2)?;
            let blob: Vec<u8> = row.get(3)?;
            Ok((id, format!("{}\n{}", title, body), decode_vector_le(&blob)))
        })?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 返回每个已有主题的 L2 归一化质心向量（零拷贝共享 Arc，配合增量质心实现 O(1) 热点读取）
    pub fn load_topic_centroids_arc(
        &self,
        embedder: &dyn Embedder,
    ) -> Result<Arc<HashMap<String, Vec<f32>>>> {
        self.ensure_vector_cache_loaded(embedder.model_id())?;
        {
            let guard = self.vector_cache.read().unwrap_or_else(|e| e.into_inner());
            if !guard.centroids_dirty {
                return Ok(Arc::clone(&guard.centroids_arc));
            }
        }
        let mut guard = self.vector_cache.write().unwrap_or_else(|e| e.into_inner());
        guard.rebuild_centroids_if_dirty();
        Ok(Arc::clone(&guard.centroids_arc))
    }

    /// 返回每个已有主题的 L2 归一化质心向量（优先复用常驻 `VectorMatrixCache` 质心缓存，零 SQL 全表扫描）
    pub fn load_topic_centroids(&self, embedder: &dyn Embedder) -> Result<HashMap<String, Vec<f32>>> {
        let arc = self.load_topic_centroids_arc(embedder)?;
        Ok((*arc).clone())
    }

    /// 分类与标签总览：全量走 `note_topics` / `note_tags` SQL 聚合，零全表 JSON 反序列化
    pub fn taxonomy_overview(
        &self,
        active_days: u32,
        correction_count: usize,
    ) -> Result<TaxonomyOverview> {
        let total_notes: i64 = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM notes_meta WHERE in_trash = 0")?
            .query_row([], |r| r.get(0))?;
        let uncategorized_count: i64 = self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) FROM notes_meta m
                 WHERE m.in_trash = 0
                   AND NOT EXISTS (SELECT 1 FROM note_topics nt WHERE nt.note_id = m.id)",
            )?
            .query_row([], |r| r.get(0))?;

        let cutoff_ms = (Local::now() - Duration::days(active_days as i64)).timestamp_millis();

        let mut stmt_topics = self.conn.prepare_cached(
            "
            SELECT nt.topic, COUNT(*) AS cnt, MAX(m.updated_at_ms) AS max_u_ms
            FROM note_topics nt
            JOIN notes_meta m ON m.id = nt.note_id
            WHERE m.in_trash = 0
            GROUP BY nt.topic
            ORDER BY cnt DESC, nt.topic ASC
            ",
        )?;
        let topic_rows = stmt_topics.query_map([], |row| {
            let name: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            let max_u_ms: Option<i64> = row.get(2)?;
            Ok((name, count.max(0) as usize, max_u_ms))
        })?;

        let mut active_topics = Vec::new();
        let mut archived_topics = Vec::new();
        for r in topic_rows {
            let (name, note_count, max_u_ms) = r?;
            let last_updated = max_u_ms.and_then(|ms| {
                DateTime::from_timestamp_millis(ms).map(|dt| dt.with_timezone(&Local))
            });
            let active = max_u_ms.map(|ms| ms >= cutoff_ms).unwrap_or(false);
            let info = TopicInfo {
                name,
                note_count,
                last_updated,
                active,
            };
            if active {
                active_topics.push(info);
            } else {
                archived_topics.push(info);
            }
        }

        let mut stmt_tags = self.conn.prepare_cached(
            "
            SELECT tg.tag_raw, COUNT(*) AS cnt
            FROM note_tags tg
            JOIN notes_meta m ON m.id = tg.note_id
            WHERE m.in_trash = 0
            GROUP BY tg.tag_raw
            ORDER BY cnt DESC, tg.tag_raw ASC
            LIMIT 30
            ",
        )?;
        let tag_rows = stmt_tags.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as usize))
        })?;
        let mut top_tags = Vec::new();
        for r in tag_rows {
            top_tags.push(r?);
        }

        Ok(TaxonomyOverview {
            active_topics,
            archived_topics,
            top_tags,
            total_notes: total_notes.max(0) as usize,
            uncategorized_count: uncategorized_count.max(0) as usize,
            correction_count,
        })
    }

    /// 构造无限流 SQL 基础过滤条件（不含游标与锚点，支持内嵌关键词收窄）
    /// 返回 `Ok(None)` 表示关键词命中集为空，调用方可直接短路返回空页。
    fn build_stream_base_where(
        &self,
        q: &StreamQuery,
        embedder: &dyn Embedder,
    ) -> Result<Option<(String, Vec<Value>)>> {
        let mut conditions = vec!["m.in_trash = ?".to_string()];
        let mut params: Vec<Value> = vec![Value::Integer(q.in_trash as i64)];
        let mut has_extra_filter = false;

        if let Some(ref topic) = q.topic {
            conditions.push(
                "EXISTS (SELECT 1 FROM note_topics nt WHERE nt.note_id = m.id AND nt.topic = ?)"
                    .to_string(),
            );
            params.push(Value::Text(topic.clone()));
            has_extra_filter = true;
        }
        if let Some(ref tag) = q.tag {
            conditions.push(
                "EXISTS (SELECT 1 FROM note_tags tg WHERE tg.note_id = m.id AND tg.tag_lc = ?)"
                    .to_string(),
            );
            params.push(Value::Text(tag.to_lowercase()));
            has_extra_filter = true;
        }
        if q.uncategorized_only {
            conditions
                .push("NOT EXISTS (SELECT 1 FROM note_topics nt WHERE nt.note_id = m.id)".to_string());
            has_extra_filter = true;
        }
        if let Some(v) = q.has_image {
            conditions.push("m.has_image = ?".to_string());
            params.push(Value::Integer(v as i64));
            has_extra_filter = true;
        }
        if let Some(v) = q.has_code {
            conditions.push("m.has_code = ?".to_string());
            params.push(Value::Integer(v as i64));
            has_extra_filter = true;
        }
        if let Some(v) = q.has_todo {
            conditions.push("m.has_todo = ?".to_string());
            params.push(Value::Integer(v as i64));
            has_extra_filter = true;
        }
        if let Some(v) = q.has_link {
            conditions.push("m.has_link = ?".to_string());
            params.push(Value::Integer(v as i64));
            has_extra_filter = true;
        }

        let query_trimmed = q.query.as_deref().map(str::trim).unwrap_or("");
        if !query_trimmed.is_empty() {
            if q.in_trash {
                let ql = query_trimmed.to_lowercase();
                conditions.push(
                    "(instr(lower(m.title), ?) > 0 OR instr(lower(m.body_raw), ?) > 0 OR (m.transcript_text != '' AND instr(lower(m.transcript_text), ?) > 0) OR instr(lower(m.topics_json), ?) > 0 OR instr(lower(m.tags_json), ?) > 0)".to_string(),
                );
                for _ in 0..5 {
                    params.push(Value::Text(ql.clone()));
                }
            } else {
                let base_where = conditions.join(" AND ");
                let tokens = tokenize_for_query(query_trimmed);
                let kw = self.run_fts_search_sql(&tokens, query_trimmed, &base_where, &params)?;
                let sem = self.run_semantic_search_stream_filtered(
                    query_trimmed,
                    has_extra_filter.then_some(q),
                    embedder,
                )?;

                let mut matched_ids: Vec<String> = Vec::new();
                let mut seen = HashSet::new();
                for (id, _) in kw.into_iter().chain(sem.into_iter()) {
                    if seen.insert(id.clone()) {
                        matched_ids.push(id);
                    }
                }
                if matched_ids.is_empty() {
                    return Ok(None);
                }
                // 控制 IN 列表在 SQLite 变量上限内
                matched_ids.truncate(500);
                let placeholders = vec!["?"; matched_ids.len()].join(", ");
                conditions.push(format!("m.id IN ({})", placeholders));
                for id in matched_ids {
                    params.push(Value::Text(id));
                }
            }
        }

        Ok(Some((conditions.join(" AND "), params)))
    }

    fn count_stream_matches(&self, base_where: &str, base_params: &[Value]) -> Result<usize> {
        let sql = format!("SELECT COUNT(*) FROM notes_meta m WHERE {}", base_where);
        let cnt: i64 = self
            .conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(base_params.iter()), |r| r.get(0))?;
        Ok(cnt.max(0) as usize)
    }

    fn exists_newer_than(
        &self,
        base_where: &str,
        base_params: &[Value],
        ts_ms: i64,
        id: Option<&str>,
    ) -> Result<bool> {
        let mut params = base_params.to_vec();
        let extra = if let Some(cid) = id {
            params.push(Value::Integer(ts_ms));
            params.push(Value::Integer(ts_ms));
            params.push(Value::Text(cid.to_string()));
            "(m.created_at_ms > ? OR (m.created_at_ms = ? AND m.id > ?))"
        } else {
            params.push(Value::Integer(ts_ms));
            "m.created_at_ms >= ?"
        };
        let sql = format!(
            "SELECT 1 FROM notes_meta m WHERE {} AND {} LIMIT 1",
            base_where, extra
        );
        let exists = self
            .conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(params.iter()), |r| r.get::<_, i64>(0))
            .optional()?
            .is_some();
        Ok(exists)
    }

    fn exists_older_than(
        &self,
        base_where: &str,
        base_params: &[Value],
        ts_ms: i64,
        id: &str,
    ) -> Result<bool> {
        let mut params = base_params.to_vec();
        params.push(Value::Integer(ts_ms));
        params.push(Value::Integer(ts_ms));
        params.push(Value::Text(id.to_string()));
        let sql = format!(
            "SELECT 1 FROM notes_meta m
             WHERE {} AND (m.created_at_ms < ? OR (m.created_at_ms = ? AND m.id < ?))
             LIMIT 1",
            base_where
        );
        let exists = self
            .conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(params.iter()), |r| r.get::<_, i64>(0))
            .optional()?
            .is_some();
        Ok(exists)
    }

    /// 面向「单主题（可叠加 has_image/code/todo/link 位标志）无 query/tag」的高频瀑布流极速路径：
    /// 直接在 `idx_note_topics_stream(topic, in_trash, created_at_ms DESC, note_id DESC, flags)` 覆盖索引上完成
    /// 分页 ID 定位、`COUNT(*)` 与 `EXISTS`，完全免去对 `notes_meta` 大行的扫描与回表排序！
    fn list_stream_topic_fast(&self, q: &StreamQuery, topic: &str, limit: usize) -> Result<StreamPage> {
        let now = Local::now();
        let mut required_mask: i64 = 0;
        let mut required_val: i64 = 0;
        if let Some(v) = q.has_image {
            required_mask |= NOTE_FLAG_IMAGE as i64;
            if v {
                required_val |= NOTE_FLAG_IMAGE as i64;
            }
        }
        if let Some(v) = q.has_code {
            required_mask |= NOTE_FLAG_CODE as i64;
            if v {
                required_val |= NOTE_FLAG_CODE as i64;
            }
        }
        if let Some(v) = q.has_todo {
            required_mask |= NOTE_FLAG_TODO as i64;
            if v {
                required_val |= NOTE_FLAG_TODO as i64;
            }
        }
        if let Some(v) = q.has_link {
            required_mask |= NOTE_FLAG_LINK as i64;
            if v {
                required_val |= NOTE_FLAG_LINK as i64;
            }
        }

        let flag_clause = if required_mask != 0 {
            " AND (nt.flags & ?) = ?"
        } else {
            ""
        };

        let build_base_params = || -> Vec<Value> {
            let mut p = Vec::with_capacity(6);
            p.push(Value::Text(topic.to_string()));
            p.push(Value::Integer(q.in_trash as i64));
            if required_mask != 0 {
                p.push(Value::Integer(required_mask));
                p.push(Value::Integer(required_val));
            }
            p
        };

        let fetch_cards_ordered = |ids: &[String]| -> Result<Vec<StreamCard>> {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let placeholders = vec!["?"; ids.len()].join(", ");
            let sql = format!(
                "
                SELECT id, title, title_source, summary, created_at, updated_at, deleted_at,
                       version, topics_json, topics_locked, tags_json,
                       has_image, has_code, has_todo, has_link, has_audio, recording_count,
                       body_raw, last_touched_at, touch_count
                FROM notes_meta
                WHERE id IN ({})
                ",
                placeholders
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let p: Vec<Value> = ids.iter().cloned().map(Value::Text).collect();
            let rows = stmt.query_map(params_from_iter(p.iter()), |row| {
                row_to_stream_card(row, now)
            })?;
            let mut map: HashMap<String, StreamCard> = HashMap::with_capacity(ids.len());
            for r in rows {
                let card = r?;
                map.insert(card.note.id.clone(), card);
            }
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(c) = map.remove(id) {
                    out.push(c);
                }
            }
            Ok(out)
        };

        let count_covering = || -> Result<usize> {
            let sql = format!(
                "SELECT COUNT(*) FROM note_topics nt WHERE nt.topic = ? AND nt.in_trash = ?{}",
                flag_clause
            );
            let p = build_base_params();
            let cnt: i64 = self
                .conn
                .prepare_cached(&sql)?
                .query_row(params_from_iter(p.iter()), |r| r.get(0))?;
            Ok(cnt.max(0) as usize)
        };

        let exists_newer_covering = |ts_ms: i64, id: Option<&str>| -> Result<bool> {
            let mut p = build_base_params();
            let extra = if let Some(cid) = id {
                p.push(Value::Integer(ts_ms));
                p.push(Value::Integer(ts_ms));
                p.push(Value::Text(cid.to_string()));
                " AND (nt.created_at_ms > ? OR (nt.created_at_ms = ? AND nt.note_id > ?))"
            } else {
                p.push(Value::Integer(ts_ms));
                " AND nt.created_at_ms >= ?"
            };
            let sql = format!(
                "SELECT 1 FROM note_topics nt WHERE nt.topic = ? AND nt.in_trash = ?{}{} LIMIT 1",
                flag_clause, extra
            );
            Ok(self
                .conn
                .prepare_cached(&sql)?
                .query_row(params_from_iter(p.iter()), |r| r.get::<_, i64>(0))
                .optional()?
                .is_some())
        };

        let exists_older_covering = |ts_ms: i64, id: &str| -> Result<bool> {
            let mut p = build_base_params();
            p.push(Value::Integer(ts_ms));
            p.push(Value::Integer(ts_ms));
            p.push(Value::Text(id.to_string()));
            let sql = format!(
                "SELECT 1 FROM note_topics nt
                 WHERE nt.topic = ? AND nt.in_trash = ?{}
                   AND (nt.created_at_ms < ? OR (nt.created_at_ms = ? AND nt.note_id < ?))
                 LIMIT 1",
                flag_clause
            );
            Ok(self
                .conn
                .prepare_cached(&sql)?
                .query_row(params_from_iter(p.iter()), |r| r.get::<_, i64>(0))
                .optional()?
                .is_some())
        };

        // 模式 1：anchor_month
        if let Some(ref anchor_month) = q.anchor_month {
            if let Some(next_month_start_ms) = parse_anchor_month_next_start_ms(anchor_month) {
                let mut p = build_base_params();
                p.push(Value::Integer(next_month_start_ms));
                p.push(Value::Integer((limit + 1) as i64));
                let sql = format!(
                    "SELECT nt.note_id FROM note_topics nt
                     WHERE nt.topic = ? AND nt.in_trash = ?{} AND nt.created_at_ms < ?
                     ORDER BY nt.created_at_ms DESC, nt.note_id DESC
                     LIMIT ?",
                    flag_clause
                );
                let mut stmt = self.conn.prepare_cached(&sql)?;
                let mut page_ids: Vec<String> = stmt
                    .query_map(params_from_iter(p.iter()), |r| r.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let has_more = page_ids.len() > limit;
                page_ids.truncate(limit);
                let items = fetch_cards_ordered(&page_ids)?;
                let (next_cursor_created_at, next_cursor_id) = if has_more {
                    items
                        .last()
                        .map(|last| (Some(last.note.created_at), Some(last.note.id.clone())))
                        .unwrap_or((None, None))
                } else {
                    (None, None)
                };
                let has_newer = if let Some(first) = items.first() {
                    exists_newer_covering(
                        first.note.created_at.timestamp_millis(),
                        Some(&first.note.id),
                    )?
                } else {
                    exists_newer_covering(next_month_start_ms, None)?
                };
                let (prev_cursor_created_at, prev_cursor_id) = if has_newer {
                    items
                        .first()
                        .map(|first| (Some(first.note.created_at), Some(first.note.id.clone())))
                        .unwrap_or((None, None))
                } else {
                    (None, None)
                };
                let total_matched = count_covering()?;
                return Ok(StreamPage {
                    items,
                    has_more,
                    next_cursor_created_at,
                    next_cursor_id,
                    has_newer,
                    prev_cursor_created_at,
                    prev_cursor_id,
                    total_matched,
                });
            }
        }

        // 模式 2：after_created_at 向上翻页
        if let Some(after_ts) = q.after_created_at {
            let after_ms = after_ts.timestamp_millis();
            let mut p = build_base_params();
            let cursor_clause = if let Some(ref aid) = q.after_id {
                p.push(Value::Integer(after_ms));
                p.push(Value::Integer(after_ms));
                p.push(Value::Text(aid.clone()));
                " AND (nt.created_at_ms > ? OR (nt.created_at_ms = ? AND nt.note_id > ?))"
            } else {
                p.push(Value::Integer(after_ms));
                " AND nt.created_at_ms > ?"
            };
            p.push(Value::Integer((limit + 1) as i64));
            let sql = format!(
                "SELECT nt.note_id FROM note_topics nt
                 WHERE nt.topic = ? AND nt.in_trash = ?{}{}
                 ORDER BY nt.created_at_ms ASC, nt.note_id ASC
                 LIMIT ?",
                flag_clause, cursor_clause
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut page_ids: Vec<String> = stmt
                .query_map(params_from_iter(p.iter()), |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let has_newer = page_ids.len() > limit;
            page_ids.truncate(limit);
            page_ids.reverse();
            let items = fetch_cards_ordered(&page_ids)?;
            let (prev_cursor_created_at, prev_cursor_id) = if has_newer {
                items
                    .first()
                    .map(|first| (Some(first.note.created_at), Some(first.note.id.clone())))
                    .unwrap_or((None, None))
            } else {
                (None, None)
            };
            let has_more = if let Some(last) = items.last() {
                exists_older_covering(last.note.created_at.timestamp_millis(), &last.note.id)?
            } else {
                false
            };
            let (next_cursor_created_at, next_cursor_id) = if has_more {
                items
                    .last()
                    .map(|last| (Some(last.note.created_at), Some(last.note.id.clone())))
                    .unwrap_or((None, None))
            } else {
                (None, None)
            };
            return Ok(StreamPage {
                items,
                has_more,
                next_cursor_created_at,
                next_cursor_id,
                has_newer,
                prev_cursor_created_at,
                prev_cursor_id,
                total_matched: 0,
            });
        }

        // 模式 3：默认首页或向下游标翻页
        let is_first_page = q.before_created_at.is_none();
        let mut p = build_base_params();
        let cursor_clause = if let Some(before_ts) = q.before_created_at {
            let before_ms = before_ts.timestamp_millis();
            if let Some(ref bid) = q.before_id {
                p.push(Value::Integer(before_ms));
                p.push(Value::Integer(before_ms));
                p.push(Value::Text(bid.clone()));
                " AND (nt.created_at_ms < ? OR (nt.created_at_ms = ? AND nt.note_id < ?))"
            } else {
                p.push(Value::Integer(before_ms));
                " AND nt.created_at_ms < ?"
            }
        } else {
            ""
        };
        p.push(Value::Integer((limit + 1) as i64));

        let sql = format!(
            "SELECT nt.note_id FROM note_topics nt
             WHERE nt.topic = ? AND nt.in_trash = ?{}{}
             ORDER BY nt.created_at_ms DESC, nt.note_id DESC
             LIMIT ?",
            flag_clause, cursor_clause
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut page_ids: Vec<String> = stmt
            .query_map(params_from_iter(p.iter()), |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let has_more = page_ids.len() > limit;
        page_ids.truncate(limit);
        let items = fetch_cards_ordered(&page_ids)?;

        let (next_cursor_created_at, next_cursor_id) = if has_more {
            items
                .last()
                .map(|last| (Some(last.note.created_at), Some(last.note.id.clone())))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        let has_newer = if is_first_page {
            false
        } else if let Some(first) = items.first() {
            exists_newer_covering(
                first.note.created_at.timestamp_millis(),
                Some(&first.note.id),
            )?
        } else if let Some(before_ts) = q.before_created_at {
            exists_newer_covering(before_ts.timestamp_millis(), None)?
        } else {
            false
        };
        let (prev_cursor_created_at, prev_cursor_id) = if has_newer {
            items
                .first()
                .map(|first| (Some(first.note.created_at), Some(first.note.id.clone())))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        let total_matched = if is_first_page {
            count_covering()?
        } else {
            0
        };

        Ok(StreamPage {
            items,
            has_more,
            next_cursor_created_at,
            next_cursor_id,
            has_newer,
            prev_cursor_created_at,
            prev_cursor_id,
            total_matched,
        })
    }

    /// 无限流真 SQL 游标分页与锚点窗口跳转：
    /// - 全部过滤条件与游标下推 SQLite（不查 `transcript_text`）
    /// - 支持向下翻页 (`before_*`)、向上补载 (`after_*`) 与月份锚点跳转 (`anchor_month`)
    /// - 仅在首页/锚点首跳统计 `COUNT(*)`
    pub fn list_stream(&self, q: &StreamQuery, embedder: &dyn Embedder) -> Result<StreamPage> {
        let limit = q.limit.unwrap_or(40).clamp(1, 200);

        // 单主题（可叠加特征位过滤、无 tag/query/uncategorized）直走 note_topics 覆盖索引零回表极速路径
        let has_query = q
            .query
            .as_deref()
            .map(str::trim)
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        if let Some(ref topic) = q.topic {
            if !has_query && q.tag.is_none() && !q.uncategorized_only {
                return self.list_stream_topic_fast(q, topic, limit);
            }
        }

        let Some((base_where, base_params)) = self.build_stream_base_where(q, embedder)? else {
            return Ok(StreamPage {
                items: Vec::new(),
                has_more: false,
                next_cursor_created_at: None,
                next_cursor_id: None,
                has_newer: false,
                prev_cursor_created_at: None,
                prev_cursor_id: None,
                total_matched: 0,
            });
        };

        let now = Local::now();

        // 模式 1：月份锚点跳转（如 "2024-03" -> 定位至该月月末向下取 limit 条）
        if let Some(ref anchor_month) = q.anchor_month {
            if let Some(next_month_start_ms) = parse_anchor_month_next_start_ms(anchor_month) {
                let mut params = base_params.clone();
                params.push(Value::Integer(next_month_start_ms));
                params.push(Value::Integer((limit + 1) as i64));

                let sql = format!(
                    "
                    SELECT m.id, m.title, m.title_source, m.summary, m.created_at, m.updated_at, m.deleted_at,
                           m.version, m.topics_json, m.topics_locked, m.tags_json,
                           m.has_image, m.has_code, m.has_todo, m.has_link, m.has_audio, m.recording_count,
                           m.body_raw, m.last_touched_at, m.touch_count
                    FROM notes_meta m
                    WHERE {} AND m.created_at_ms < ?
                    ORDER BY m.created_at_ms DESC, m.id DESC
                    LIMIT ?
                    ",
                    base_where
                );
                let mut stmt = self.conn.prepare_cached(&sql)?;
                let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
                    row_to_stream_card(row, now)
                })?;
                let mut items = Vec::with_capacity(limit + 1);
                for r in rows {
                    items.push(r?);
                }

                let has_more = items.len() > limit;
                items.truncate(limit);

                let (next_cursor_created_at, next_cursor_id) = if has_more {
                    items
                        .last()
                        .map(|last| (Some(last.note.created_at), Some(last.note.id.clone())))
                        .unwrap_or((None, None))
                } else {
                    (None, None)
                };

                let has_newer = if let Some(first) = items.first() {
                    self.exists_newer_than(
                        &base_where,
                        &base_params,
                        first.note.created_at.timestamp_millis(),
                        Some(&first.note.id),
                    )?
                } else {
                    self.exists_newer_than(&base_where, &base_params, next_month_start_ms, None)?
                };
                let (prev_cursor_created_at, prev_cursor_id) = if has_newer {
                    items
                        .first()
                        .map(|first| (Some(first.note.created_at), Some(first.note.id.clone())))
                        .unwrap_or((None, None))
                } else {
                    (None, None)
                };

                let total_matched = self.count_stream_matches(&base_where, &base_params)?;

                return Ok(StreamPage {
                    items,
                    has_more,
                    next_cursor_created_at,
                    next_cursor_id,
                    has_newer,
                    prev_cursor_created_at,
                    prev_cursor_id,
                    total_matched,
                });
            }
        }

        // 模式 2：向上加载更新的卡片（after_created_at / after_id）
        if let Some(after_ts) = q.after_created_at {
            let after_ms = after_ts.timestamp_millis();
            let mut params = base_params.clone();
            let cursor_clause = if let Some(ref aid) = q.after_id {
                params.push(Value::Integer(after_ms));
                params.push(Value::Integer(after_ms));
                params.push(Value::Text(aid.clone()));
                "(m.created_at_ms > ? OR (m.created_at_ms = ? AND m.id > ?))"
            } else {
                params.push(Value::Integer(after_ms));
                "m.created_at_ms > ?"
            };
            params.push(Value::Integer((limit + 1) as i64));

            let sql = format!(
                "
                SELECT m.id, m.title, m.title_source, m.summary, m.created_at, m.updated_at, m.deleted_at,
                       m.version, m.topics_json, m.topics_locked, m.tags_json,
                       m.has_image, m.has_code, m.has_todo, m.has_link, m.has_audio, m.recording_count,
                       m.body_raw, m.last_touched_at, m.touch_count
                FROM notes_meta m
                WHERE {} AND {}
                ORDER BY m.created_at_ms ASC, m.id ASC
                LIMIT ?
                ",
                base_where, cursor_clause
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
                row_to_stream_card(row, now)
            })?;
            let mut items = Vec::with_capacity(limit + 1);
            for r in rows {
                items.push(r?);
            }

            let has_newer = items.len() > limit;
            items.truncate(limit);
            // 恢复为最新的在前的倒序排列
            items.reverse();

            let (prev_cursor_created_at, prev_cursor_id) = if has_newer {
                items
                    .first()
                    .map(|first| (Some(first.note.created_at), Some(first.note.id.clone())))
                    .unwrap_or((None, None))
            } else {
                (None, None)
            };

            let has_more = if let Some(last) = items.last() {
                self.exists_older_than(
                    &base_where,
                    &base_params,
                    last.note.created_at.timestamp_millis(),
                    &last.note.id,
                )?
            } else {
                false
            };
            let (next_cursor_created_at, next_cursor_id) = if has_more {
                items
                    .last()
                    .map(|last| (Some(last.note.created_at), Some(last.note.id.clone())))
                    .unwrap_or((None, None))
            } else {
                (None, None)
            };

            return Ok(StreamPage {
                items,
                has_more,
                next_cursor_created_at,
                next_cursor_id,
                has_newer,
                prev_cursor_created_at,
                prev_cursor_id,
                total_matched: 0,
            });
        }

        // 模式 3：默认首页或向下游标翻页（before_created_at / before_id）
        let is_first_page = q.before_created_at.is_none();
        let mut params = base_params.clone();
        let cursor_sql = if let Some(before_ts) = q.before_created_at {
            let before_ms = before_ts.timestamp_millis();
            if let Some(ref bid) = q.before_id {
                params.push(Value::Integer(before_ms));
                params.push(Value::Integer(before_ms));
                params.push(Value::Text(bid.clone()));
                " AND (m.created_at_ms < ? OR (m.created_at_ms = ? AND m.id < ?))"
            } else {
                params.push(Value::Integer(before_ms));
                " AND m.created_at_ms < ?"
            }
        } else {
            ""
        };
        params.push(Value::Integer((limit + 1) as i64));

        let sql = format!(
            "
            SELECT m.id, m.title, m.title_source, m.summary, m.created_at, m.updated_at, m.deleted_at,
                   m.version, m.topics_json, m.topics_locked, m.tags_json,
                   m.has_image, m.has_code, m.has_todo, m.has_link, m.has_audio, m.recording_count,
                   m.body_raw, m.last_touched_at, m.touch_count
            FROM notes_meta m
            WHERE {}{}
            ORDER BY m.created_at_ms DESC, m.id DESC
            LIMIT ?
            ",
            base_where, cursor_sql
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
            row_to_stream_card(row, now)
        })?;
        let mut items = Vec::with_capacity(limit + 1);
        for r in rows {
            items.push(r?);
        }

        let has_more = items.len() > limit;
        items.truncate(limit);

        let (next_cursor_created_at, next_cursor_id) = if has_more {
            items
                .last()
                .map(|last| (Some(last.note.created_at), Some(last.note.id.clone())))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };

        let has_newer = if is_first_page {
            false
        } else if let Some(first) = items.first() {
            self.exists_newer_than(
                &base_where,
                &base_params,
                first.note.created_at.timestamp_millis(),
                Some(&first.note.id),
            )?
        } else if let Some(before_ts) = q.before_created_at {
            self.exists_newer_than(&base_where, &base_params, before_ts.timestamp_millis(), None)?
        } else {
            false
        };
        let (prev_cursor_created_at, prev_cursor_id) = if has_newer {
            items
                .first()
                .map(|first| (Some(first.note.created_at), Some(first.note.id.clone())))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };

        let total_matched = if is_first_page {
            self.count_stream_matches(&base_where, &base_params)?
        } else {
            0
        };

        Ok(StreamPage {
            items,
            has_more,
            next_cursor_created_at,
            next_cursor_id,
            has_newer,
            prev_cursor_created_at,
            prev_cursor_id,
            total_matched,
        })
    }

    /// 右侧时间刻度条统计：直接 SQL 按 `YYYY-MM` 聚合，无 `query` 时完全不碰 `body_raw` 和 `transcript_text`
    pub fn list_timeline_months(
        &self,
        q: &StreamQuery,
        embedder: &dyn Embedder,
    ) -> Result<Vec<TimelineMonth>> {
        let Some((base_where, base_params)) = self.build_stream_base_where(q, embedder)? else {
            return Ok(Vec::new());
        };

        let sql = format!(
            "
            SELECT m.created_ym AS ym, COUNT(*) AS cnt, MAX(m.created_at_ms) AS max_ms
            FROM notes_meta m
            WHERE {}
            GROUP BY m.created_ym
            ORDER BY m.created_ym DESC
            ",
            base_where
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(base_params.iter()), |row| {
            let month: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            let max_ms: i64 = row.get(2)?;
            Ok((month, count.max(0) as usize, max_ms))
        })?;

        let mut months = Vec::new();
        for r in rows {
            let (month, count, max_ms) = r?;
            let latest_created_at = DateTime::from_timestamp_millis(max_ms)
                .map(|dt| dt.with_timezone(&Local))
                .unwrap_or_else(Local::now);
            months.push(TimelineMonth {
                month,
                count,
                latest_created_at,
            });
        }
        Ok(months)
    }
}

/// 将 `"YYYY-MM"` 解析为下个月 1 日 `00:00:00.000`（本地时区）对应的毫秒时间戳
fn parse_anchor_month_next_start_ms(month: &str) -> Option<i64> {
    let trimmed = month.trim();
    let (y_str, m_str) = trimmed.split_once('-')?;
    let year: i32 = y_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    if !(1..=12).contains(&m) {
        return None;
    }
    let (next_year, next_month) = if m == 12 { (year + 1, 1) } else { (year, m + 1) };
    let naive = NaiveDate::from_ymd_opt(next_year, next_month, 1)?.and_hms_opt(0, 0, 0)?;
    let local_dt = Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .or_else(|| {
            let offset = *Local::now().offset();
            offset
                .from_local_datetime(&naive)
                .earliest()
                .map(|dt| dt.with_timezone(&Local))
        })?;
    Some(local_dt.timestamp_millis())
}

/// 根据最近活跃时间计算纸张氧化阶梯（0=鲜活，1=微温，2=沉淀，3=氧化）
pub fn compute_patina_level(last_touched_at: DateTime<Local>, now: DateTime<Local>) -> u8 {
    let days = (now - last_touched_at).num_days();
    if days < 3 {
        0
    } else if days < 14 {
        1
    } else if days < 60 {
        2
    } else {
        3
    }
}

fn row_to_stream_card(
    row: &rusqlite::Row<'_>,
    now: DateTime<Local>,
) -> rusqlite::Result<StreamCard> {
    let note = row_to_summary(row)?;
    let body: String = row.get(17)?;
    let last_touched_str: Option<String> = row.get(18)?;
    let touch_count: i64 = row.get::<_, Option<i64>>(19)?.unwrap_or(0);
    let last_touched_at = last_touched_str
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Local))
        .unwrap_or(note.updated_at);
    let patina_level = compute_patina_level(last_touched_at, now);
    Ok(StreamCard {
        note,
        body,
        last_touched_at,
        touch_count: touch_count.max(0) as u64,
        patina_level,
    })
}

fn row_to_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<NoteSummary> {
    let id: String = row.get(0)?;
    let title: String = row.get(1)?;
    let title_source_str: String = row.get(2)?;
    let summary: String = row.get(3)?;
    let created_str: String = row.get(4)?;
    let updated_str: String = row.get(5)?;
    let deleted_str: Option<String> = row.get(6)?;
    let version: i64 = row.get(7)?;
    let topics_json: String = row.get(8)?;
    let topics_locked: i64 = row.get(9)?;
    let tags_json: String = row.get(10)?;
    let has_image: i64 = row.get(11)?;
    let has_code: i64 = row.get(12)?;
    let has_todo: i64 = row.get(13)?;
    let has_link: i64 = row.get(14)?;
    let has_audio: i64 = row.get::<_, Option<i64>>(15)?.unwrap_or(0);
    let recording_count: i64 = row.get::<_, Option<i64>>(16)?.unwrap_or(0);

    let created_at = DateTime::parse_from_rfc3339(&created_str)
        .map(|d| d.with_timezone(&Local))
        .unwrap_or_else(|_| Local::now());
    let updated_at = DateTime::parse_from_rfc3339(&updated_str)
        .map(|d| d.with_timezone(&Local))
        .unwrap_or(created_at);
    let deleted_at = deleted_str.and_then(|s| {
        DateTime::parse_from_rfc3339(&s)
            .map(|d| d.with_timezone(&Local))
            .ok()
    });

    Ok(NoteSummary {
        id,
        title,
        title_source: if title_source_str == "user" {
            TitleSource::User
        } else {
            TitleSource::Auto
        },
        summary,
        created_at,
        updated_at,
        deleted_at,
        version: version.max(1) as u64,
        topics: serde_json::from_str(&topics_json).unwrap_or_default(),
        topics_locked: topics_locked != 0,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        has_image: has_image != 0,
        has_code: has_code != 0,
        has_todo: has_todo != 0,
        has_link: has_link != 0,
        has_audio: has_audio != 0,
        recording_count: recording_count.max(0) as usize,
    })
}

/// 定位真实正文中的首个命中行号（1-based），并生成带 `**关键词**` 高亮的上下文片段
fn build_highlighted_snippet(
    title: &str,
    body: &str,
    tokens: &[String],
    raw_query: &str,
) -> (String, Option<usize>) {
    let raw_l = raw_query.to_lowercase();
    let lines: Vec<&str> = body.lines().collect();

    let mut matched_idx: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_lowercase();
        if (!raw_l.is_empty() && lower.contains(&raw_l))
            || tokens.iter().any(|t| !t.is_empty() && lower.contains(t))
        {
            matched_idx = Some(idx);
            break;
        }
    }

    let raw_snippet = if let Some(idx) = matched_idx {
        let start = idx.saturating_sub(1);
        let end = (idx + 2).min(lines.len());
        lines[start..end]
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" / ")
    } else {
        let fallback = lines
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        if fallback.is_empty() {
            title.to_string()
        } else {
            fallback
        }
    };

    let mut snippet = truncate_chars(&raw_snippet, 160);
    let mut highlight_terms: Vec<String> = Vec::new();
    if !raw_query.trim().is_empty() {
        highlight_terms.push(raw_query.trim().to_string());
    }
    for t in tokens {
        if !highlight_terms.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            highlight_terms.push(t.clone());
        }
    }
    highlight_terms.sort_by(|a, b| b.len().cmp(&a.len()));

    for term in highlight_terms {
        if term.is_empty() {
            continue;
        }
        snippet = highlight_case_insensitive(&snippet, &term);
    }

    (snippet, matched_idx.map(|i| i + 1))
}

fn highlight_case_insensitive(text: &str, term: &str) -> String {
    let term_lower: Vec<char> = term.chars().flat_map(|c| c.to_lowercase()).collect();
    if term_lower.is_empty() {
        return text.to_string();
    }

    // 构建「展开后的小写字符流 -> 原字符串字节起止范围」映射，彻底避免 Unicode 大小写字节长度变化导致的切片错位
    let mut lowered_chars: Vec<char> = Vec::with_capacity(text.len());
    let mut orig_byte_spans: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    for (byte_pos, ch) in text.char_indices() {
        let next_pos = byte_pos + ch.len_utf8();
        for lc in ch.to_lowercase() {
            lowered_chars.push(lc);
            orig_byte_spans.push((byte_pos, next_pos));
        }
    }

    let tlen = term_lower.len();
    if lowered_chars.len() < tlen {
        return text.to_string();
    }

    let mut i = 0usize;
    while i + tlen <= lowered_chars.len() {
        if lowered_chars[i..i + tlen] == term_lower[..] {
            let start_byte = orig_byte_spans[i].0;
            let end_byte = orig_byte_spans[i + tlen - 1].1;
            if text.is_char_boundary(start_byte) && text.is_char_boundary(end_byte) {
                let before = &text[..start_byte];
                let matched = &text[start_byte..end_byte];
                let after = &text[end_byte..];
                let inside_bold = before.matches("**").count() % 2 == 1;
                if !inside_bold && !matched.contains("**") {
                    return format!("{}**{}**{}", before, matched, after);
                }
            }
            i += tlen;
        } else {
            i += 1;
        }
    }

    text.to_string()
}
