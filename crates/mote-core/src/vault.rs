use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::SystemTime;

use base64::Engine as _;
use chrono::{DateTime, Duration, Local};
use rand::Rng;
use walkdir::WalkDir;

use crate::config::GlobalConfig;
use crate::embedder::{Embedder, LocalLexicalEmbedder};
use crate::error::{MoteError, Result};
use crate::frontmatter::{
    fallback_meta_from_raw, generate_note_id, parse_note_file, serialize_note_file,
    try_rewrite_topics_and_version_fast, validate_note_id,
};
use crate::index::{
    build_embed_text, new_shared_vector_cache, IndexDb, PreTokenizedBatchItem, SharedVectorCache,
};
use crate::llm::LlmClient;
use crate::local_asr::{format_transcript_markdown, parse_transcript_markdown};
use crate::local_embed::LocalModelManager;
use crate::model::{
    AskCitation, AskNotesResponse, CreateNoteInput, GcReport, ImportReport, ListNotesFilter, Note,
    NoteMeta, NoteSummary, OrganizeNoteInput, ReclusterMapping, ReclusterProgress, ReclusterReport,
    RecordingMeta, RelatedNote, RelatedNotesResult, SavedAttachment, SearchHit, SearchMode,
    SearchQuery, StreamCard, StreamPage, StreamQuery, TaxonomyOverview, TaxonomyStore,
    TimelineMonth, TitleSource, TranscriptSegment,
};
use crate::organize::{
    analyze_body, auto_cluster_vectors, infer_topics_with_cached_vectors,
    is_meaningful_topic_token, is_placeholder_topic, load_taxonomy_store,
    name_cluster_from_samples, normalize_topics, record_user_correction, save_taxonomy_store,
    strip_non_semantic_markup, truncate_chars, BodyAnalysis,
};
use crate::storage::{
    extract_referenced_assets, save_conflict_copy, sha256_hex, sync_dir, write_atomic,
    write_atomic_fast, write_atomic_fast_in_existing_dir,
};
use crate::tokenizer::{tokenize_for_index, tokenize_vec};
use crate::watcher::SUPPRESSED_DELETED_SENTINEL;

/// 进程级 64 桶分段笔记写锁：
/// - 保护同一进程内不同线程/多个 Vault 实例对同一篇笔记的读-改-写闭环，杜绝乐观锁 TOCTOU 失效与重洗覆盖用户编辑；
/// - 固定 64 桶零内存泄漏，双笔记操作按桶序加锁彻底避免死锁。
const NOTE_LOCK_STRIPES: usize = 64;
static NOTE_WRITE_LOCKS: OnceLock<Vec<Mutex<()>>> = OnceLock::new();

fn note_write_locks() -> &'static [Mutex<()>] {
    NOTE_WRITE_LOCKS.get_or_init(|| (0..NOTE_LOCK_STRIPES).map(|_| Mutex::new(())).collect())
}

fn note_lock_bucket(canon_root: &Path, note_id: &str) -> usize {
    let mut h = DefaultHasher::new();
    canon_root.hash(&mut h);
    note_id.hash(&mut h);
    (h.finish() as usize) % NOTE_LOCK_STRIPES
}

struct TaxonomyCacheEntry {
    mtime: Option<SystemTime>,
    len: u64,
    gen: u64,
    store: TaxonomyStore,
}

struct CorrVecsCacheEntry {
    model_id: String,
    taxonomy_gen: u64,
    vecs: Arc<Vec<(Vec<String>, Vec<f32>)>>,
}

struct StreamVecsCacheEntry {
    model_id: String,
    keys: Vec<String>,
    vecs: Arc<Vec<(String, Vec<f32>)>>,
}

pub struct Vault {
    root: PathBuf,
    canon_root: PathBuf,
    notes_dir_canon: PathBuf,
    trash_dir_canon: PathBuf,
    index: IndexDb,
    embedder: Arc<dyn Embedder>,
    vector_cache: SharedVectorCache,
    active_topic_days: u32,
    pinned_streams: Vec<String>,
    suppressed_watcher_hashes: Option<Arc<Mutex<HashMap<PathBuf, String>>>>,
    taxonomy_cache: Mutex<Option<TaxonomyCacheEntry>>,
    corr_vecs_cache: Mutex<Option<CorrVecsCacheEntry>>,
    stream_vecs_cache: Mutex<Option<StreamVecsCacheEntry>>,
}

impl Vault {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_shared_embedder(
            root,
            Arc::new(LocalLexicalEmbedder::default()),
            30,
            Vec::new(),
        )
    }

    pub fn open_with_embedder(
        root: impl AsRef<Path>,
        embedder: Box<dyn Embedder>,
    ) -> Result<Self> {
        Self::open_with_shared_embedder(root, Arc::from(embedder), 30, Vec::new())
    }

    pub fn open_with_shared_embedder(
        root: impl AsRef<Path>,
        embedder: Arc<dyn Embedder>,
        active_topic_days: u32,
        pinned_streams: Vec<String>,
    ) -> Result<Self> {
        Self::open_with_shared_state(
            root,
            embedder,
            new_shared_vector_cache(),
            active_topic_days,
            pinned_streams,
        )
    }

    pub fn open_with_shared_state(
        root: impl AsRef<Path>,
        embedder: Arc<dyn Embedder>,
        vector_cache: SharedVectorCache,
        active_topic_days: u32,
        pinned_streams: Vec<String>,
    ) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        Self::ensure_layout(&root)?;
        let canon_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        let notes_dir = root.join("notes");
        let trash_dir = root.join(".trash");
        let notes_dir_canon = fs::canonicalize(&notes_dir).unwrap_or(notes_dir);
        let trash_dir_canon = fs::canonicalize(&trash_dir).unwrap_or(trash_dir);
        let index = IndexDb::open_with_cache(
            &root.join(".mote").join("index.db"),
            Arc::clone(&vector_cache),
        )?;
        Ok(Self {
            root,
            canon_root,
            notes_dir_canon,
            trash_dir_canon,
            index,
            embedder,
            vector_cache,
            active_topic_days: active_topic_days.max(1),
            pinned_streams,
            suppressed_watcher_hashes: None,
            taxonomy_cache: Mutex::new(None),
            corr_vecs_cache: Mutex::new(None),
            stream_vecs_cache: Mutex::new(None),
        })
    }

    pub fn open_with_config(cfg: &GlobalConfig) -> Result<Self> {
        let manager = LocalModelManager::from_config(cfg);
        let embedder = manager.build_shared_embedder(cfg);
        Self::open_with_shared_embedder(
            &cfg.vault_path,
            embedder,
            cfg.active_topic_days.max(1),
            cfg.pinned_streams.clone(),
        )
    }

    fn lock_note(&self, note_id: &str) -> MutexGuard<'static, ()> {
        let idx = note_lock_bucket(&self.canon_root, note_id);
        note_write_locks()[idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn lock_note_pair(
        &self,
        id_a: &str,
        id_b: &str,
    ) -> (MutexGuard<'static, ()>, Option<MutexGuard<'static, ()>>) {
        let a = note_lock_bucket(&self.canon_root, id_a);
        let b = note_lock_bucket(&self.canon_root, id_b);
        if a == b {
            let g = note_write_locks()[a]
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (g, None)
        } else {
            let (first, second) = if a < b { (a, b) } else { (b, a) };
            let g1 = note_write_locks()[first]
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let g2 = note_write_locks()[second]
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (g1, Some(g2))
        }
    }

    /// 带 mtime + len 校验的 `taxonomy.json` 内存缓存读取，避免每次新建/编辑重复读盘解析
    fn load_taxonomy_cached_with_gen(&self) -> Result<(TaxonomyStore, u64)> {
        let path = self.taxonomy_path();
        let meta_info = fs::metadata(&path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));

        if let Some((mtime, len)) = meta_info {
            let guard = self.taxonomy_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref entry) = *guard {
                if entry.mtime == mtime && entry.len == len {
                    return Ok((entry.store.clone(), entry.gen));
                }
            }
        } else {
            let guard = self.taxonomy_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref entry) = *guard {
                if entry.mtime.is_none() && entry.len == 0 {
                    return Ok((entry.store.clone(), entry.gen));
                }
            }
        }

        let store = load_taxonomy_store(&path)?;
        let fresh_meta = fs::metadata(&path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        let (mtime, len) = fresh_meta.unwrap_or((None, 0));
        let mut guard = self.taxonomy_cache.lock().unwrap_or_else(|e| e.into_inner());
        let next_gen = guard.as_ref().map(|e| e.gen + 1).unwrap_or(1);
        *guard = Some(TaxonomyCacheEntry {
            mtime,
            len,
            gen: next_gen,
            store: store.clone(),
        });
        Ok((store, next_gen))
    }

    fn load_taxonomy_cached(&self) -> Result<TaxonomyStore> {
        Ok(self.load_taxonomy_cached_with_gen()?.0)
    }

    fn save_taxonomy_cached(&self, store: &TaxonomyStore) -> Result<()> {
        let path = self.taxonomy_path();
        save_taxonomy_store(&path, store)?;
        let fresh_meta = fs::metadata(&path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        let (mtime, len) = fresh_meta.unwrap_or((None, 0));
        let mut guard = self.taxonomy_cache.lock().unwrap_or_else(|e| e.into_inner());
        let next_gen = guard.as_ref().map(|e| e.gen + 1).unwrap_or(1);
        *guard = Some(TaxonomyCacheEntry {
            mtime,
            len,
            gen: next_gen,
            store: store.clone(),
        });
        Ok(())
    }

    pub fn embedder(&self) -> Arc<dyn Embedder> {
        Arc::clone(&self.embedder)
    }

    pub fn vector_cache(&self) -> SharedVectorCache {
        Arc::clone(&self.vector_cache)
    }

    pub fn set_active_topic_days(&mut self, days: u32) {
        self.active_topic_days = days.max(1);
    }

    pub fn index_db_path(&self) -> PathBuf {
        self.root.join(".mote").join("index.db")
    }

    pub fn set_suppressed_watcher_hashes(&mut self, map: Arc<Mutex<HashMap<PathBuf, String>>>) {
        self.suppressed_watcher_hashes = Some(map);
    }

    fn canonical_path_fast(&self, path: &Path) -> Option<PathBuf> {
        let file_name = path.file_name()?;
        if path.starts_with(self.notes_dir()) {
            Some(self.notes_dir_canon.join(file_name))
        } else if path.starts_with(self.trash_dir()) {
            Some(self.trash_dir_canon.join(file_name))
        } else {
            fs::canonicalize(path).ok()
        }
    }

    fn register_suppressed_hash(&self, path: &Path, hash: &str) {
        if let Some(ref map) = self.suppressed_watcher_hashes {
            if let Ok(mut guard) = map.lock() {
                // 防止无 watcher 运行时抑制表无限增长
                if guard.len() > 16_384 {
                    guard.clear();
                }
                guard.insert(path.to_path_buf(), hash.to_string());
                if let Some(canon) = self.canonical_path_fast(path) {
                    if canon != path {
                        guard.insert(canon, hash.to_string());
                    }
                }
            }
        }
    }

    fn register_suppressed_delete(&self, path: &Path) {
        self.register_suppressed_hash(path, SUPPRESSED_DELETED_SENTINEL);
    }

    pub fn set_pinned_streams(&mut self, streams: Vec<String>) {
        self.pinned_streams = streams;
    }

    /// 基于缓存向量（纠偏样本 + 候选流名 + 零拷贝增量主题质心）执行零重复推理的纯本地语义归类
    fn infer_topics_fast(
        &self,
        title: &str,
        body: &str,
        analysis: &BodyAnalysis,
        taxonomy: &crate::model::TaxonomyStore,
        extra_streams: &[String],
        note_vec: Option<&[f32]>,
    ) -> Vec<String> {
        let candidates = self.collect_candidate_streams(extra_streams);

        if note_vec.is_none() {
            let stream_vecs: Vec<(String, Vec<f32>)> = candidates
                .into_iter()
                .map(|s| (s, Vec::new()))
                .collect();
            let empty_centroids = HashMap::new();
            return infer_topics_with_cached_vectors(
                title,
                body,
                analysis,
                taxonomy,
                self.embedder.is_dense_semantic(),
                self.embedder.topic_infer_threshold(),
                None,
                &[],
                &stream_vecs,
                &empty_centroids,
            );
        }

        let centroids_arc = self
            .index
            .load_topic_centroids_arc(self.embedder.as_ref())
            .unwrap_or_else(|_| Arc::new(HashMap::new()));

        let taxonomy_gen = self
            .taxonomy_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|e| e.gen)
            .unwrap_or(0);
        let model_id = self.embedder.model_id();

        // 零重复 SHA-256 与向量深拷贝：当 taxonomy.json 代次与 model_id 未变时直接复用 Arc 纠偏向量缓存
        let correction_vecs_arc: Arc<Vec<(Vec<String>, Vec<f32>)>> = {
            let cached = {
                let guard = self.corr_vecs_cache.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .as_ref()
                    .filter(|c| {
                        taxonomy_gen > 0
                            && c.taxonomy_gen == taxonomy_gen
                            && c.model_id == model_id
                            && c.vecs.len() == taxonomy.corrections.len()
                    })
                    .map(|c| Arc::clone(&c.vecs))
            };
            if let Some(hit) = cached {
                hit
            } else {
                let corr_items: Vec<(String, String)> = taxonomy
                    .corrections
                    .iter()
                    .map(|c| (format!("corr:{}", c.note_id), c.sample_text.clone()))
                    .collect();
                let corr_map = self
                    .index
                    .load_or_compute_auxiliary_vectors(&corr_items, self.embedder.as_ref(), false)
                    .unwrap_or_default();
                let vecs = Arc::new(
                    taxonomy
                        .corrections
                        .iter()
                        .filter_map(|c| {
                            let key = format!("corr:{}", c.note_id);
                            corr_map.get(&key).map(|v| (c.topics.clone(), v.clone()))
                        })
                        .collect::<Vec<_>>(),
                );
                if taxonomy_gen > 0 {
                    let mut guard = self.corr_vecs_cache.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = Some(CorrVecsCacheEntry {
                        model_id: model_id.to_string(),
                        taxonomy_gen,
                        vecs: Arc::clone(&vecs),
                    });
                }
                vecs
            }
        };

        // 候选流向量复用 Arc 缓存：候选流列表与 model_id 未变时零 SHA-256、零向量拷贝
        let stream_vecs_arc: Arc<Vec<(String, Vec<f32>)>> = {
            let cached = {
                let guard = self
                    .stream_vecs_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard
                    .as_ref()
                    .filter(|c| c.model_id == model_id && c.keys == candidates)
                    .map(|c| Arc::clone(&c.vecs))
            };
            if let Some(hit) = cached {
                hit
            } else {
                let stream_items: Vec<(String, String)> = candidates
                    .iter()
                    .map(|s| (format!("stream:{}", s), s.clone()))
                    .collect();
                let stream_map = self
                    .index
                    .load_or_compute_auxiliary_vectors(&stream_items, self.embedder.as_ref(), true)
                    .unwrap_or_default();
                let vecs = Arc::new(
                    candidates
                        .iter()
                        .map(|s| {
                            let key = format!("stream:{}", s);
                            let vec = stream_map.get(&key).cloned().unwrap_or_default();
                            (s.clone(), vec)
                        })
                        .collect::<Vec<_>>(),
                );
                let mut guard = self
                    .stream_vecs_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *guard = Some(StreamVecsCacheEntry {
                    model_id: model_id.to_string(),
                    keys: candidates,
                    vecs: Arc::clone(&vecs),
                });
                vecs
            }
        };

        infer_topics_with_cached_vectors(
            title,
            body,
            analysis,
            taxonomy,
            self.embedder.is_dense_semantic(),
            self.embedder.topic_infer_threshold(),
            note_vec,
            correction_vecs_arc.as_slice(),
            stream_vecs_arc.as_slice(),
            centroids_arc.as_ref(),
        )
    }

    fn collect_candidate_streams(&self, extra_streams: &[String]) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for s in self.pinned_streams.iter().chain(extra_streams.iter()) {
            let trimmed = s.trim();
            if !trimmed.is_empty()
                && !is_placeholder_topic(trimmed)
                && seen.insert(trimmed.to_string())
            {
                out.push(trimmed.to_string());
            }
        }
        // 使用极轻量的 DISTINCT topic 查询替代完整 `list_taxonomy()`（省去重复读盘 + 4 条聚合 SQL）
        if let Ok(topics) = self.index.list_distinct_topics() {
            for name in topics {
                if !is_placeholder_topic(&name) && seen.insert(name.clone()) {
                    out.push(name);
                }
            }
        }
        out
    }

    pub fn init(root: impl AsRef<Path>) -> Result<Self> {
        let vault = Self::open(root)?;
        vault.reindex()?;
        Ok(vault)
    }

    fn ensure_layout(root: &Path) -> Result<()> {
        fs::create_dir_all(root.join("notes"))?;
        fs::create_dir_all(root.join("assets"))?;
        fs::create_dir_all(root.join(".trash"))?;
        fs::create_dir_all(root.join(".mote").join("conflicts"))?;
        fs::create_dir_all(root.join(".mote").join("recordings"))?;
        fs::create_dir_all(root.join(".mote").join("templates"))?;
        crate::templates::ensure_builtin_templates(root)?;

        let gitignore = root.join(".gitignore");
        if !gitignore.exists() {
            write_atomic(&gitignore, b".mote/index.db\n.mote/index.db-wal\n.mote/index.db-shm\n.DS_Store\n")?;
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn notes_dir(&self) -> PathBuf {
        self.root.join("notes")
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.root.join("assets")
    }

    pub fn trash_dir(&self) -> PathBuf {
        self.root.join(".trash")
    }

    pub fn meta_dir(&self) -> PathBuf {
        self.root.join(".mote")
    }

    pub fn taxonomy_path(&self) -> PathBuf {
        self.meta_dir().join("taxonomy.json")
    }

    pub fn conflicts_dir(&self) -> PathBuf {
        self.meta_dir().join("conflicts")
    }

    pub fn note_path(&self, id: &str) -> PathBuf {
        self.notes_dir().join(format!("{}.md", id))
    }

    pub fn trash_path(&self, id: &str) -> PathBuf {
        self.trash_dir().join(format!("{}.md", id))
    }

    pub fn note_assets_dir(&self, id: &str) -> PathBuf {
        self.assets_dir().join(id)
    }

    pub fn recordings_dir(&self) -> PathBuf {
        self.meta_dir().join("recordings")
    }

    pub fn note_recordings_dir(&self, id: &str) -> PathBuf {
        self.recordings_dir().join(id)
    }

    pub fn templates_dir(&self) -> PathBuf {
        self.meta_dir().join("templates")
    }

    /// 零摩擦新建笔记：无需命名、无需选目录，自动执行缓存向量语义归类并一算两用写入索引
    pub fn create_note(&self, input: CreateNoteInput) -> Result<Note> {
        let (note, _) = self.create_note_inner(input, false)?;
        Ok(note)
    }

    /// 零阻塞快速新建（供桌面端调用）：
    /// - 当 `embedder.is_remote()` 为真时，跳过同步远端 HTTP Embedding，先落盘 Markdown + FTS5 并返回 `(note, true)` 指示后台异步补算；
    /// - 本地模型直接同步完成一算两用并返回 `(note, false)`。
    pub fn create_note_fast(&self, input: CreateNoteInput) -> Result<(Note, bool)> {
        self.create_note_inner(input, true)
    }

    fn create_note_inner(&self, input: CreateNoteInput, allow_async_remote: bool) -> Result<(Note, bool)> {
        let now = Local::now();
        let mut id = generate_note_id(now);
        while self.note_path(&id).exists() || self.trash_path(&id).exists() {
            id = generate_note_id(now);
        }

        let analysis = analyze_body(&input.body);
        let mut taxonomy = self.load_taxonomy_cached()?;

        let (title, title_source) = match input.title.as_deref().map(str::trim) {
            Some(t) if !t.is_empty() => (t.to_string(), TitleSource::User),
            _ => (analysis.auto_title.clone(), TitleSource::Auto),
        };

        let mut tag_set: BTreeSet<String> = analysis.inline_tags.iter().cloned().collect();
        if let Some(extra_tags) = input.tags {
            for t in extra_tags {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    tag_set.insert(trimmed.to_string());
                }
            }
        }
        let tags: Vec<String> = tag_set.into_iter().collect();

        let skip_embedding = allow_async_remote && self.embedder.is_remote();

        // 一算两用：先按与 build_embed_text 一致的文本（不含 topics、不含占位自动标题）最多计算 1 次向量
        let note_vec: Option<Vec<f32>> = if skip_embedding {
            None
        } else {
            let title_part = if !title.is_empty()
                && !(title_source == TitleSource::Auto && is_placeholder_topic(&title))
                && !input.body.contains(&title)
            {
                title.as_str()
            } else {
                ""
            };
            let embed_text = format!("{}\n{}\n{}\n", title_part, tags.join(" "), input.body);
            if embed_text.trim().is_empty() {
                None
            } else {
                self.embedder.try_embed_document(&embed_text)
            }
        };

        let (topics, topics_locked) = match input.topics {
            Some(ts) if !ts.is_empty() => {
                let normalized = normalize_topics(&ts, &taxonomy);
                let locked = input.lock_topics && !normalized.is_empty();
                if locked {
                    record_user_correction(&mut taxonomy, &id, &title, &input.body, &normalized);
                    self.save_taxonomy_cached(&taxonomy)?;
                }
                (normalized, locked)
            }
            _ => (
                self.infer_topics_fast(
                    &title,
                    &input.body,
                    &analysis,
                    &taxonomy,
                    &[],
                    note_vec.as_deref(),
                ),
                false,
            ),
        };

        let summary = match input.summary.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => analysis.auto_summary,
        };

        let meta = NoteMeta {
            id: id.clone(),
            title,
            title_source,
            created_at: now,
            updated_at: now,
            deleted_at: None,
            version: 1,
            topics,
            topics_locked,
            tags,
            summary,
            has_image: analysis.has_image,
            has_code: analysis.has_code,
            has_todo: analysis.has_todo,
            has_link: analysis.has_link,
            has_audio: false,
            recordings: Vec::new(),
        };

        let path = self.note_path(&id);
        let serialized = serialize_note_file(&meta, &input.body)?;
        let hash = sha256_hex(&serialized);
        write_atomic(&path, serialized.as_bytes())?;
        self.register_suppressed_hash(&path, &hash);
        self.index.upsert_note_with_precomputed_vector(
            &meta,
            &input.body,
            "",
            &hash,
            false,
            self.embedder.as_ref(),
            note_vec,
            skip_embedding,
        )?;

        Ok((
            Note {
                meta,
                body: input.body,
                path,
            },
            skip_embedding,
        ))
    }

    /// 后台异步补算单篇笔记向量（供远端 HTTP Embedding 延迟补算调用）：
    /// 计算向量并写入 `note_embeddings` + `VectorMatrixCache`；若笔记未锁且尚无主题，再用新向量尝试本地语义归类。
    pub fn backfill_note_embedding(&self, note_id: &str) -> Result<bool> {
        let note = self.get_note(note_id)?;
        let transcript_text = self.collect_note_transcript_text(&note.meta);
        let embed_text = build_embed_text(&note.meta, &note.body, &transcript_text);
        if embed_text.trim().is_empty() {
            return Ok(false);
        }
        let Some(vec) = self.embedder.try_embed_document(&embed_text) else {
            return Ok(false);
        };

        self.index.update_note_embedding_only(
            &note.meta.id,
            self.embedder.model_id(),
            &vec,
            Local::now(),
        )?;

        if !note.meta.topics_locked && note.meta.topics.is_empty() {
            let taxonomy = self.load_taxonomy_cached()?;
            let analysis = analyze_body(&note.body);
            let inferred = self.infer_topics_fast(
                &note.meta.title,
                &note.body,
                &analysis,
                &taxonomy,
                &[],
                Some(&vec),
            );
            if !inferred.is_empty() {
                // 持单篇写锁重读最新文件，确保绝不覆盖用户并发编辑的正文
                let _lock = self.lock_note(note_id);
                let mut latest = self.get_note(note_id)?;
                if !latest.meta.topics_locked && latest.meta.topics.is_empty() {
                    latest.meta.topics = inferred;
                    latest.meta.version += 1;
                    let serialized = serialize_note_file(&latest.meta, &latest.body)?;
                    let hash = sha256_hex(&serialized);
                    write_atomic(&latest.path, serialized.as_bytes())?;
                    self.register_suppressed_hash(&latest.path, &hash);
                    self.index.update_notes_topics_batch(&[(
                        latest.meta.id.clone(),
                        latest.meta.topics.clone(),
                        latest.meta.topics_locked,
                        latest.meta.version,
                        hash,
                    )])?;
                }
            }
        }

        Ok(true)
    }

    pub fn get_note(&self, id: &str) -> Result<Note> {
        validate_note_id(id)?;
        let path = self.note_path(id);
        if !path.exists() {
            return Err(MoteError::NoteNotFound(id.to_string()));
        }
        self.read_note_at(&path, id)
    }

    pub fn get_trashed_note(&self, id: &str) -> Result<Note> {
        validate_note_id(id)?;
        let path = self.trash_path(id);
        if !path.exists() {
            return Err(MoteError::TrashNotFound(id.to_string()));
        }
        self.read_note_at(&path, id)
    }

    fn read_note_at(&self, path: &Path, fallback_id: &str) -> Result<Note> {
        let raw = fs::read_to_string(path)?;
        Self::parse_note_from_raw(path, fallback_id, &raw)
    }

    fn parse_note_from_raw(path: &Path, fallback_id: &str, raw: &str) -> Result<Note> {
        let (parsed_meta, body) = parse_note_file(raw)?;
        let meta = match parsed_meta {
            Some(m) => m,
            None => {
                let analysis = analyze_body(&body);
                let mut m = fallback_meta_from_raw(fallback_id.to_string(), &body, Local::now());
                m.title = analysis.auto_title;
                m.summary = analysis.auto_summary;
                m.tags = analysis.inline_tags;
                m.has_image = analysis.has_image;
                m.has_code = analysis.has_code;
                m.has_todo = analysis.has_todo;
                m.has_link = analysis.has_link;
                m
            }
        };
        Ok(Note {
            meta,
            body,
            path: path.to_path_buf(),
        })
    }

    /// 修改正文（持 per-note 写锁保护乐观锁 `expected_version` 闭环防并发覆盖；冲突时落盘冲突副本而不覆盖原文件）
    pub fn update_note_content(
        &self,
        id: &str,
        new_body: String,
        new_title: Option<String>,
        expected_version: Option<u64>,
    ) -> Result<Note> {
        validate_note_id(id)?;
        let _note_guard = self.lock_note(id);
        let mut note = self.get_note(id)?;
        if let Some(exp) = expected_version {
            if note.meta.version != exp {
                let conflict_path =
                    save_conflict_copy(&self.conflicts_dir(), id, &new_body)?;
                return Err(MoteError::VersionConflict {
                    id: id.to_string(),
                    expected: exp,
                    actual: note.meta.version,
                    conflict_path,
                });
            }
        }

        let old_inline_tags: HashSet<String> = analyze_body(&note.body)
            .inline_tags
            .into_iter()
            .collect();
        let analysis = analyze_body(&new_body);
        let new_inline_set: HashSet<String> = analysis.inline_tags.iter().cloned().collect();

        if let Some(t) = new_title {
            let trimmed = t.trim();
            if trimmed.is_empty() {
                note.meta.title = analysis.auto_title.clone();
                note.meta.title_source = TitleSource::Auto;
            } else {
                note.meta.title = trimmed.to_string();
                note.meta.title_source = TitleSource::User;
            }
        } else if note.meta.title_source == TitleSource::Auto {
            note.meta.title = analysis.auto_title.clone();
        }

        note.meta.summary = analysis.auto_summary.clone();
        note.meta.has_image = analysis.has_image;
        note.meta.has_code = analysis.has_code;
        note.meta.has_todo = analysis.has_todo;
        note.meta.has_link = analysis.has_link;
        note.meta.has_audio = !note.meta.recordings.is_empty();

        // 同步正文 #tag：移除正文里已删掉的旧 inline #tag，保留手工/AI 标签并合并新出现的 #tag
        let mut tags: BTreeSet<String> = note
            .meta
            .tags
            .iter()
            .filter(|t| !old_inline_tags.contains(*t) || new_inline_set.contains(*t))
            .cloned()
            .collect();
        for t in &analysis.inline_tags {
            tags.insert(t.clone());
        }
        note.meta.tags = tags.into_iter().collect();

        // 若未锁死且尚无主题，先算 1 次向量一算两用尝试轻量归类
        let transcript_text = self.collect_note_transcript_text(&note.meta);
        let precomputed_vec = if !note.meta.topics_locked && note.meta.topics.is_empty() {
            let taxonomy = self.load_taxonomy_cached()?;
            let embed_text = build_embed_text(&note.meta, &new_body, &transcript_text);
            let vec = if embed_text.trim().is_empty() {
                None
            } else {
                self.embedder.try_embed_document(&embed_text)
            };
            note.meta.topics = self.infer_topics_fast(
                &note.meta.title,
                &new_body,
                &analysis,
                &taxonomy,
                &[],
                vec.as_deref(),
            );
            vec
        } else {
            None
        };

        note.meta.updated_at = Local::now();
        note.meta.version += 1;
        note.body = new_body;

        self.persist_active_note_with_vector(&note, precomputed_vec)?;
        Ok(note)
    }

    /// 安全追加内容（适合 CLI 与 Agent 补充记录，不破坏已有正文）
    pub fn append_note(&self, id: &str, text: &str) -> Result<Note> {
        let note = self.get_note(id)?;
        let trimmed = text.trim_end();
        let new_body = if note.body.trim().is_empty() {
            trimmed.to_string()
        } else {
            format!("{}\n\n{}", note.body.trim_end(), trimmed)
        };
        let expected = note.meta.version;
        self.update_note_content(id, new_body, None, Some(expected))
    }

    /// 仅修改元数据区（Frontmatter）：严禁触碰正文 Body，尊重 `topics_locked`，持 per-note 写锁防覆盖并发编辑
    pub fn organize_note(&self, id: &str, input: OrganizeNoteInput) -> Result<Note> {
        validate_note_id(id)?;
        let _note_guard = self.lock_note(id);
        let mut note = self.get_note(id)?;
        let mut taxonomy = self.load_taxonomy_cached()?;

        if let Some(new_topics) = input.topics {
            if note.meta.topics_locked && !input.force_override_locked {
                return Err(MoteError::TopicsLocked(id.to_string()));
            }
            let normalized = normalize_topics(&new_topics, &taxonomy);
            note.meta.topics = normalized.clone();
            if input.lock_topics == Some(true) {
                note.meta.topics_locked = true;
                record_user_correction(
                    &mut taxonomy,
                    &note.meta.id,
                    &note.meta.title,
                    &note.body,
                    &normalized,
                );
                self.save_taxonomy_cached(&taxonomy)?;
            }
        } else if let Some(lock) = input.lock_topics {
            note.meta.topics_locked = lock;
            if lock && !note.meta.topics.is_empty() {
                record_user_correction(
                    &mut taxonomy,
                    &note.meta.id,
                    &note.meta.title,
                    &note.body,
                    &note.meta.topics,
                );
                self.save_taxonomy_cached(&taxonomy)?;
            }
        }

        if let Some(title) = input.title {
            let trimmed = title.trim();
            if !trimmed.is_empty() && note.meta.title_source != TitleSource::User {
                note.meta.title = trimmed.to_string();
            }
        }

        if let Some(tags) = input.tags {
            let mut set: BTreeSet<String> = BTreeSet::new();
            for t in tags {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    set.insert(trimmed.to_string());
                }
            }
            note.meta.tags = set.into_iter().collect();
        }

        if let Some(summary) = input.summary {
            let trimmed = summary.trim();
            if !trimmed.is_empty() {
                note.meta.summary = trimmed.to_string();
            }
        }

        note.meta.updated_at = Local::now();
        note.meta.version += 1;

        self.persist_active_note(&note)?;
        Ok(note)
    }

    /// AI 智能整理单篇笔记（仅修改元数据区，严禁触碰正文）：
    /// - 严格尊重 `topics_locked: true` 与 `TitleSource::User`；
    /// - 先基于快照在锁外调用 LLM，阶段 2 持 per-note 写锁重读磁盘最新正文并只合并元数据，彻底消除并发覆写用户正文的竞态；
    /// - 未配置 LLM 时平滑走本地规则 + 原型增强，绝不报错。
    pub fn ai_organize_note(&self, id: &str, cfg: &GlobalConfig) -> Result<Note> {
        let snapshot = self.get_note(id)?;
        let taxonomy_for_prompt = self.load_taxonomy_cached()?;

        // 阶段 1：外部网络推理（耗时操作，不持锁，绝不直接拿旧快照落盘）
        let llm_suggestion = if let Some(client) = LlmClient::from_config(cfg) {
            let overview = self.list_taxonomy()?;
            Some(client.organize_note_with_streams(
                &snapshot,
                &overview,
                &taxonomy_for_prompt.corrections,
                &cfg.pinned_streams,
            )?)
        } else {
            None
        };

        // 阶段 2：持 per-note 写锁重读磁盘最新正文与元数据，确保 100% 不丢失用户并发敲入的内容
        let _note_guard = self.lock_note(id);
        let mut note = self.get_note(id)?;
        let taxonomy = self.load_taxonomy_cached()?;
        let analysis = analyze_body(&note.body);

        note.meta.has_image = analysis.has_image;
        note.meta.has_code = analysis.has_code;
        note.meta.has_todo = analysis.has_todo;
        note.meta.has_link = analysis.has_link;

        if let Some(suggestion) = llm_suggestion {
            if note.meta.title_source != TitleSource::User {
                if let Some(title) = suggestion.title {
                    note.meta.title = title;
                }
            }
            if let Some(summary) = suggestion.summary {
                note.meta.summary = summary;
            }
            if !note.meta.topics_locked && !suggestion.topics.is_empty() {
                let normalized = normalize_topics(&suggestion.topics, &taxonomy);
                if !normalized.is_empty() {
                    note.meta.topics = normalized.into_iter().take(2).collect();
                }
            }
            let mut tags: BTreeSet<String> = analysis.inline_tags.into_iter().collect();
            for t in suggestion.tags {
                tags.insert(t);
            }
            if !tags.is_empty() {
                note.meta.tags = tags.into_iter().take(8).collect();
            }
        } else {
            // 未配置 LLM：平滑降级到本地规则 + 历史纠偏向量原型增强
            if note.meta.title_source != TitleSource::User {
                note.meta.title = analysis.auto_title.clone();
            }
            note.meta.summary = analysis.auto_summary.clone();

            if !note.meta.topics_locked {
                let transcript_text = self.collect_note_transcript_text(&note.meta);
                let embed_text = build_embed_text(&note.meta, &note.body, &transcript_text);
                let note_vec = self.embedder.try_embed_document(&embed_text);
                let mut inferred = self.infer_topics_fast(
                    &note.meta.title,
                    &note.body,
                    &analysis,
                    &taxonomy,
                    &cfg.pinned_streams,
                    note_vec.as_deref(),
                );

                // 若仍未命中任何已有流，用本地语义向量查最近邻旧卡继承归属
                if inferred.is_empty() {
                    if let Ok(related) = self.related_notes(&note.meta.id, 3) {
                        for rel in related {
                            if !rel.note.topics.is_empty() {
                                inferred = normalize_topics(&rel.note.topics, &taxonomy)
                                    .into_iter()
                                    .take(1)
                                    .collect();
                                break;
                            }
                        }
                    }
                }

                // 主动点「智能归类」且库里尚无任何匹配流时，提炼核心概念词作为首个轻主题
                if inferred.is_empty() {
                    if let Some(kw) =
                        extract_local_keywords(&note.meta.title, &note.body, 1).into_iter().next()
                    {
                        inferred = vec![kw];
                    }
                }

                if !inferred.is_empty() {
                    note.meta.topics = inferred;
                }
            }

            let mut tags: BTreeSet<String> = note.meta.tags.iter().cloned().collect();
            for t in &analysis.inline_tags {
                tags.insert(t.clone());
            }
            if tags.is_empty() {
                for kw in extract_local_keywords(&note.meta.title, &note.body, 3) {
                    tags.insert(kw);
                }
            }
            note.meta.tags = tags.into_iter().take(8).collect();
        }

        note.meta.updated_at = Local::now();
        note.meta.version += 1;
        self.persist_active_note(&note)?;
        Ok(note)
    }

    /// 「问笔记」综合问答：
    /// 先用混合引擎检索 Top N 笔记；若配置了 LLM 则输出带 `[1][2]` 引用角标的精炼中文综述；
    /// 若未配置 LLM（或远端暂时不可达），自动拼接清晰的结构化检索摘要与原文引用，不报错。
    pub fn ask_notes(
        &self,
        question: &str,
        limit: usize,
        cfg: &GlobalConfig,
    ) -> Result<AskNotesResponse> {
        let trimmed_q = question.trim();
        if trimmed_q.is_empty() {
            return Ok(AskNotesResponse {
                answer: "请输入你想向笔记库提出的问题。".to_string(),
                used_llm: false,
                citations: Vec::new(),
            });
        }

        let effective_limit = if limit == 0 { 6 } else { limit.min(20) };
        let hits = self.search_notes(&SearchQuery {
            query: trimmed_q.to_string(),
            limit: Some(effective_limit),
            mode: SearchMode::Hybrid,
            ..Default::default()
        })?;

        if hits.is_empty() {
            return Ok(AskNotesResponse {
                answer: format!("在当前笔记库中未检索到与「{}」直接相关的笔记。", trimmed_q),
                used_llm: false,
                citations: Vec::new(),
            });
        }

        let citations: Vec<AskCitation> = hits
            .iter()
            .enumerate()
            .map(|(i, hit)| AskCitation {
                index: i + 1,
                note_id: hit.note.id.clone(),
                title: hit.note.title.clone(),
                snippet: hit.snippet.clone(),
            })
            .collect();

        if let Some(client) = LlmClient::from_config(cfg) {
            let bodies: Vec<String> = hits
                .iter()
                .map(|h| {
                    self.get_note(&h.note.id)
                        .map(|n| n.body)
                        .unwrap_or_else(|_| h.snippet.clone())
                })
                .collect();
            let sources: Vec<(&SearchHit, &str)> = hits
                .iter()
                .zip(bodies.iter())
                .map(|(h, b)| (h, b.as_str()))
                .collect();

            match client.ask_notes_with_bodies(trimmed_q, &sources) {
                Ok(answer) if !answer.trim().is_empty() => {
                    return Ok(AskNotesResponse {
                        answer,
                        used_llm: true,
                        citations,
                    });
                }
                Ok(_) | Err(_) => {
                    let fallback = build_local_ask_summary(trimmed_q, &hits, true);
                    return Ok(AskNotesResponse {
                        answer: fallback,
                        used_llm: false,
                        citations,
                    });
                }
            }
        }

        let answer = build_local_ask_summary(trimmed_q, &hits, false);
        Ok(AskNotesResponse {
            answer,
            used_llm: false,
            citations,
        })
    }

    fn collect_note_transcript_text(&self, meta: &NoteMeta) -> String {
        Self::collect_note_transcript_text_at(&self.root, meta)
    }

    fn collect_note_transcript_text_at(root: &Path, meta: &NoteMeta) -> String {
        if meta.recordings.is_empty() {
            return String::new();
        }
        let mut parts = Vec::new();
        for rec in &meta.recordings {
            if let Ok(path) = Self::resolve_recording_abs_path(root, &rec.transcript_rel_path) {
                if let Ok(raw) = fs::read_to_string(&path) {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_string());
                    }
                }
            }
        }
        parts.join("\n")
    }

    fn persist_active_note(&self, note: &Note) -> Result<()> {
        self.persist_active_note_with_vector(note, None)
    }

    fn persist_active_note_with_vector(
        &self,
        note: &Note,
        precomputed_vec: Option<Vec<f32>>,
    ) -> Result<()> {
        let serialized = serialize_note_file(&note.meta, &note.body)?;
        let hash = sha256_hex(&serialized);
        write_atomic(&note.path, serialized.as_bytes())?;
        self.register_suppressed_hash(&note.path, &hash);
        let transcript_text = self.collect_note_transcript_text(&note.meta);
        self.index.upsert_note_with_precomputed_vector(
            &note.meta,
            &note.body,
            &transcript_text,
            &hash,
            false,
            self.embedder.as_ref(),
            precomputed_vec,
            false,
        )?;
        Ok(())
    }

    /// 软删除：移入 `.trash/`，更新 `deleted_at`，并从正常搜索索引中移除
    pub fn trash_note(&self, id: &str) -> Result<NoteSummary> {
        validate_note_id(id)?;
        let _note_guard = self.lock_note(id);
        let mut note = self.get_note(id)?;
        note.meta.deleted_at = Some(Local::now());
        note.meta.version += 1;

        let trash_path = self.trash_path(id);
        let serialized = serialize_note_file(&note.meta, &note.body)?;
        let hash = sha256_hex(&serialized);
        write_atomic(&trash_path, serialized.as_bytes())?;
        self.register_suppressed_hash(&trash_path, &hash);
        self.register_suppressed_delete(&note.path);
        fs::remove_file(&note.path)?;

        let transcript_text = self.collect_note_transcript_text(&note.meta);
        self.index.upsert_note_with_transcript(
            &note.meta,
            &note.body,
            &transcript_text,
            &hash,
            true,
            self.embedder.as_ref(),
        )?;
        Ok(NoteSummary::from(&note.meta))
    }

    /// 从回收站一键恢复回 `notes/`，保留原始元数据并重新入索引
    pub fn restore_note(&self, id: &str) -> Result<Note> {
        validate_note_id(id)?;
        let _note_guard = self.lock_note(id);
        let mut note = self.get_trashed_note(id)?;
        note.meta.deleted_at = None;
        note.meta.updated_at = Local::now();
        note.meta.version += 1;

        let active_path = self.note_path(id);
        let serialized = serialize_note_file(&note.meta, &note.body)?;
        let hash = sha256_hex(&serialized);
        write_atomic(&active_path, serialized.as_bytes())?;
        self.register_suppressed_hash(&active_path, &hash);
        self.register_suppressed_delete(&note.path);
        fs::remove_file(&note.path)?;

        note.path = active_path;
        let transcript_text = self.collect_note_transcript_text(&note.meta);
        self.index.upsert_note_with_transcript(
            &note.meta,
            &note.body,
            &transcript_text,
            &hash,
            false,
            self.embedder.as_ref(),
        )?;
        Ok(note)
    }

    /// 彻底删除回收站笔记，并同步清理该笔记专属 `assets/<id>/` 与 `.mote/recordings/<id>/`
    pub fn purge_note(&self, id: &str) -> Result<()> {
        validate_note_id(id)?;
        let _note_guard = self.lock_note(id);
        let trash_path = self.trash_path(id);
        if !trash_path.exists() {
            return Err(MoteError::TrashNotFound(id.to_string()));
        }
        self.register_suppressed_delete(&trash_path);
        fs::remove_file(&trash_path)?;

        let asset_dir = self.note_assets_dir(id);
        if asset_dir.exists() {
            fs::remove_dir_all(&asset_dir)?;
        }

        let rec_dir = self.note_recordings_dir(id);
        if rec_dir.exists() {
            fs::remove_dir_all(&rec_dir)?;
        }

        self.index.remove_note(id)?;
        Ok(())
    }

    /// 批量恢复回收站中的多条笔记，返回实际恢复条数
    pub fn restore_notes(&self, ids: &[String]) -> Result<usize> {
        let mut restored = 0usize;
        let mut seen = std::collections::HashSet::new();
        for raw_id in ids {
            let id = raw_id.trim();
            if id.is_empty() || !seen.insert(id.to_string()) {
                continue;
            }
            match self.restore_note(id) {
                Ok(_) => restored += 1,
                Err(MoteError::TrashNotFound(_)) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(restored)
    }

    /// 批量彻底删除回收站中的多条笔记（含专属附件与录音目录），返回实际删除条数
    pub fn purge_notes(&self, ids: &[String]) -> Result<usize> {
        let mut purged = 0usize;
        let mut seen = std::collections::HashSet::new();
        for raw_id in ids {
            let id = raw_id.trim();
            if id.is_empty() || !seen.insert(id.to_string()) {
                continue;
            }
            match self.purge_note(id) {
                Ok(()) => purged += 1,
                Err(MoteError::TrashNotFound(_)) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(purged)
    }

    /// 一键清空回收站（清除所有回收站笔记、专属附件与录音目录）
    pub fn empty_trash(&self) -> Result<usize> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut ids: Vec<String> = Vec::new();
        for item in self.list_trash()? {
            if seen.insert(item.id.clone()) {
                ids.push(item.id);
            }
        }

        // 顺带兜底扫描 .trash 目录中可能尚未入索引的合法 .md 文件（跳过非法文件名防中断清空）
        if let Ok(entries) = fs::read_dir(self.trash_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("md") {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        if validate_note_id(stem).is_ok() && seen.insert(stem.to_string()) {
                            ids.push(stem.to_string());
                        }
                    }
                }
            }
        }

        self.purge_notes(&ids)
    }

    /// 清理回收站中超过保留天数的过期笔记
    pub fn purge_expired_trash(&self, retention_days: u32) -> Result<Vec<String>> {
        let cutoff = Local::now() - Duration::days(retention_days as i64);
        let trashed = self.list_trash()?;
        let mut purged = Vec::new();
        for item in trashed {
            if let Some(deleted_at) = item.deleted_at {
                if deleted_at < cutoff {
                    self.purge_note(&item.id)?;
                    purged.push(item.id);
                }
            }
        }
        Ok(purged)
    }

    pub fn list_notes(&self, filter: &ListNotesFilter) -> Result<Vec<NoteSummary>> {
        self.index.list_notes(filter, false)
    }

    pub fn list_stream(&self, query: &StreamQuery) -> Result<StreamPage> {
        self.index.list_stream(query, self.embedder.as_ref())
    }

    pub fn list_timeline_months(&self, query: &StreamQuery) -> Result<Vec<TimelineMonth>> {
        self.index
            .list_timeline_months(query, self.embedder.as_ref())
    }

    pub fn get_stream_cards_by_ids(&self, ids: &[String]) -> Result<Vec<StreamCard>> {
        self.index.get_stream_cards_by_ids(ids)
    }

    pub fn get_note_created_at(&self, id: &str) -> Result<Option<DateTime<Local>>> {
        validate_note_id(id)?;
        self.index.get_note_created_at(id)
    }

    pub fn touch_note(&self, id: &str) -> Result<()> {
        validate_note_id(id)?;
        self.index.touch_note(id)
    }

    /// 将一条录音元数据及对应的音频/逐字稿文件安全复制到目标笔记的 `.mote/recordings/<dest_note_id>/` 下，
    /// 保证合并（源卡可从回收站完整恢复）与拆分（两张卡各自独立可播放、互不影响删除）都不丢失播放器。
    fn clone_recording_for_note(
        &self,
        rec: &RecordingMeta,
        dest_note_id: &str,
        existing_ids: &HashSet<String>,
    ) -> Result<RecordingMeta> {
        let dest_dir = self.note_recordings_dir(dest_note_id);
        fs::create_dir_all(&dest_dir)?;

        let mut new_id = rec.id.clone();
        if existing_ids.contains(&new_id) {
            let mut suffix = 2usize;
            loop {
                let candidate = format!("{}-{}", rec.id, suffix);
                if !existing_ids.contains(&candidate) {
                    new_id = candidate;
                    break;
                }
                suffix += 1;
            }
        }

        let audio_ext = Path::new(&rec.audio_rel_path)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("m4a");
        let new_audio_rel = format!(".mote/recordings/{}/{}.{}", dest_note_id, new_id, audio_ext);
        let new_transcript_rel = format!(".mote/recordings/{}/{}.transcript.md", dest_note_id, new_id);

        if let Ok(src_audio) = self.vault_recording_abs_path(&rec.audio_rel_path) {
            if src_audio.exists() {
                let dst_audio = self.root.join(&new_audio_rel);
                if src_audio != dst_audio {
                    fs::copy(&src_audio, &dst_audio)?;
                }
            }
        }
        if let Ok(src_transcript) = self.vault_recording_abs_path(&rec.transcript_rel_path) {
            if src_transcript.exists() {
                let dst_transcript = self.root.join(&new_transcript_rel);
                if src_transcript != dst_transcript {
                    fs::copy(&src_transcript, &dst_transcript)?;
                }
            }
        }

        Ok(RecordingMeta {
            id: new_id,
            created_at: rec.created_at,
            duration_secs: rec.duration_secs,
            audio_rel_path: new_audio_rel,
            transcript_rel_path: new_transcript_rel,
            dual_track: rec.dual_track,
            template_id: rec.template_id.clone(),
        })
    }

    /// 克隆正文里引用的 `assets/<src_note_id>/...` 附件到 `assets/<dest_note_id>/...`，
    /// 并重写正文相对路径，避免源笔记被彻底删除（`purge_note`）时目标/拆分笔记图片裂图丢失。
    fn clone_referenced_assets_for_note(
        &self,
        body: &str,
        src_note_id: &str,
        dest_note_id: &str,
    ) -> Result<String> {
        if src_note_id == dest_note_id || !body.contains("assets/") {
            return Ok(body.to_string());
        }
        let prefix = format!("assets/{}/", src_note_id);
        let refs = extract_referenced_assets(body);
        let mut updated_body = body.to_string();
        let dest_dir = self.note_assets_dir(dest_note_id);

        for rel in refs {
            let Some(file_subpath) = rel.strip_prefix(&prefix) else {
                continue;
            };
            if file_subpath.is_empty() || file_subpath.contains('/') || file_subpath.contains("..") {
                continue;
            }
            let Ok(src_abs) = self.vault_asset_abs_path(&rel) else {
                continue;
            };
            if !src_abs.is_file() {
                continue;
            }
            fs::create_dir_all(&dest_dir)?;
            let dest_name = Self::dedup_file_name_in_dir(&dest_dir, file_subpath);
            let dst_abs = dest_dir.join(&dest_name);
            if src_abs != dst_abs {
                fs::copy(&src_abs, &dst_abs)?;
            }
            let old_rel = format!("assets/{}/{}", src_note_id, file_subpath);
            let new_rel = format!("assets/{}/{}", dest_note_id, dest_name);
            updated_body = updated_body.replace(&old_rel, &new_rel);
        }

        Ok(updated_body)
    }

    fn dedup_file_name_in_dir(dir: &Path, base_name: &str) -> String {
        if !dir.join(base_name).exists() {
            return base_name.to_string();
        }
        let path = Path::new(base_name);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("file");
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let mut rng = rand::thread_rng();
        for _ in 0..32 {
            let suffix: u16 = rng.gen();
            let candidate = if ext.is_empty() {
                format!("{}-{:04x}", stem, suffix)
            } else {
                format!("{}-{:04x}.{}", stem, suffix, ext)
            };
            if !dir.join(&candidate).exists() {
                return candidate;
            }
        }
        let ts = Local::now().format("%Y%m%d%H%M%S%3f");
        if ext.is_empty() {
            format!("{}-{}", stem, ts)
        } else {
            format!("{}-{}.{}", stem, ts, ext)
        }
    }

    /// 合并两张卡片：将 `source_id` 的正文、主题/标签、图片附件和所有录音/逐字稿并入 `target_id`，
    /// 并把 `source_id` 软删除进回收站（随时可撤销恢复，且即使 source 后续被彻底删除也不破坏目标附件与录音）
    pub fn merge_notes(&self, target_id: &str, source_id: &str) -> Result<Note> {
        if target_id == source_id {
            return Err(MoteError::Config("不能将笔记与自身合并".to_string()));
        }
        validate_note_id(target_id)?;
        validate_note_id(source_id)?;
        let (_g1, _g2) = self.lock_note_pair(target_id, source_id);
        let mut target = self.get_note(target_id)?;
        let source = self.get_note(source_id)?;

        // 克隆 source 正文中引用的 assets/<source_id>/ 图片到 target 专属目录，防止 source 被 purge 后裂图
        let cloned_source_body =
            self.clone_referenced_assets_for_note(&source.body, source_id, target_id)?;

        let merged_body = match (target.body.trim_end(), cloned_source_body.trim()) {
            ("", s) => s.to_string(),
            (t, "") => t.to_string(),
            (t, s) => format!("{}\n\n{}", t, s),
        };

        let taxonomy = self.load_taxonomy_cached()?;
        let analysis = analyze_body(&merged_body);

        let mut merged_topics = target.meta.topics.clone();
        for t in &source.meta.topics {
            if !merged_topics.contains(t) {
                merged_topics.push(t.clone());
            }
        }
        target.meta.topics = normalize_topics(&merged_topics, &taxonomy);
        target.meta.topics_locked = target.meta.topics_locked || source.meta.topics_locked;

        let mut tag_set: BTreeSet<String> = target.meta.tags.iter().cloned().collect();
        for t in &source.meta.tags {
            tag_set.insert(t.clone());
        }
        for t in &analysis.inline_tags {
            tag_set.insert(t.clone());
        }
        target.meta.tags = tag_set.into_iter().collect();

        // 保留并合并双方所有录音与逐字稿；若同一录音（拆分后再合并）已存在同 id 且同 created_at 则跳过重复克隆
        if !source.meta.recordings.is_empty() {
            let mut existing_ids: HashSet<String> = target
                .meta
                .recordings
                .iter()
                .map(|r| r.id.clone())
                .collect();
            for rec in &source.meta.recordings {
                let already_same = target
                    .meta
                    .recordings
                    .iter()
                    .any(|t| t.id == rec.id && t.created_at == rec.created_at && t.duration_secs == rec.duration_secs);
                if already_same {
                    continue;
                }
                let cloned = self.clone_recording_for_note(rec, target_id, &existing_ids)?;
                existing_ids.insert(cloned.id.clone());
                target.meta.recordings.push(cloned);
            }
        }

        if target.meta.title_source == TitleSource::Auto {
            if source.meta.title_source == TitleSource::User && !source.meta.title.trim().is_empty() {
                target.meta.title = source.meta.title.clone();
                target.meta.title_source = TitleSource::User;
            } else {
                target.meta.title = analysis.auto_title;
            }
        }
        target.meta.summary = analysis.auto_summary;
        target.meta.has_image = analysis.has_image;
        target.meta.has_code = analysis.has_code;
        target.meta.has_todo = analysis.has_todo;
        target.meta.has_link = analysis.has_link;
        target.meta.has_audio = !target.meta.recordings.is_empty();
        target.meta.updated_at = Local::now();
        target.meta.version += 1;
        target.body = merged_body;

        self.persist_active_note(&target)?;

        // 已持有双锁，直接执行 source 软删逻辑避免二次重入 lock_note(source_id)
        let mut src_to_trash = source;
        src_to_trash.meta.deleted_at = Some(Local::now());
        src_to_trash.meta.version += 1;
        let trash_path = self.trash_path(source_id);
        let serialized = serialize_note_file(&src_to_trash.meta, &src_to_trash.body)?;
        let hash = sha256_hex(&serialized);
        write_atomic(&trash_path, serialized.as_bytes())?;
        self.register_suppressed_hash(&trash_path, &hash);
        self.register_suppressed_delete(&src_to_trash.path);
        fs::remove_file(&src_to_trash.path)?;
        let transcript_text = self.collect_note_transcript_text(&src_to_trash.meta);
        self.index.upsert_note_with_transcript(
            &src_to_trash.meta,
            &src_to_trash.body,
            &transcript_text,
            &hash,
            true,
            self.embedder.as_ref(),
        )?;

        Ok(target)
    }

    /// 拆分一张卡片：原卡保留 `first_body` 及原有录音，后半段 `second_body` 拆为一张继承原主题、附件与录音播放器的新独立卡片
    pub fn split_note(
        &self,
        id: &str,
        first_body: String,
        second_body: String,
    ) -> Result<(Note, Note)> {
        let trimmed_second = second_body.trim();
        if trimmed_second.is_empty() {
            return Err(MoteError::Config("拆分后的后半段内容不能为空".to_string()));
        }
        let orig = self.get_note(id)?;
        let expected = orig.meta.version;
        let updated_first = self.update_note_content(id, first_body, None, Some(expected))?;

        let mut new_second = self.create_note(CreateNoteInput {
            body: trimmed_second.to_string(),
            title: None,
            topics: if orig.meta.topics.is_empty() {
                None
            } else {
                Some(orig.meta.topics.clone())
            },
            tags: None,
            summary: None,
            lock_topics: orig.meta.topics_locked,
        })?;

        let mut second_modified = false;
        let cloned_second_body =
            self.clone_referenced_assets_for_note(&new_second.body, id, &new_second.meta.id)?;
        if cloned_second_body != new_second.body {
            new_second.body = cloned_second_body;
            second_modified = true;
        }

        if !orig.meta.recordings.is_empty() {
            let mut existing_ids = HashSet::new();
            for rec in &orig.meta.recordings {
                let cloned = self.clone_recording_for_note(rec, &new_second.meta.id, &existing_ids)?;
                existing_ids.insert(cloned.id.clone());
                new_second.meta.recordings.push(cloned);
            }
            new_second.meta.has_audio = !new_second.meta.recordings.is_empty();
            second_modified = true;
        }

        if second_modified {
            new_second.meta.updated_at = Local::now();
            new_second.meta.version += 1;
            self.persist_active_note(&new_second)?;
        }

        Ok((updated_first, new_second))
    }

    pub fn list_trash(&self) -> Result<Vec<NoteSummary>> {
        self.index.list_notes_all_trash()
    }

    pub fn count_trash(&self) -> Result<usize> {
        self.index.count_trash()
    }

    pub fn search_notes(&self, query: &SearchQuery) -> Result<Vec<SearchHit>> {
        self.index.search(query, self.embedder.as_ref())
    }

    pub fn related_notes(&self, id: &str, limit: usize) -> Result<Vec<RelatedNote>> {
        validate_note_id(id)?;
        self.index
            .related_notes(id, limit, self.embedder.as_ref())
    }

    pub fn related_notes_with_total(&self, id: &str, limit: usize) -> Result<RelatedNotesResult> {
        validate_note_id(id)?;
        self.index
            .related_notes_with_total(id, limit, self.embedder.as_ref())
    }

    pub fn list_taxonomy(&self) -> Result<TaxonomyOverview> {
        let store = self.load_taxonomy_cached()?;
        self.index
            .taxonomy_overview(self.active_topic_days, store.corrections.len())
    }

    /// 一键无损重洗（Re-cluster）：
    /// - 如果提供显式 `mappings`（例如将 ["AI产品", "人工智能"] 合并到 "AI 工程"），按映射合并并持久化到 aliases；
    /// - 如果 `mappings` 为空，自动使用本地向量聚类对所有未锁定笔记重新归纳主题；
    /// - 严格尊重 `topics_locked: true`，绝不动正文与文件路径。
    pub fn recluster_topics(&self, mappings: &[ReclusterMapping]) -> Result<ReclusterReport> {
        self.recluster_topics_with_progress(mappings, |_| {})
    }

    /// 带实时进度回调的高速一键无损重洗（纯本地离线命名，保持向后兼容）。
    pub fn recluster_topics_with_progress<F>(
        &self,
        mappings: &[ReclusterMapping],
        on_progress: F,
    ) -> Result<ReclusterReport>
    where
        F: FnMut(ReclusterProgress),
    {
        self.recluster_topics_with_config(mappings, None, on_progress)
    }

    /// 带配置与实时进度回调的高速一键无损重洗：
    /// - 无映射时直接基于常驻 `VectorMatrixCache` 跑扁平向量聚类（软收敛至 15~50 个高层主题），
    ///   仅拉取每簇代表样本的 `title + summary` 命名；
    /// - 若 `cfg` 中已配置 LLM，优先用单次批量请求让 LLM 为各簇生成 2~6 字高层中文主题名，
    ///   网络失败或单簇异常时平滑降级到本地关键词命名；
    /// - 仅读盘修改真正发生变化的 `.md` 文件，使用 `write_atomic_fast` + `sync_dir` + 单事务 `update_notes_topics_batch`，
    ///   完全跳过正文分词与向量重算。
    pub fn recluster_topics_with_config<F>(
        &self,
        mappings: &[ReclusterMapping],
        cfg: Option<&GlobalConfig>,
        mut on_progress: F,
    ) -> Result<ReclusterReport>
    where
        F: FnMut(ReclusterProgress),
    {
        let mut store = self.load_taxonomy_cached()?;
        let mut merged_aliases = 0usize;

        for m in mappings {
            let target = m.to.trim();
            if target.is_empty() || is_placeholder_topic(target) {
                continue;
            }
            for src in &m.from {
                let s = src.trim();
                if s.is_empty() || s == target || is_placeholder_topic(s) {
                    continue;
                }
                // 防环状别名：如果 target 沿现有 aliases 链最终会回到 s，先移除会成环的边
                if creates_alias_cycle(&store.aliases, s, target) {
                    continue;
                }
                store.aliases.insert(s.to_string(), target.to_string());
                merged_aliases += 1;
            }
        }

        let (scanned_notes, skipped_locked_notes) = self.index.count_active_and_locked()?;
        on_progress(ReclusterProgress {
            stage: "prepare".to_string(),
            scanned: 0,
            updated: 0,
            total: scanned_notes,
        });

        let mut to_update: Vec<(String, Vec<String>)> = Vec::new();

        if mappings.is_empty() {
            on_progress(ReclusterProgress {
                stage: "clustering".to_string(),
                scanned: 0,
                updated: 0,
                total: scanned_notes,
            });

            let (unlocked_ids, flat_vecs, dims) = self
                .index
                .extract_unlocked_vectors_for_clustering(self.embedder.as_ref())?;
            let clusters = auto_cluster_vectors(
                &flat_vecs,
                dims,
                unlocked_ids.len(),
                self.embedder.clustering_threshold(),
                15,
                50,
            );

            on_progress(ReclusterProgress {
                stage: "naming".to_string(),
                scanned: unlocked_ids.len(),
                updated: 0,
                total: scanned_notes,
            });

            // 仅按所有簇的代表样本 ID 一次性批量从 SQLite 查 title + summary 命名
            let mut rep_ids: Vec<String> = Vec::new();
            let mut rep_seen = HashSet::new();
            for cluster in &clusters {
                for &idx in &cluster.representative_indices {
                    if let Some(id) = unlocked_ids.get(idx) {
                        if rep_seen.insert(id.as_str()) {
                            rep_ids.push(id.clone());
                        }
                    }
                }
            }
            let meta_samples = self.index.load_titles_and_summaries(&rep_ids)?;

            let cluster_sample_texts: Vec<Vec<String>> = clusters
                .iter()
                .map(|cluster| {
                    cluster
                        .representative_indices
                        .iter()
                        .filter_map(|&idx| unlocked_ids.get(idx))
                        .filter_map(|id| meta_samples.get(id))
                        .map(|(title, summary)| {
                            if summary.is_empty() || summary == title {
                                title.clone()
                            } else {
                                format!("{} {}", title, summary)
                            }
                        })
                        .collect()
                })
                .collect();

            // 若配置了 LLM，用单次批量请求为所有聚类簇起 2~6 字高层中文主题名；失败时平滑降级本地命名
            let llm_names: Vec<Option<String>> = if let Some(client) =
                cfg.and_then(LlmClient::from_config)
            {
                if clusters.is_empty() {
                    Vec::new()
                } else {
                    let mut existing_streams: Vec<String> = Vec::new();
                    if let Some(c) = cfg {
                        existing_streams.extend(c.pinned_streams.iter().cloned());
                    }
                    if let Ok(overview) = self.list_taxonomy() {
                        existing_streams
                            .extend(overview.active_topics.into_iter().map(|t| t.name));
                    }
                    match client.name_clusters_batch(&cluster_sample_texts, &existing_streams) {
                        Ok(names) => names,
                        Err(err) => {
                            eprintln!(
                                "[mote] LLM batch cluster naming failed, falling back to local naming: {}",
                                err
                            );
                            vec![None; clusters.len()]
                        }
                    }
                }
            } else {
                vec![None; clusters.len()]
            };

            let mut auto_assignments: HashMap<String, Vec<String>> = HashMap::new();
            for (cluster_idx, cluster) in clusters.iter().enumerate() {
                let sample_texts = &cluster_sample_texts[cluster_idx];
                let cluster_name = llm_names
                    .get(cluster_idx)
                    .and_then(|opt| opt.clone())
                    .unwrap_or_else(|| {
                        let sample_refs: Vec<&str> =
                            sample_texts.iter().map(|s| s.as_str()).collect();
                        name_cluster_from_samples(&sample_refs)
                    });
                let normalized = normalize_topics(&[cluster_name], &store);
                if normalized.is_empty() {
                    continue;
                }
                for &idx in &cluster.member_indices {
                    if let Some(id) = unlocked_ids.get(idx) {
                        auto_assignments.insert(id.clone(), normalized.clone());
                    }
                }
            }

            if !auto_assignments.is_empty() {
                let assigned_ids: Vec<String> = auto_assignments.keys().cloned().collect();
                let current_topics = self.index.load_topics_by_ids(&assigned_ids)?;
                for (id, new_topics) in auto_assignments {
                    let old_topics = current_topics.get(&id).cloned().unwrap_or_default();
                    if new_topics != old_topics {
                        to_update.push((id, new_topics));
                    }
                }
            }
        } else {
            let alias_keys: Vec<String> = store.aliases.keys().cloned().collect();
            let candidate_ids = self.index.find_note_ids_by_topics(&alias_keys, true)?;
            if !candidate_ids.is_empty() {
                let current_topics = self.index.load_topics_by_ids(&candidate_ids)?;
                for id in candidate_ids {
                    let old_topics = current_topics.get(&id).cloned().unwrap_or_default();
                    let new_topics = normalize_topics(&old_topics, &store);
                    if new_topics != old_topics {
                        to_update.push((id, new_topics));
                    }
                }
            }
        }

        // 每批 200 篇并发读盘（单篇持 note 分段写锁重读最新正文，绝不覆盖用户并发编辑）+ write_atomic_fast + sync_dir + 批量提交 SQLite
        let total_updates = to_update.len();
        let mut updated_notes = 0usize;

        on_progress(ReclusterProgress {
            stage: "writing".to_string(),
            scanned: scanned_notes,
            updated: 0,
            total: total_updates,
        });

        // 每批 2000 篇：多核并发读盘 + 快速原地重写 topics/version（免除 9,700 次 serde_yaml 全量解析序列化）
        // + 有界并发（最多 4 线程，规避 APFS 高并发同目录锁争用）+ 全部写完统一 sync_dir 一次。
        const RECLUSTER_BATCH: usize = 2000;
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(4);
        let notes_dir_owned = self.notes_dir();
        let notes_dir_ref = notes_dir_owned.as_path();
        let canon_root_ref = self.canon_root.as_path();
        let notes_dir_canon_ref = self.notes_dir_canon.as_path();
        let suppressed_ref = self.suppressed_watcher_hashes.as_ref();

        for batch in to_update.chunks(RECLUSTER_BATCH) {
            let batch_updates: Vec<(String, Vec<String>, bool, u64, String)> =
                if batch.len() >= 32 && workers > 1 {
                    let sub_size = (batch.len() + workers - 1) / workers;
                    std::thread::scope(|scope| {
                        let mut handles = Vec::new();
                        for sub in batch.chunks(sub_size) {
                            handles.push(scope.spawn(move || -> Result<Vec<(String, Vec<String>, bool, u64, String)>> {
                                let mut local_out = Vec::with_capacity(sub.len());
                                for (id, new_topics) in sub {
                                    if let Some(item) = Self::apply_recluster_topic_to_note_static(
                                        notes_dir_ref,
                                        canon_root_ref,
                                        notes_dir_canon_ref,
                                        suppressed_ref,
                                        id,
                                        new_topics,
                                    )? {
                                        local_out.push(item);
                                    }
                                }
                                Ok(local_out)
                            }));
                        }
                        let mut combined = Vec::with_capacity(batch.len());
                        for h in handles {
                            match h.join() {
                                Ok(Ok(part)) => combined.extend(part),
                                Ok(Err(e)) => return Err(e),
                                Err(_) => {
                                    return Err(MoteError::Config(
                                        "recluster worker thread panicked".to_string(),
                                    ));
                                }
                            }
                        }
                        Ok(combined)
                    })?
                } else {
                    let mut local_out = Vec::with_capacity(batch.len());
                    for (id, new_topics) in batch {
                        if let Some(item) = Self::apply_recluster_topic_to_note_static(
                            notes_dir_ref,
                            canon_root_ref,
                            notes_dir_canon_ref,
                            suppressed_ref,
                            id,
                            new_topics,
                        )? {
                            local_out.push(item);
                        }
                    }
                    local_out
                };

            if !batch_updates.is_empty() {
                self.index.update_notes_topics_batch(&batch_updates)?;
                updated_notes += batch_updates.len();
            }

            on_progress(ReclusterProgress {
                stage: "writing".to_string(),
                scanned: scanned_notes,
                updated: updated_notes,
                total: total_updates,
            });
        }

        if updated_notes > 0 {
            sync_dir(&self.notes_dir());
        }

        // 所有笔记批次安全落盘并提交索引后，再持久化别名映射到 taxonomy.json，避免中途失败残留半态别名
        if merged_aliases > 0 {
            self.save_taxonomy_cached(&store)?;
        }

        on_progress(ReclusterProgress {
            stage: "done".to_string(),
            scanned: scanned_notes,
            updated: updated_notes,
            total: total_updates,
        });

        Ok(ReclusterReport {
            scanned_notes,
            updated_notes,
            skipped_locked_notes,
            merged_aliases,
        })
    }

    fn apply_recluster_topic_to_note_static(
        notes_dir: &Path,
        canon_root: &Path,
        notes_dir_canon: &Path,
        suppressed_watcher_hashes: Option<&Arc<Mutex<HashMap<PathBuf, String>>>>,
        id: &str,
        new_topics: &[String],
    ) -> Result<Option<(String, Vec<String>, bool, u64, String)>> {
        let bucket = note_lock_bucket(canon_root, id);
        let _note_guard = note_write_locks()[bucket]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let file_name = format!("{}.md", id);
        let path = notes_dir.join(&file_name);
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };

        // 快路径：原地重写 Frontmatter 的 topics 与 version，零 serde_yaml 全量反序列化/重序列化，正文 100% 字节原样保留
        let (final_id, final_topics, final_locked, final_version, serialized) =
            if let Some((new_ver, rewritten)) =
                try_rewrite_topics_and_version_fast(&raw, new_topics)?
            {
                (
                    id.to_string(),
                    new_topics.to_vec(),
                    false,
                    new_ver,
                    rewritten,
                )
            } else {
                // 回退标准全量 YAML 路径（含 topics_locked: true 检查与无 Frontmatter 文件兼容）
                let mut note = Self::parse_note_from_raw(&path, id, &raw)?;
                if note.meta.topics_locked {
                    return Ok(None);
                }
                if note.meta.topics == new_topics {
                    return Ok(None);
                }
                note.meta.topics = new_topics.to_vec();
                note.meta.version += 1;
                let s = serialize_note_file(&note.meta, &note.body)?;
                (
                    note.meta.id,
                    note.meta.topics,
                    note.meta.topics_locked,
                    note.meta.version,
                    s,
                )
            };

        let hash = sha256_hex(&serialized);
        write_atomic_fast_in_existing_dir(notes_dir, &file_name, serialized.as_bytes())?;
        if let Some(map) = suppressed_watcher_hashes {
            if let Ok(mut guard) = map.lock() {
                if guard.len() > 16_384 {
                    guard.clear();
                }
                guard.insert(path.clone(), hash.clone());
                let canon = notes_dir_canon.join(&file_name);
                if canon != path {
                    guard.insert(canon, hash.clone());
                }
            }
        }

        Ok(Some((
            final_id,
            final_topics,
            final_locked,
            final_version,
            hash,
        )))
    }

    /// 删除指定命名瀑布流（仅剥离该流标签与纠偏记录，所有笔记正文与文件 100% 保留在「全部」瀑布流中）
    pub fn delete_stream(&self, stream_name: &str) -> Result<usize> {
        let target = stream_name.trim();
        if target.is_empty() {
            return Ok(0);
        }

        // 1. 清理 taxonomy.json 中指向该流的别名、关键词与纠偏样本，避免后续自动归类让它“复活”
        let mut store = self.load_taxonomy_cached()?;
        let mut store_changed = false;
        if store.topic_keywords.remove(target).is_some() {
            store_changed = true;
        }
        let before_aliases = store.aliases.len();
        store.aliases.retain(|k, v| k != target && v != target);
        if store.aliases.len() != before_aliases {
            store_changed = true;
        }
        for corr in &mut store.corrections {
            let before = corr.topics.len();
            corr.topics.retain(|t| t != target);
            if corr.topics.len() != before {
                store_changed = true;
            }
        }
        let before_corrs = store.corrections.len();
        store.corrections.retain(|c| !c.topics.is_empty());
        if store.corrections.len() != before_corrs {
            store_changed = true;
        }
        if store_changed {
            self.save_taxonomy_cached(&store)?;
        }

        // 2. 先走 SQL 关联表精准定位受影响笔记，仅读盘修改变化文件 + 单事务批更新（不重算向量）
        let affected_ids = self
            .index
            .find_note_ids_by_topics(&[target.to_string()], false)?;
        let mut batch_updates: Vec<(String, Vec<String>, bool, u64, String)> =
            Vec::with_capacity(affected_ids.len());

        for id in affected_ids {
            let _note_guard = self.lock_note(&id);
            let path = self.note_path(&id);
            if !path.exists() {
                continue;
            }
            let mut note = self.read_note_at(&path, &id)?;
            let before = note.meta.topics.len();
            note.meta.topics.retain(|t| t != target);
            if note.meta.topics.len() != before {
                if note.meta.topics.is_empty() {
                    note.meta.topics_locked = false;
                }
                note.meta.version += 1;
                let serialized = serialize_note_file(&note.meta, &note.body)?;
                let hash = sha256_hex(&serialized);
                write_atomic_fast(&path, serialized.as_bytes())?;
                self.register_suppressed_hash(&path, &hash);
                batch_updates.push((
                    note.meta.id,
                    note.meta.topics,
                    note.meta.topics_locked,
                    note.meta.version,
                    hash,
                ));
            }
        }

        let updated_notes = batch_updates.len();
        if !batch_updates.is_empty() {
            sync_dir(&self.notes_dir());
            self.index.update_notes_topics_batch(&batch_updates)?;
        }

        Ok(updated_notes)
    }

    /// 无损重命名指定瀑布流（同步更新所有活跃笔记归属与 taxonomy 记忆，若目标名已存在则自动合并去重）
    pub fn rename_stream(&self, from_name: &str, to_name: &str) -> Result<usize> {
        let from = from_name.trim();
        let to = to_name.trim();
        if from.is_empty() || to.is_empty() || from == to {
            return Ok(0);
        }

        // 1. 迁移 taxonomy.json 中的关键词、别名与纠偏样本，保留 AI 记忆且避免旧名“复活”
        let mut store = self.load_taxonomy_cached()?;
        let mut store_changed = false;

        if let Some(old_keywords) = store.topic_keywords.remove(from) {
            let entry = store.topic_keywords.entry(to.to_string()).or_default();
            for kw in old_keywords {
                if !entry.contains(&kw) {
                    entry.push(kw);
                }
            }
            store_changed = true;
        }

        let mut next_aliases = std::collections::BTreeMap::new();
        for (k, v) in store.aliases.iter() {
            if k == to {
                store_changed = true;
                continue;
            }
            if k == from {
                store_changed = true;
                continue;
            }
            let mapped_v = if v == from {
                store_changed = true;
                to.to_string()
            } else {
                v.clone()
            };
            if mapped_v != *k {
                next_aliases.insert(k.clone(), mapped_v);
            } else {
                store_changed = true;
            }
        }
        next_aliases.insert(from.to_string(), to.to_string());
        if next_aliases != store.aliases {
            store.aliases = next_aliases;
            store_changed = true;
        }

        for corr in &mut store.corrections {
            if corr.topics.iter().any(|t| t == from) {
                let mut deduped = Vec::with_capacity(corr.topics.len());
                for t in &corr.topics {
                    let mapped = if t == from { to } else { t.as_str() };
                    if !deduped.iter().any(|x: &String| x == mapped) {
                        deduped.push(mapped.to_string());
                    }
                }
                corr.topics = deduped;
                store_changed = true;
            }
        }

        if store_changed {
            self.save_taxonomy_cached(&store)?;
        }

        // 2. 先走 SQL 关联表精准定位受影响笔记，仅读盘修改变化文件 + 单事务批更新（不重算向量）
        let affected_ids = self
            .index
            .find_note_ids_by_topics(&[from.to_string()], false)?;
        let mut batch_updates: Vec<(String, Vec<String>, bool, u64, String)> =
            Vec::with_capacity(affected_ids.len());

        for id in affected_ids {
            let _note_guard = self.lock_note(&id);
            let path = self.note_path(&id);
            if !path.exists() {
                continue;
            }
            let mut note = self.read_note_at(&path, &id)?;
            if note.meta.topics.iter().any(|t| t == from) {
                let mut deduped = Vec::with_capacity(note.meta.topics.len());
                for t in &note.meta.topics {
                    let mapped = if t == from { to } else { t.as_str() };
                    if !deduped.iter().any(|x: &String| x == mapped) {
                        deduped.push(mapped.to_string());
                    }
                }
                note.meta.topics = deduped;
                note.meta.version += 1;
                let serialized = serialize_note_file(&note.meta, &note.body)?;
                let hash = sha256_hex(&serialized);
                write_atomic_fast(&path, serialized.as_bytes())?;
                self.register_suppressed_hash(&path, &hash);
                batch_updates.push((
                    note.meta.id,
                    note.meta.topics,
                    note.meta.topics_locked,
                    note.meta.version,
                    hash,
                ));
            }
        }

        let updated_notes = batch_updates.len();
        if !batch_updates.is_empty() {
            sync_dir(&self.notes_dir());
            self.index.update_notes_topics_batch(&batch_updates)?;
        }

        Ok(updated_notes)
    }

    /// 保存图片附件到 `assets/<note-id>/<filename>`，返回 Markdown 标准相对路径 `../assets/<note-id>/<filename>`：
    /// - 严格过滤 `.`/`..`/隐藏前缀，防止路径穿越；
    /// - 同名文件自动追加短随机后缀去重，绝不覆盖已有附件。
    pub fn save_attachment(
        &self,
        note_id: &str,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<String> {
        validate_note_id(note_id)?;
        let raw_base = Path::new(file_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let safe_name: String = raw_base
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed_dots = safe_name.trim_start_matches('.');
        let base_name = if trimmed_dots.is_empty()
            || trimmed_dots == "."
            || trimmed_dots == ".."
            || trimmed_dots.contains("..")
        {
            format!("img-{}.png", Local::now().format("%Y%m%d-%H%M%S"))
        } else {
            trimmed_dots.to_string()
        };

        let dir = self.note_assets_dir(note_id);
        fs::create_dir_all(&dir)?;
        let final_name = Self::dedup_file_name_in_dir(&dir, &base_name);
        let target = dir.join(&final_name);
        write_atomic(&target, bytes)?;
        Ok(format!("../assets/{}/{}", note_id, final_name))
    }

    /// 从 Base64（自动兼容 `data:image/...;base64,...` 前缀）落盘附件，返回相对路径与绝对路径
    pub fn save_attachment_base64(
        &self,
        note_id: &str,
        file_name: &str,
        base64_data: &str,
    ) -> Result<SavedAttachment> {
        let payload = match base64_data.trim().split_once(";base64,") {
            Some((_, rest)) => rest,
            None => base64_data.trim(),
        };
        let compact: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(compact.as_bytes())
            .map_err(|e| MoteError::Base64(e.to_string()))?;

        let relative_path = self.save_attachment(note_id, file_name, &bytes)?;
        let absolute_path = self.vault_asset_abs_path(&relative_path)?;
        Ok(SavedAttachment {
            relative_path,
            absolute_path,
        })
    }

    /// 将笔记中的附件相对路径（如 `../assets/<note-id>/<file>` 或 `assets/<note-id>/<file>`）安全解析为绝对路径
    pub fn vault_asset_abs_path(&self, relative_path: &str) -> Result<PathBuf> {
        let trimmed = relative_path
            .trim()
            .split('?')
            .next()
            .unwrap_or("")
            .split('#')
            .next()
            .unwrap_or("")
            .replace('\\', "/");

        let stripped = trimmed
            .strip_prefix("../")
            .or_else(|| trimmed.strip_prefix("./"))
            .unwrap_or(&trimmed);

        if !stripped.starts_with("assets/") {
            return Err(MoteError::Config(format!(
                "invalid asset relative path (must point under assets/): {}",
                relative_path
            )));
        }

        let rel_path = Path::new(stripped);
        for comp in rel_path.components() {
            match comp {
                Component::Normal(_) => {}
                _ => {
                    return Err(MoteError::Config(format!(
                        "unsafe path traversal in asset path: {}",
                        relative_path
                    )));
                }
            }
        }

        Ok(self.root.join(rel_path))
    }

    /// 将录音或逐字稿相对路径（必须位于 `.mote/recordings/` 下）安全解析为绝对路径，防路径穿越
    pub fn vault_recording_abs_path(&self, relative_path: &str) -> Result<PathBuf> {
        Self::resolve_recording_abs_path(&self.root, relative_path)
    }

    fn resolve_recording_abs_path(root: &Path, relative_path: &str) -> Result<PathBuf> {
        let trimmed = relative_path
            .trim()
            .replace('\\', "/");
        let stripped = trimmed
            .strip_prefix("./")
            .unwrap_or(&trimmed);

        if !stripped.starts_with(".mote/recordings/") {
            return Err(MoteError::Config(format!(
                "invalid recording relative path (must point under .mote/recordings/): {}",
                relative_path
            )));
        }

        let rel_path = Path::new(stripped);
        for comp in rel_path.components() {
            match comp {
                Component::Normal(_) => {}
                _ => {
                    return Err(MoteError::Config(format!(
                        "unsafe path traversal in recording path: {}",
                        relative_path
                    )));
                }
            }
        }

        Ok(root.join(rel_path))
    }

    /// 为指定笔记挂载（或更新）一条录音元数据，同步写入 Frontmatter 并把逐字稿纳入 FTS5 全文索引
    pub fn attach_recording(&self, note_id: &str, recording: RecordingMeta) -> Result<Note> {
        validate_note_id(note_id)?;
        let _note_guard = self.lock_note(note_id);
        let mut note = self.get_note(note_id)?;
        if let Some(existing) = note
            .meta
            .recordings
            .iter_mut()
            .find(|r| r.id == recording.id)
        {
            *existing = recording;
        } else {
            note.meta.recordings.push(recording);
        }
        note.meta.has_audio = !note.meta.recordings.is_empty();
        note.meta.updated_at = Local::now();
        note.meta.version += 1;
        self.persist_active_note(&note)?;
        Ok(note)
    }

    /// 读取指定笔记某条录音的元数据、原始逐字稿 Markdown 与解析后的片段列表；
    /// 若 `recording_id` 为空字符串，默认返回最新一条录音。
    pub fn read_transcript(
        &self,
        note_id: &str,
        recording_id: &str,
    ) -> Result<(RecordingMeta, String, Vec<TranscriptSegment>)> {
        let note = self.get_note(note_id)?;
        let rec = if recording_id.trim().is_empty() {
            note.meta.recordings.last().cloned()
        } else {
            note.meta
                .recordings
                .iter()
                .find(|r| r.id == recording_id)
                .cloned()
        }
        .ok_or_else(|| {
            MoteError::Config(format!(
                "笔记 {} 中未找到录音记录 {}",
                note_id, recording_id
            ))
        })?;

        let raw_markdown = match self.vault_recording_abs_path(&rec.transcript_rel_path) {
            Ok(path) if path.exists() => fs::read_to_string(&path)?,
            _ => String::new(),
        };
        let segments = parse_transcript_markdown(&raw_markdown);
        Ok((rec, raw_markdown, segments))
    }

    /// 原子覆盖某条录音的 `.transcript.md` 逐字稿，并同步刷新 SQLite FTS5 全文索引
    /// （供高精度/云端重新转写使用，不修改笔记正文与版本号）
    pub fn replace_recording_transcript(
        &self,
        note_id: &str,
        recording_id: &str,
        segments: &[TranscriptSegment],
    ) -> Result<(RecordingMeta, String)> {
        let note = self.get_note(note_id)?;
        let rec = if recording_id.trim().is_empty() {
            note.meta.recordings.last().cloned()
        } else {
            note.meta
                .recordings
                .iter()
                .find(|r| r.id == recording_id)
                .cloned()
        }
        .ok_or_else(|| {
            MoteError::Config(format!(
                "笔记 {} 中未找到录音记录 {}",
                note_id, recording_id
            ))
        })?;

        let markdown = format_transcript_markdown(segments);
        let abs_path = self.vault_recording_abs_path(&rec.transcript_rel_path)?;
        if let Some(parent) = abs_path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_atomic(&abs_path, markdown.as_bytes())?;

        // 同步刷新该笔记的 SQLite FTS5 索引（保留原笔记正文与 Frontmatter）
        let serialized = serialize_note_file(&note.meta, &note.body)?;
        let hash = sha256_hex(&serialized);
        let transcript_text = self.collect_note_transcript_text(&note.meta);
        self.index.upsert_note_with_transcript(
            &note.meta,
            &note.body,
            &transcript_text,
            &hash,
            false,
            self.embedder.as_ref(),
        )?;

        Ok((rec, markdown))
    }

    /// 记录某条录音最近一次整理纪要时使用的模板 ID
    pub fn update_recording_template(
        &self,
        note_id: &str,
        recording_id: &str,
        template_id: &str,
    ) -> Result<Note> {
        validate_note_id(note_id)?;
        let _note_guard = self.lock_note(note_id);
        let mut note = self.get_note(note_id)?;
        let rec = note
            .meta
            .recordings
            .iter_mut()
            .find(|r| r.id == recording_id)
            .ok_or_else(|| {
                MoteError::Config(format!(
                    "笔记 {} 中未找到录音记录 {}",
                    note_id, recording_id
                ))
            })?;
        rec.template_id = Some(template_id.trim().to_string());
        note.meta.updated_at = Local::now();
        note.meta.version += 1;
        self.persist_active_note(&note)?;
        Ok(note)
    }

    /// 删除笔记关联的一条录音（先原子更新 Frontmatter 与索引，成功后才清理磁盘音频与逐字稿，防止半失败数据丢失）
    pub fn delete_recording(&self, note_id: &str, recording_id: &str) -> Result<Note> {
        validate_note_id(note_id)?;
        let _note_guard = self.lock_note(note_id);
        let mut note = self.get_note(note_id)?;
        let Some(pos) = note
            .meta
            .recordings
            .iter()
            .position(|r| r.id == recording_id)
        else {
            return Err(MoteError::Config(format!(
                "笔记 {} 中未找到录音记录 {}",
                note_id, recording_id
            )));
        };

        let removed = note.meta.recordings.remove(pos);
        note.meta.has_audio = !note.meta.recordings.is_empty();
        note.meta.updated_at = Local::now();
        note.meta.version += 1;
        self.persist_active_note(&note)?;

        // Frontmatter 与索引均安全落盘后，再清理对应磁盘音频与逐字稿文件
        for rel in [&removed.audio_rel_path, &removed.transcript_rel_path] {
            if let Ok(abs) = self.vault_recording_abs_path(rel) {
                if abs.exists() {
                    let _ = fs::remove_file(&abs);
                }
            }
        }

        // 若该笔记的录音目录已空，顺手清理空目录
        let rec_dir = self.note_recordings_dir(note_id);
        if rec_dir.exists() {
            if let Ok(mut entries) = fs::read_dir(&rec_dir) {
                if entries.next().is_none() {
                    let _ = fs::remove_dir(&rec_dir);
                }
            }
        }

        Ok(note)
    }

    /// 从磁盘 Markdown 真相源完整重建 SQLite 索引（索引损坏/外部同步后一键修复）
    pub fn reindex(&self) -> Result<usize> {
        self.reindex_with_progress(|_, _| {})
    }

    /// 带实时进度回调的批量重索引（向后兼容接口，内部委托给 `reindex_with_progress_cancellable`）
    pub fn reindex_with_progress<F>(&self, on_progress: F) -> Result<usize>
    where
        F: FnMut(usize, usize),
    {
        let cancel = AtomicBool::new(false);
        self.reindex_with_progress_cancellable(&cancel, on_progress)
    }

    /// 可取消、容错、多核并行且原子替换的高速重建索引：
    /// - 单文件损坏/非 UTF-8 仅 `eprintln!` 记录警告并跳过，绝不中断清库；
    /// - 事务外多核并行单次读盘 + 解析 + SHA-256 + FTS5 预分词 + 向量计算，每批检查 `cancel` 令牌；
    /// - 若中途取消，此前尚未触碰 SQLite，旧索引 100% 完整保留；
    /// - 全部就绪后通过单一 `BEGIN IMMEDIATE ... COMMIT` 原子替换整库并热填充 `VectorMatrixCache`。
    pub fn reindex_with_progress_cancellable<F>(
        &self,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Result<usize>
    where
        F: FnMut(usize, usize),
    {
        let mut files: Vec<(PathBuf, String, bool)> = Vec::new();
        for (dir, in_trash) in [(self.notes_dir(), false), (self.trash_dir(), true)] {
            if !dir.exists() {
                continue;
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("md") {
                    continue;
                }
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with('.') {
                        continue;
                    }
                }
                if let Some(stem) = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string())
                {
                    files.push((path, stem, in_trash));
                }
            }
        }

        if cancel.load(Ordering::Relaxed) {
            return Err(MoteError::Cancelled("reindex cancelled".to_string()));
        }

        let total = files.len();
        if total == 0 {
            self.index.replace_all_pretokenized(&[], self.embedder.model_id())?;
            on_progress(0, 0);
            return Ok(0);
        }

        struct PreparedNote {
            note: Note,
            transcript_text: String,
            content_hash: String,
            in_trash: bool,
            embedding: Option<Vec<f32>>,
            embed_text: String,
            title_tok: String,
            summary_tok: String,
            topics_tok: String,
            tags_tok: String,
            body_tok: String,
        }

        const BATCH_SIZE: usize = 512;
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 8))
            .unwrap_or(4);
        // 轻量词项向量器可无锁多核并行计算；ONNX/远端模型走 try_embed_documents_batch 充分利用批推理
        let parallel_embed_in_worker =
            !self.embedder.is_remote() && !self.embedder.is_dense_semantic();
        let root_ref = self.root.as_path();
        let embedder_ref = self.embedder.as_ref();

        let mut all_prepared: Vec<PreparedNote> = Vec::with_capacity(total);
        let mut scanned = 0usize;

        for chunk in files.chunks(BATCH_SIZE) {
            if cancel.load(Ordering::Relaxed) {
                return Err(MoteError::Cancelled("reindex cancelled".to_string()));
            }

            let sub_size = (chunk.len() + workers - 1) / workers;
            let mut batch_prepared: Vec<PreparedNote> = if chunk.len() >= 16 && workers > 1 {
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for sub in chunk.chunks(sub_size) {
                        handles.push(scope.spawn(move || {
                            let mut out = Vec::with_capacity(sub.len());
                            for (path, stem, in_trash) in sub {
                                if cancel.load(Ordering::Relaxed) {
                                    break;
                                }
                                let raw = match fs::read_to_string(path) {
                                    Ok(s) => s,
                                    Err(err) => {
                                        eprintln!(
                                            "[mote-reindex] skip unreadable file {:?}: {}",
                                            path, err
                                        );
                                        continue;
                                    }
                                };
                                let content_hash = sha256_hex(&raw);
                                let note = match Self::parse_note_from_raw(path, stem, &raw) {
                                    Ok(n) => n,
                                    Err(err) => {
                                        eprintln!(
                                            "[mote-reindex] skip malformed note {:?}: {}",
                                            path, err
                                        );
                                        continue;
                                    }
                                };
                                let transcript_text =
                                    Self::collect_note_transcript_text_at(root_ref, &note.meta);
                                if *in_trash {
                                    out.push(PreparedNote {
                                        note,
                                        transcript_text,
                                        content_hash,
                                        in_trash: true,
                                        embedding: None,
                                        embed_text: String::new(),
                                        title_tok: String::new(),
                                        summary_tok: String::new(),
                                        topics_tok: String::new(),
                                        tags_tok: String::new(),
                                        body_tok: String::new(),
                                    });
                                } else {
                                    let title_tok = tokenize_for_index(&note.meta.title);
                                    let summary_tok = tokenize_for_index(&note.meta.summary);
                                    let topics_tok =
                                        tokenize_for_index(&note.meta.topics.join(" "));
                                    let tags_tok =
                                        tokenize_for_index(&note.meta.tags.join(" "));
                                    let body_tok = if transcript_text.trim().is_empty() {
                                        tokenize_for_index(&note.body)
                                    } else {
                                        let combined =
                                            format!("{}\n{}", note.body, transcript_text);
                                        tokenize_for_index(&combined)
                                    };
                                    let embed_text = build_embed_text(
                                        &note.meta,
                                        &note.body,
                                        &transcript_text,
                                    );
                                    let embedding = if parallel_embed_in_worker {
                                        embedder_ref.try_embed_document(&embed_text)
                                    } else {
                                        None
                                    };
                                    out.push(PreparedNote {
                                        note,
                                        transcript_text,
                                        content_hash,
                                        in_trash: false,
                                        embedding,
                                        embed_text: if parallel_embed_in_worker {
                                            String::new()
                                        } else {
                                            embed_text
                                        },
                                        title_tok,
                                        summary_tok,
                                        topics_tok,
                                        tags_tok,
                                        body_tok,
                                    });
                                }
                            }
                            out
                        }));
                    }
                    let mut combined = Vec::with_capacity(chunk.len());
                    for h in handles {
                        if let Ok(part) = h.join() {
                            combined.extend(part);
                        }
                    }
                    combined
                })
            } else {
                let mut out = Vec::with_capacity(chunk.len());
                for (path, stem, in_trash) in chunk {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let raw = match fs::read_to_string(path) {
                        Ok(s) => s,
                        Err(err) => {
                            eprintln!("[mote-reindex] skip unreadable file {:?}: {}", path, err);
                            continue;
                        }
                    };
                    let content_hash = sha256_hex(&raw);
                    let note = match Self::parse_note_from_raw(path, stem, &raw) {
                        Ok(n) => n,
                        Err(err) => {
                            eprintln!("[mote-reindex] skip malformed note {:?}: {}", path, err);
                            continue;
                        }
                    };
                    let transcript_text = self.collect_note_transcript_text(&note.meta);
                    if *in_trash {
                        out.push(PreparedNote {
                            note,
                            transcript_text,
                            content_hash,
                            in_trash: true,
                            embedding: None,
                            embed_text: String::new(),
                            title_tok: String::new(),
                            summary_tok: String::new(),
                            topics_tok: String::new(),
                            tags_tok: String::new(),
                            body_tok: String::new(),
                        });
                    } else {
                        let title_tok = tokenize_for_index(&note.meta.title);
                        let summary_tok = tokenize_for_index(&note.meta.summary);
                        let topics_tok = tokenize_for_index(&note.meta.topics.join(" "));
                        let tags_tok = tokenize_for_index(&note.meta.tags.join(" "));
                        let body_tok = if transcript_text.trim().is_empty() {
                            tokenize_for_index(&note.body)
                        } else {
                            tokenize_for_index(&format!("{}\n{}", note.body, transcript_text))
                        };
                        let embed_text =
                            build_embed_text(&note.meta, &note.body, &transcript_text);
                        let embedding = if parallel_embed_in_worker {
                            self.embedder.try_embed_document(&embed_text)
                        } else {
                            None
                        };
                        out.push(PreparedNote {
                            note,
                            transcript_text,
                            content_hash,
                            in_trash: false,
                            embedding,
                            embed_text: if parallel_embed_in_worker {
                                String::new()
                            } else {
                                embed_text
                            },
                            title_tok,
                            summary_tok,
                            topics_tok,
                            tags_tok,
                            body_tok,
                        });
                    }
                }
                out
            };

            if cancel.load(Ordering::Relaxed) {
                return Err(MoteError::Cancelled("reindex cancelled".to_string()));
            }

            if !parallel_embed_in_worker {
                let mut active_indices = Vec::new();
                let mut embed_texts = Vec::new();
                for (i, item) in batch_prepared.iter().enumerate() {
                    if !item.in_trash {
                        active_indices.push(i);
                        embed_texts.push(item.embed_text.clone());
                    }
                }
                if !embed_texts.is_empty() {
                    let batch_vecs = self.embedder.try_embed_documents_batch(&embed_texts);
                    for (pos, vec_opt) in active_indices.into_iter().zip(batch_vecs.into_iter()) {
                        batch_prepared[pos].embedding = vec_opt;
                        batch_prepared[pos].embed_text.clear();
                    }
                }
            }

            all_prepared.extend(batch_prepared);
            scanned += chunk.len();
            // 准备阶段上报至最多 total - 1，保证最终原子提交后再发出 (indexed, total)
            let reported = if scanned < total {
                scanned
            } else {
                total.saturating_sub(1)
            };
            on_progress(reported, total);
        }

        if cancel.load(Ordering::Relaxed) {
            return Err(MoteError::Cancelled("reindex cancelled".to_string()));
        }

        let batch_items: Vec<PreTokenizedBatchItem<'_>> = all_prepared
            .iter()
            .map(|p| PreTokenizedBatchItem {
                meta: &p.note.meta,
                body: &p.note.body,
                transcript_text: p.transcript_text.as_str(),
                content_hash: p.content_hash.as_str(),
                in_trash: p.in_trash,
                embedding: p.embedding.as_deref(),
                title_tok: p.title_tok.clone(),
                summary_tok: p.summary_tok.clone(),
                topics_tok: p.topics_tok.clone(),
                tags_tok: p.tags_tok.clone(),
                body_tok: p.body_tok.clone(),
            })
            .collect();

        self.index
            .replace_all_pretokenized(&batch_items, self.embedder.model_id())?;
        let indexed = all_prepared.len();
        // 先按借用逆序释放全量重建索引的并行预处理大缓冲，再归还空闲堆内存页给 OS 内核
        drop(batch_items);
        drop(all_prepared);
        drop(files);
        crate::storage::release_unused_heap_memory();
        on_progress(indexed, total);
        Ok(indexed)
    }

    /// 增量检查单个文件（供 File Watcher 调用：按内容 Hash 去重避免循环索引；跨目录删除事件安全防护）
    pub fn sync_file_if_changed(&self, path: &Path) -> Result<bool> {
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            return Ok(false);
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            return Ok(false);
        };
        if validate_note_id(stem).is_err() {
            return Ok(false);
        }
        let in_trash =
            path.starts_with(self.trash_dir()) || path.starts_with(&self.trash_dir_canon);
        if !path.exists() {
            // 跨目录防误删：trash_note / restore_note 会把笔记移到对端目录并删除旧路径，
            // 若对端目录存在同名文件，绝不可 remove_note 把刚软删或刚恢复的笔记从索引抹除！
            let counterpart = if in_trash {
                self.note_path(stem)
            } else {
                self.trash_path(stem)
            };
            if counterpart.exists() {
                return Ok(false);
            }
            self.index.remove_note(stem)?;
            return Ok(true);
        }
        let raw = fs::read_to_string(path)?;
        let hash = sha256_hex(&raw);
        if self.index.get_content_hash(stem)?.as_deref() == Some(hash.as_str()) {
            return Ok(false);
        }
        let note = Self::parse_note_from_raw(path, stem, &raw)?;
        let transcript_text = self.collect_note_transcript_text(&note.meta);
        self.index.upsert_note_with_transcript(
            &note.meta,
            &note.body,
            &transcript_text,
            &hash,
            in_trash,
            self.embedder.as_ref(),
        )?;
        Ok(true)
    }

    /// 孤儿附件垃圾回收（`mote gc`）：仅清理既不在活跃笔记也不在回收站笔记中引用的附件
    pub fn gc_assets(&self, dry_run: bool) -> Result<GcReport> {
        let mut referenced: HashSet<String> = HashSet::new();
        for dir in [self.notes_dir(), self.trash_dir()] {
            if !dir.exists() {
                continue;
            }
            for entry in fs::read_dir(&dir)? {
                let path = entry?.path();
                if path.extension().and_then(|e| e.to_str()) == Some("md") {
                    if let Ok(raw) = fs::read_to_string(&path) {
                        for r in extract_referenced_assets(&raw) {
                            referenced.insert(r);
                        }
                    }
                }
            }
        }

        let mut removed_files = Vec::new();
        let mut removed_dirs = Vec::new();
        let mut freed_bytes = 0u64;

        let assets_root = self.assets_dir();
        if assets_root.exists() {
            for entry in WalkDir::new(&assets_root).min_depth(1) {
                let entry = match entry {
                    Ok(e) => e,
                    Err(_) => continue,
                };
                if entry.file_type().is_file() {
                    let rel = entry
                        .path()
                        .strip_prefix(&self.root)
                        .unwrap_or(entry.path())
                        .to_string_lossy()
                        .replace('\\', "/");
                    if !referenced.contains(&rel) {
                        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                        freed_bytes += size;
                        removed_files.push(entry.path().to_path_buf());
                        if !dry_run {
                            let _ = fs::remove_file(entry.path());
                        }
                    }
                }
            }

            // 清理空附件子目录
            for entry in fs::read_dir(&assets_root)? {
                let path = entry?.path();
                if path.is_dir() {
                    let is_empty = fs::read_dir(&path)?.next().is_none();
                    if is_empty {
                        removed_dirs.push(path.clone());
                        if !dry_run {
                            let _ = fs::remove_dir(&path);
                        }
                    }
                }
            }
        }

        Ok(GcReport {
            removed_files,
            removed_dirs,
            freed_bytes,
        })
    }

    /// 批量导入散落的旧 `.md` 文件目录：采用批处理管线（`write_atomic_fast` + `sync_dir` + 预分词批量入库），
    /// 彻底消除逐篇 fsync / 重复读 taxonomy / 逐篇重建质心带来的数十倍开销。
    pub fn import_markdown_dir(&self, source_dir: &Path) -> Result<ImportReport> {
        let mut md_paths: Vec<PathBuf> = Vec::new();
        for entry in WalkDir::new(source_dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if entry.file_type().is_file()
                && path.extension().and_then(|e| e.to_str()) == Some("md")
            {
                md_paths.push(path.to_path_buf());
            }
        }

        let mut imported = 0usize;
        let mut skipped = 0usize;
        let mut created_ids = Vec::with_capacity(md_paths.len());
        if md_paths.is_empty() {
            return Ok(ImportReport {
                imported,
                skipped,
                created_ids,
            });
        }

        let taxonomy = self.load_taxonomy_cached()?;
        let mut used_ids: HashSet<String> = HashSet::with_capacity(md_paths.len());

        struct ImportPrepared {
            meta: NoteMeta,
            body: String,
            hash: String,
            embedding: Option<Vec<f32>>,
            title_tok: String,
            summary_tok: String,
            topics_tok: String,
            tags_tok: String,
            body_tok: String,
        }

        const IMPORT_BATCH: usize = 256;
        for chunk in md_paths.chunks(IMPORT_BATCH) {
            let mut raw_entries: Vec<(NoteMeta, String, String)> = Vec::with_capacity(chunk.len());
            let mut embed_texts: Vec<String> = Vec::with_capacity(chunk.len());

            for path in chunk {
                let raw = match fs::read_to_string(path) {
                    Ok(r) => r,
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                };
                if raw.trim().is_empty() {
                    skipped += 1;
                    continue;
                }

                let (parsed_meta, body) = parse_note_file(&raw).unwrap_or((None, raw));
                let fallback_title = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string());

                let (title_opt, topics_opt, tags_opt, summary_opt) = if let Some(m) = parsed_meta {
                    (
                        if m.title.is_empty() {
                            fallback_title
                        } else {
                            Some(m.title)
                        },
                        if m.topics.is_empty() {
                            None
                        } else {
                            Some(m.topics)
                        },
                        if m.tags.is_empty() {
                            None
                        } else {
                            Some(m.tags)
                        },
                        if m.summary.is_empty() {
                            None
                        } else {
                            Some(m.summary)
                        },
                    )
                } else {
                    (fallback_title, None, None, None)
                };

                let now = Local::now();
                let mut id = generate_note_id(now);
                while used_ids.contains(&id)
                    || self.note_path(&id).exists()
                    || self.trash_path(&id).exists()
                {
                    id = generate_note_id(now);
                }
                used_ids.insert(id.clone());

                let analysis = analyze_body(&body);
                let (title, title_source) = match title_opt.as_deref().map(str::trim) {
                    Some(t) if !t.is_empty() => (t.to_string(), TitleSource::User),
                    _ => (analysis.auto_title.clone(), TitleSource::Auto),
                };

                let mut tag_set: BTreeSet<String> = analysis.inline_tags.iter().cloned().collect();
                if let Some(extra_tags) = tags_opt {
                    for t in extra_tags {
                        let trimmed = t.trim();
                        if !trimmed.is_empty() {
                            tag_set.insert(trimmed.to_string());
                        }
                    }
                }
                let tags: Vec<String> = tag_set.into_iter().collect();

                let summary = match summary_opt.as_deref().map(str::trim) {
                    Some(s) if !s.is_empty() => s.to_string(),
                    _ => analysis.auto_summary.clone(),
                };

                let topics = match topics_opt {
                    Some(ts) if !ts.is_empty() => normalize_topics(&ts, &taxonomy),
                    _ => Vec::new(),
                };

                let meta = NoteMeta {
                    id: id.clone(),
                    title,
                    title_source,
                    created_at: now,
                    updated_at: now,
                    deleted_at: None,
                    version: 1,
                    topics,
                    topics_locked: false,
                    tags,
                    summary,
                    has_image: analysis.has_image,
                    has_code: analysis.has_code,
                    has_todo: analysis.has_todo,
                    has_link: analysis.has_link,
                    has_audio: false,
                    recordings: Vec::new(),
                };

                let embed_text = build_embed_text(&meta, &body, "");
                embed_texts.push(embed_text);
                raw_entries.push((meta, body, id));
            }

            if raw_entries.is_empty() {
                continue;
            }

            let batch_vecs = self.embedder.try_embed_documents_batch(&embed_texts);
            let mut prepared: Vec<ImportPrepared> = Vec::with_capacity(raw_entries.len());

            for ((mut meta, body, id), vec_opt) in raw_entries.into_iter().zip(batch_vecs.into_iter()) {
                if meta.topics.is_empty() {
                    let analysis = analyze_body(&body);
                    meta.topics = self.infer_topics_fast(
                        &meta.title,
                        &body,
                        &analysis,
                        &taxonomy,
                        &[],
                        vec_opt.as_deref(),
                    );
                }
                let dest_path = self.note_path(&id);
                let serialized = serialize_note_file(&meta, &body)?;
                let hash = sha256_hex(&serialized);
                write_atomic_fast(&dest_path, serialized.as_bytes())?;
                self.register_suppressed_hash(&dest_path, &hash);

                let title_tok = tokenize_for_index(&meta.title);
                let summary_tok = tokenize_for_index(&meta.summary);
                let topics_tok = tokenize_for_index(&meta.topics.join(" "));
                let tags_tok = tokenize_for_index(&meta.tags.join(" "));
                let body_tok = tokenize_for_index(&body);

                created_ids.push(id);
                imported += 1;
                prepared.push(ImportPrepared {
                    meta,
                    body,
                    hash,
                    embedding: vec_opt,
                    title_tok,
                    summary_tok,
                    topics_tok,
                    tags_tok,
                    body_tok,
                });
            }

            sync_dir(&self.notes_dir());
            let batch_items: Vec<PreTokenizedBatchItem<'_>> = prepared
                .iter()
                .map(|p| PreTokenizedBatchItem {
                    meta: &p.meta,
                    body: &p.body,
                    transcript_text: "",
                    content_hash: p.hash.as_str(),
                    in_trash: false,
                    embedding: p.embedding.as_deref(),
                    title_tok: p.title_tok.clone(),
                    summary_tok: p.summary_tok.clone(),
                    topics_tok: p.topics_tok.clone(),
                    tags_tok: p.tags_tok.clone(),
                    body_tok: p.body_tok.clone(),
                })
                .collect();
            self.index
                .upsert_pretokenized_batch(&batch_items, self.embedder.model_id(), true)?;
        }

        Ok(ImportReport {
            imported,
            skipped,
            created_ids,
        })
    }
}

/// 检测添加 `src -> target` 别名是否会在现有 aliases 映射中构成环
fn creates_alias_cycle(aliases: &BTreeMap<String, String>, src: &str, target: &str) -> bool {
    let mut cur = target;
    let mut steps = 0usize;
    while let Some(next) = aliases.get(cur) {
        if next == src {
            return true;
        }
        cur = next.as_str();
        steps += 1;
        if steps > 32 {
            return true;
        }
    }
    false
}

fn extract_local_keywords(title: &str, body: &str, max_tags: usize) -> Vec<String> {
    let stopwords: BTreeSet<&str> = [
        "的", "了", "是", "在", "和", "与", "我", "你", "他", "这", "那", "有", "不", "就", "都",
        "也", "很", "要", "会", "可以", "一个", "我们", "进行", "使用", "通过", "支持", "实现",
        "the", "and", "for", "with", "that", "this", "from", "are", "was", "have", "not", "but",
    ]
    .into_iter()
    .collect();

    // 剥离非语义标记（图片/时间戳/HTML 注释/URL/日期编号），避免分词出伪主题
    let clean_body = strip_non_semantic_markup(body);
    let clean_title = if is_placeholder_topic(title) {
        String::new()
    } else {
        strip_non_semantic_markup(title)
    };
    let combined = format!("{}\n{}", clean_title, clean_body);
    let mut freq: BTreeMap<String, usize> = BTreeMap::new();
    for tok in tokenize_vec(&combined, false) {
        if !is_meaningful_topic_token(&tok)
            || stopwords.contains(tok.as_str())
            || is_placeholder_topic(&tok)
        {
            continue;
        }
        *freq.entry(tok).or_insert(0) += 1;
    }

    let mut ranked: Vec<(String, usize)> = freq.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().take(max_tags).map(|(k, _)| k).collect()
}

fn build_local_ask_summary(question: &str, hits: &[SearchHit], llm_failed: bool) -> String {
    let mut lines = Vec::new();
    if llm_failed {
        lines.push(format!(
            "远端 LLM 暂时不可用，已自动基于本地混合检索整理出与「{}」最相关的 {} 篇笔记：",
            question,
            hits.len()
        ));
    } else {
        lines.push(format!(
            "围绕「{}」，共检索到 {} 篇高相关笔记（未配置 LLM，展示结构化原文摘录）：",
            question,
            hits.len()
        ));
    }
    lines.push(String::new());

    for (idx, hit) in hits.iter().enumerate() {
        let num = idx + 1;
        let topics = if hit.note.topics.is_empty() {
            String::new()
        } else {
            format!("（主题：{}）", hit.note.topics.join("、"))
        };
        let snippet_clean = truncate_chars(
            hit.snippet.replace('\n', " ").trim(),
            160,
        );
        lines.push(format!(
            "- [{}] **{}**{}：{}",
            num, hit.note.title, topics, snippet_clean
        ));
    }

    lines.join("\n")
}
