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
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::config::GlobalConfig;
use crate::embedder::{cosine_similarity, dot_product, l2_normalize, Embedder, LocalLexicalEmbedder};
use crate::error::{MoteError, Result};
use crate::frontmatter::{
    fallback_meta_from_raw, generate_note_id, parse_note_file, serialize_note_file,
    validate_note_id,
};
use crate::import::{
    extract_dir_clues, extract_file_timestamps, rewrite_embedded_assets, scan_source_dir,
};
use crate::index::{
    build_embed_text, new_shared_vector_cache, AuditNoteRow, IndexDb, NoteTopicBatchUpdate,
    PreTokenizedBatchItem, SharedVectorCache,
};
use crate::llm::{
    AuditLlmReviewItem, CandidateStreamContext, ClassificationPromptPolicy, LlmClient,
};
use crate::local_asr::{format_transcript_markdown, parse_transcript_markdown};
use crate::local_embed::LocalModelManager;
use crate::model::{
    effective_topic_source, ApplyAuditNoteChange, ApplyAuditResult, AskCitation, AskNotesResponse,
    AuditChangeKind, ClassificationAuditProgress, ClassificationAuditReport,
    ClassificationAuditSummary, ClassificationRules, CreateNoteInput, GcReport, ImportOptions,
    ImportReport, ListNotesFilter, MarkStreamSourceResult, Note, NoteClassificationChange,
    NoteKind, NoteMeta, NoteSummary, OrganizeNoteInput, RecordingMeta, RelatedNote,
    RelatedNotesResult, SavedAttachment, SearchHit, SearchMode, SearchQuery, StreamCard,
    StreamExplorerData, StreamMergeProposal, StreamPage, StreamQuery, TaxonomyOverview,
    TaxonomyStore, TimelineMonth, TitleSource, TopicCorrection, TopicKeywordRule, TopicSource,
    TranscriptSegment, UndoAuditResult,
};
use crate::organize::{
    analyze_body, apply_keyword_rules, canonical_topic_key, contains_term_smart,
    extract_stream_core_entity, infer_note_kind, infer_topics_with_cached_vectors_v2,
    is_generic_topic_name, is_meaningful_topic_token, is_offline_compound_topic_name,
    is_placeholder_topic, is_short_casual_note, load_taxonomy_store, normalize_topics,
    record_user_correction, record_user_correction_with_removed, resolve_topic_alias,
    save_taxonomy_store, strip_leading_sort_prefix, strip_non_semantic_markup, truncate_chars,
    BodyAnalysis,
};
use crate::query_parser::{parse_natural_query as parse_natural_query_core, ParsedNaturalQuery};
use crate::storage::{
    extract_referenced_assets, save_conflict_copy, sha256_hex, sync_dir, write_atomic,
    write_atomic_fast,
};
use crate::tokenizer::{tokenize_for_index, tokenize_vec};
use crate::watcher::SUPPRESSED_DELETED_SENTINEL;

/// 进程级 64 桶分段笔记写锁：
/// - 保护同一进程内不同线程/多个 Vault 实例对同一篇笔记的读-改-写闭环，杜绝乐观锁 TOCTOU 失效与并发覆盖用户编辑；
/// - 固定 64 桶零内存泄漏，双笔记操作按桶序加锁彻底避免死锁。
const NOTE_LOCK_STRIPES: usize = 64;
static NOTE_WRITE_LOCKS: OnceLock<Vec<Mutex<()>>> = OnceLock::new();

/// 进程级 16 桶分段 `taxonomy.json` 写锁：
/// - 保护同一进程内多个独立 `Vault` 实例并发修改 `taxonomy.json`（纠偏/负样本/关键词规则/别名/流说明），
///   彻底杜绝 Read-Modify-Write 丢失更新；
/// - 严格遵循锁序约束：若与 `NOTE_WRITE_LOCKS` 同持，永远先锁 note 再锁 taxonomy，绝不反序嵌套。
const TAXONOMY_LOCK_STRIPES: usize = 16;
static TAXONOMY_WRITE_LOCKS: OnceLock<Vec<Mutex<()>>> = OnceLock::new();

fn note_write_locks() -> &'static [Mutex<()>] {
    NOTE_WRITE_LOCKS.get_or_init(|| (0..NOTE_LOCK_STRIPES).map(|_| Mutex::new(())).collect())
}

fn taxonomy_write_locks() -> &'static [Mutex<()>] {
    TAXONOMY_WRITE_LOCKS
        .get_or_init(|| (0..TAXONOMY_LOCK_STRIPES).map(|_| Mutex::new(())).collect())
}

fn note_lock_bucket(canon_root: &Path, note_id: &str) -> usize {
    let mut h = DefaultHasher::new();
    canon_root.hash(&mut h);
    note_id.hash(&mut h);
    (h.finish() as usize) % NOTE_LOCK_STRIPES
}

fn taxonomy_lock_bucket(canon_root: &Path) -> usize {
    let mut h = DefaultHasher::new();
    canon_root.hash(&mut h);
    (h.finish() as usize) % TAXONOMY_LOCK_STRIPES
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
    vecs: Arc<Vec<(Vec<String>, Vec<String>, Vec<f32>)>>,
}

struct StreamVecsCacheEntry {
    model_id: String,
    keys: Vec<String>,
    vecs: Arc<Vec<(String, Vec<f32>)>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuditUndoEntry {
    note_id: String,
    old_topics: Vec<String>,
    applied_topics: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    old_topic_sources: BTreeMap<String, TopicSource>,
    #[serde(default)]
    old_topics_locked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuditUndoSnapshot {
    audit_id: String,
    applied_at: DateTime<Local>,
    entries: Vec<AuditUndoEntry>,
    /// 合并/规范化前的别名表快照，用于一键完整撤销
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_aliases: Option<BTreeMap<String, String>>,
    /// 合并/规范化前的流说明快照
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_stream_descriptions: Option<BTreeMap<String, String>>,
    /// 合并/规范化前的关键词规则快照
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_keyword_rules: Option<Vec<TopicKeywordRule>>,
    /// 合并/规范化前的置顶流列表快照，用于撤销时同步恢复 `GlobalConfig.pinned_streams`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_pinned_streams: Option<Vec<String>>,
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
    auto_organize_enabled: bool,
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
            auto_organize_enabled: true,
            suppressed_watcher_hashes: None,
            taxonomy_cache: Mutex::new(None),
            corr_vecs_cache: Mutex::new(None),
            stream_vecs_cache: Mutex::new(None),
        })
    }

    pub fn open_with_config(cfg: &GlobalConfig) -> Result<Self> {
        let manager = LocalModelManager::from_config(cfg);
        let embedder = manager.build_shared_embedder(cfg);
        let mut vault = Self::open_with_shared_embedder(
            &cfg.vault_path,
            embedder,
            cfg.active_topic_days.max(1),
            cfg.pinned_streams.clone(),
        )?;
        vault.auto_organize_enabled = cfg.auto_organize_enabled;
        Ok(vault)
    }

    pub fn set_auto_organize_enabled(&mut self, enabled: bool) {
        self.auto_organize_enabled = enabled;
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

    fn lock_taxonomy(&self) -> MutexGuard<'static, ()> {
        let idx = taxonomy_lock_bucket(&self.canon_root);
        taxonomy_write_locks()[idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// 进程级串行读-改-写 `taxonomy.json`：防止多 Vault 实例并发写入导致丢更新
    fn update_taxonomy<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut TaxonomyStore) -> Result<(bool, R)>,
    {
        let _guard = self.lock_taxonomy();
        let mut store = self.load_taxonomy_cached()?;
        let (dirty, res) = f(&mut store)?;
        if dirty {
            self.save_taxonomy_cached(&store)?;
        }
        Ok(res)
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
            return infer_topics_with_cached_vectors_v2(
                title,
                body,
                analysis,
                taxonomy,
                self.embedder.is_dense_semantic(),
                self.embedder.topic_infer_threshold(),
                None,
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
        let calibration = self
            .index
            .estimate_similarity_calibration(self.embedder.as_ref());

        let taxonomy_gen = self
            .taxonomy_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|e| e.gen)
            .unwrap_or(0);
        let model_id = self.embedder.model_id();

        // 零重复 SHA-256 与向量深拷贝：当 taxonomy.json 代次与 model_id 未变时直接复用 Arc 纠偏向量缓存（含正/负流）
        let correction_vecs_arc: Arc<Vec<(Vec<String>, Vec<String>, Vec<f32>)>> = {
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
                            corr_map.get(&key).map(|v| {
                                (c.topics.clone(), c.removed_topics.clone(), v.clone())
                            })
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

        infer_topics_with_cached_vectors_v2(
            title,
            body,
            analysis,
            taxonomy,
            self.embedder.is_dense_semantic(),
            self.embedder.topic_infer_threshold(),
            Some(calibration.assign_threshold),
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

    /// 统一的本地单流推断（严格单流上限 1 + 确定性关键词规则 + 笔记级负样本过滤）
    #[allow(clippy::too_many_arguments)]
    fn infer_single_topic_local(
        &self,
        note_id: Option<&str>,
        title: &str,
        body: &str,
        transcript: &str,
        analysis: &BodyAnalysis,
        taxonomy: &TaxonomyStore,
        extra_streams: &[String],
        note_vec: Option<&[f32]>,
    ) -> Vec<String> {
        let lower = format!("{}\n{}\n{}", title, body, transcript).to_lowercase();
        let (kw_inc, kw_exc) = apply_keyword_rules(&lower, &taxonomy.keyword_rules, 1);

        let mut forbidden: HashSet<String> = note_id
            .and_then(|id| taxonomy.note_rejected_topics.get(id))
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        for ex in kw_exc {
            forbidden.insert(ex);
        }

        // 1. 确定性关键词 Include 规则优先（排除负样本与 Exclude）
        for raw_k in kw_inc {
            let norm_k = resolve_topic_alias(&raw_k, taxonomy).to_string();
            if !norm_k.is_empty() && !forbidden.contains(&norm_k) {
                return vec![norm_k];
            }
        }

        // 2. 本地向量/纠偏原型推断，过滤负样本后严格截断为单流
        let mut inferred = self.infer_topics_fast(
            title,
            body,
            analysis,
            taxonomy,
            extra_streams,
            note_vec,
        );
        inferred.retain(|t| !forbidden.contains(t));
        inferred.truncate(1);
        inferred
    }

    pub fn taxonomy_path(&self) -> PathBuf {
        self.meta_dir().join("taxonomy.json")
    }

    /// 将自然语言查询拆解为结构化意图（读取去重瀑布流索引，单流收敛）
    pub fn parse_natural_query(&self, raw: &str) -> Result<ParsedNaturalQuery> {
        let known_topics = self.index.list_distinct_topics().unwrap_or_default();
        Ok(parse_natural_query_core(raw, Local::now(), &known_topics))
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
        let taxonomy = self.load_taxonomy_cached()?;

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

        let note_kind = infer_note_kind(&title, &input.body, &analysis, false);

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

        let (topics, topics_locked, topic_sources) = match input.topics {
            Some(ts) if !ts.is_empty() => {
                // 单流极简原则：每篇笔记最多归属 1 个主瀑布流
                let mut normalized = normalize_topics(&ts, &taxonomy);
                normalized.truncate(1);
                let locked = input.lock_topics && !normalized.is_empty();
                // 仅在新建时正文已有足够实质内容（>= 16 非空白字符）时才记入纠偏样本，
                // 避免在流视图内刚建空白/一句话草稿就挤占污染 200 条纠偏记忆。
                let body_chars = input.body.chars().filter(|c| !c.is_whitespace()).count();
                if locked && body_chars >= 16 {
                    self.update_taxonomy(|tax| {
                        record_user_correction(tax, &id, &title, &input.body, &normalized);
                        Ok((true, ()))
                    })?;
                }
                let src = if locked {
                    TopicSource::Manual
                } else {
                    TopicSource::Ai
                };
                let mut srcs = BTreeMap::new();
                for t in &normalized {
                    srcs.insert(t.clone(), src);
                }
                (normalized, locked, srcs)
            }
            _ if !self.auto_organize_enabled => (Vec::new(), false, BTreeMap::new()),
            _ => {
                let inferred = self.infer_single_topic_local(
                    None,
                    &title,
                    &input.body,
                    "",
                    &analysis,
                    &taxonomy,
                    &[],
                    note_vec.as_deref(),
                );
                let mut srcs = BTreeMap::new();
                for t in &inferred {
                    srcs.insert(t.clone(), TopicSource::Ai);
                }
                (inferred, false, srcs)
            }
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
            topic_sources,
            note_kind,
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

        if self.auto_organize_enabled && !note.meta.topics_locked && note.meta.topics.is_empty() {
            let taxonomy = self.load_taxonomy_cached()?;
            let analysis = analyze_body(&note.body);
            let inferred = self.infer_single_topic_local(
                Some(&note.meta.id),
                &note.meta.title,
                &note.body,
                &transcript_text,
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
                    let latest_tax = self.load_taxonomy_cached()?;
                    let rejected: HashSet<&str> = latest_tax
                        .note_rejected_topics
                        .get(&latest.meta.id)
                        .map(|v| v.iter().map(String::as_str).collect())
                        .unwrap_or_default();
                    let filtered: Vec<String> = inferred
                        .into_iter()
                        .filter(|t| !rejected.contains(t.as_str()))
                        .take(1)
                        .collect();
                    if !filtered.is_empty() {
                        let mut srcs = BTreeMap::new();
                        for t in &filtered {
                            srcs.insert(t.clone(), TopicSource::Ai);
                        }
                        latest.meta.topics = filtered;
                        latest.meta.topic_sources = srcs;
                        latest.meta.version += 1;
                        let serialized = serialize_note_file(&latest.meta, &latest.body)?;
                        let hash = sha256_hex(&serialized);
                        write_atomic(&latest.path, serialized.as_bytes())?;
                        self.register_suppressed_hash(&latest.path, &hash);
                        self.index.update_notes_topics_batch(&[NoteTopicBatchUpdate {
                            id: latest.meta.id.clone(),
                            topics: latest.meta.topics.clone(),
                            topic_sources: latest.meta.topic_sources.clone(),
                            topics_locked: latest.meta.topics_locked,
                            version: latest.meta.version,
                            content_hash: hash,
                        }])?;
                    }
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
                m.note_kind = infer_note_kind(&analysis.auto_title, &body, &analysis, false);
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

        let old_analysis = analyze_body(&note.body);
        let old_inline_tags: HashSet<String> = old_analysis.inline_tags.into_iter().collect();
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
        note.meta.note_kind =
            infer_note_kind(&note.meta.title, &new_body, &analysis, note.meta.has_audio);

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

        let transcript_text = self.collect_note_transcript_text(&note.meta);

        // 若开启自动归类、未锁死且尚无主题，先算 1 次向量一算两用尝试轻量单流归类（尊重规则与负样本）
        let precomputed_vec = if self.auto_organize_enabled
            && !note.meta.topics_locked
            && note.meta.topics.is_empty()
        {
            let taxonomy = self.load_taxonomy_cached()?;
            let embed_text = build_embed_text(&note.meta, &new_body, &transcript_text);
            let vec = if embed_text.trim().is_empty() {
                None
            } else {
                self.embedder.try_embed_document(&embed_text)
            };
            let inferred = self.infer_single_topic_local(
                Some(&note.meta.id),
                &note.meta.title,
                &new_body,
                &transcript_text,
                &analysis,
                &taxonomy,
                &[],
                vec.as_deref(),
            );
            if !inferred.is_empty() {
                let mut srcs = BTreeMap::new();
                for t in &inferred {
                    srcs.insert(t.clone(), TopicSource::Ai);
                }
                note.meta.topics = inferred;
                note.meta.topic_sources = srcs;
            }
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
        let taxonomy = self.load_taxonomy_cached()?;
        let is_ai_source = matches!(input.source, Some(TopicSource::Ai));

        if let Some(new_topics) = input.topics {
            if note.meta.topics_locked && !input.force_override_locked {
                return Err(MoteError::TopicsLocked(id.to_string()));
            }
            let old_topics = note.meta.topics.clone();
            let old_sources = note.meta.topic_sources.clone();
            let old_locked = note.meta.topics_locked;
            // 单流极简原则：每篇笔记最多归属 1 个主瀑布流
            let mut normalized = normalize_topics(&new_topics, &taxonomy);
            normalized.truncate(1);
            note.meta.topics = normalized.clone();
            let removed_topics: Vec<String> = old_topics
                .iter()
                .filter(|t| !normalized.iter().any(|n| n == *t))
                .cloned()
                .collect();

            // 维护按单个标签粒度的来源：
            // - 显式指定 TopicSource::Ai（如 MCP/外部 AI 整理）时，新增流记为 Ai（不伪装为 Manual）；
            // - 人类手动新增或显式确认（lock_topics == Some(true)）记为 Manual；
            // - 未动过的已有标签保留原有来源（不降级）。
            let mut next_sources = BTreeMap::new();
            for t in &normalized {
                let is_newly_added = !old_topics.iter().any(|o| o == t);
                let src = if is_ai_source {
                    if is_newly_added {
                        TopicSource::Ai
                    } else {
                        effective_topic_source(t, &old_sources, old_locked)
                    }
                } else if is_newly_added || input.lock_topics == Some(true) {
                    input.source.unwrap_or(TopicSource::Manual)
                } else {
                    effective_topic_source(t, &old_sources, old_locked)
                };
                next_sources.insert(t.clone(), src);
            }
            note.meta.topic_sources = next_sources;

            if normalized.is_empty() {
                // 删光错分类时自动解锁，绝不把笔记永久锁死为未分类
                note.meta.topics_locked = false;
            } else if !is_ai_source && input.lock_topics == Some(true) {
                note.meta.topics_locked = true;
            } else if let Some(lock) = input.lock_topics {
                note.meta.topics_locked = lock && !is_ai_source;
            }

            // 仅人类操作同步笔记级负样本与纠偏样本（MCP/外部 AI 整理不污染用户负样本与纠偏记忆）
            if !is_ai_source {
                let note_id_owned = note.meta.id.clone();
                let note_title_owned = note.meta.title.clone();
                let note_body_owned = note.body.clone();
                let lock_req = input.lock_topics;
                self.update_taxonomy(|tax| {
                    let mut dirty = false;
                    if !removed_topics.is_empty() {
                        let rej = tax
                            .note_rejected_topics
                            .entry(note_id_owned.clone())
                            .or_default();
                        for r in &removed_topics {
                            if !rej.iter().any(|x| x == r) {
                                rej.push(r.clone());
                                dirty = true;
                            }
                        }
                    }
                    if let Some(rej) = tax.note_rejected_topics.get_mut(&note_id_owned) {
                        let before = rej.len();
                        rej.retain(|r| !normalized.iter().any(|n| n == r));
                        if rej.len() != before {
                            dirty = true;
                        }
                        if rej.is_empty() {
                            tax.note_rejected_topics.remove(&note_id_owned);
                            dirty = true;
                        }
                    }

                    if normalized.is_empty() {
                        if !removed_topics.is_empty() {
                            record_user_correction_with_removed(
                                tax,
                                &note_id_owned,
                                &note_title_owned,
                                &note_body_owned,
                                &[],
                                &removed_topics,
                            );
                            dirty = true;
                        }
                    } else if lock_req == Some(true) {
                        record_user_correction_with_removed(
                            tax,
                            &note_id_owned,
                            &note_title_owned,
                            &note_body_owned,
                            &normalized,
                            &removed_topics,
                        );
                        dirty = true;
                    }
                    Ok((dirty, ()))
                })?;
            }
        } else if let Some(lock) = input.lock_topics {
            note.meta.topics_locked = lock && !is_ai_source && !note.meta.topics.is_empty();
            if note.meta.topics_locked && !note.meta.topics.is_empty() {
                for t in &note.meta.topics {
                    note.meta.topic_sources.insert(t.clone(), TopicSource::Manual);
                }
                let note_id_owned = note.meta.id.clone();
                let note_title_owned = note.meta.title.clone();
                let note_body_owned = note.body.clone();
                let topics_owned = note.meta.topics.clone();
                self.update_taxonomy(|tax| {
                    record_user_correction(
                        tax,
                        &note_id_owned,
                        &note_title_owned,
                        &note_body_owned,
                        &topics_owned,
                    );
                    Ok((true, ()))
                })?;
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

        // 仅修改元数据，正文未变：零重算 Embedding、绝不因偶发失败误删已有向量
        self.persist_active_note_metadata_only(&note)?;
        Ok(note)
    }

    /// AI 智能整理单篇笔记（两阶段「本地语义召回 → 云端 LLM 精准判别」）：
    /// - 严格尊重 `topics_locked: true` 与 `TitleSource::User`，严禁触碰正文；
    /// - 阶段 1 锁外用本地 Embedding 语义召回最相关候选流（附代表标题）+ 最相似正/负纠偏样本 + 录音逐字稿送 LLM，
    ///   且不把粗糙本地预猜喂给 LLM 消除锚定偏置；
    /// - 阶段 2 持 per-note 写锁重读磁盘最新正文：若正文已被并发编辑则放弃写回陈旧分类，合并保留手工 tags，
    ///   并走轻量元数据写盘绝不重算或删除已有正文向量；
    /// - 遵循「克制留白原则」：无 LLM 时绝不用高频分词强造 1 篇垃圾流。
    pub fn ai_organize_note(&self, id: &str, cfg: &GlobalConfig) -> Result<Note> {
        let snapshot = self.get_note(id)?;
        let snapshot_body = snapshot.body.clone();
        let snapshot_transcript = self.collect_note_transcript_text(&snapshot.meta);
        let taxonomy_for_prompt = self.load_taxonomy_cached()?;

        let policy = ClassificationPromptPolicy::from_config(cfg);
        // 单流极简原则：每篇笔记最多归属 1 个主瀑布流
        let max_topics: usize = 1;
        let lower_snapshot = format!(
            "{}\n{}\n{}",
            snapshot.meta.title, snapshot.body, snapshot_transcript
        )
        .to_lowercase();
        let (kw_includes_pre, kw_excludes_pre) =
            apply_keyword_rules(&lower_snapshot, &taxonomy_for_prompt.keyword_rules, max_topics);
        let mut forbidden_topics: Vec<String> = taxonomy_for_prompt
            .note_rejected_topics
            .get(&snapshot.meta.id)
            .cloned()
            .unwrap_or_default();
        for ex in &kw_excludes_pre {
            if !forbidden_topics.contains(ex) {
                forbidden_topics.push(ex.clone());
            }
        }

        // 极短纯文本随手记快速路径（2..=11 有效语义字符、无音频、无逐字稿、无受保护流、无关键词强命中）：
        // 统一复用 `organize::is_short_casual_note` 口径；跳过云端 LLM 与本地向量推理，
        // 零延迟零 Token 归入「随手记」（来源记为 Ai，用户扩写 ≥ 12 字后自动升级云端精准归类）。
        let snapshot_has_protected = snapshot.meta.topics_locked
            || snapshot.meta.topics.iter().any(|t| {
                matches!(
                    effective_topic_source(t, &snapshot.meta.topic_sources, snapshot.meta.topics_locked),
                    TopicSource::Manual | TopicSource::Imported
                )
            });
        let fast_quick_note = !snapshot.meta.has_audio
            && snapshot.meta.recordings.is_empty()
            && snapshot_transcript.trim().is_empty()
            && !snapshot_has_protected
            && kw_includes_pre.is_empty()
            && cfg.short_note_fallback_mode != "uncategorized"
            && !forbidden_topics.iter().any(|f| f == "随手记")
            && is_short_casual_note(&snapshot.meta.title, &snapshot.body);

        // 阶段 1：外部网络推理（耗时操作，不持锁，绝不直接拿旧快照落盘）
        let llm_suggestion = if fast_quick_note {
            None
        } else if let Some(client) = LlmClient::from_config(cfg) {
            let overview = self.list_taxonomy()?;
            let note_vec = self
                .index
                .load_note_vector(&snapshot.meta.id, self.embedder.model_id())
                .or_else(|| {
                    let embed_text =
                        build_embed_text(&snapshot.meta, &snapshot.body, &snapshot_transcript);
                    if embed_text.trim().is_empty() {
                        None
                    } else {
                        self.embedder.try_embed_document(&embed_text)
                    }
                });

            let candidate_streams = self.recall_candidate_streams_for_llm(
                &overview,
                &cfg.pinned_streams,
                &taxonomy_for_prompt.stream_descriptions,
                note_vec.as_deref(),
                &snapshot.meta.title,
                &snapshot.body,
            );
            let relevant_corrections = self.recall_relevant_corrections(
                &taxonomy_for_prompt.corrections,
                note_vec.as_deref(),
                6,
            );

            Some(client.organize_note_with_recalled_context(
                &snapshot,
                &snapshot_transcript,
                &candidate_streams,
                &relevant_corrections,
                &cfg.pinned_streams,
                &policy,
                &forbidden_topics,
            )?)
        } else {
            None
        };

        // 阶段 2：持 per-note 写锁重读磁盘最新正文与元数据，确保 100% 不丢失用户并发敲入的内容；
        // 若推理期间正文或逐字稿已被并发编辑，放弃写回陈旧分类与元数据，直接返回磁盘最新笔记。
        let _note_guard = self.lock_note(id);
        let mut note = self.get_note(id)?;
        let transcript_text = self.collect_note_transcript_text(&note.meta);
        if note.body != snapshot_body || transcript_text != snapshot_transcript {
            return Ok(note);
        }
        let topics_changed_concurrently = note.meta.topics != snapshot.meta.topics;

        let taxonomy = self.load_taxonomy_cached()?;
        let analysis = analyze_body(&note.body);
        let lower_latest = format!("{}\n{}\n{}", note.meta.title, note.body, transcript_text)
            .to_lowercase();
        let (kw_includes, kw_excludes) =
            apply_keyword_rules(&lower_latest, &taxonomy.keyword_rules, max_topics);
        let mut final_forbidden: HashSet<String> = taxonomy
            .note_rejected_topics
            .get(&note.meta.id)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        for ex in kw_excludes {
            final_forbidden.insert(ex);
        }

        let all_existing_streams = self.collect_candidate_streams(&cfg.pinned_streams);
        let mut canonical_existing_map: HashMap<String, String> = HashMap::new();
        for s in &all_existing_streams {
            canonical_existing_map
                .entry(canonical_topic_key(s))
                .or_insert_with(|| s.clone());
        }

        note.meta.has_image = analysis.has_image;
        note.meta.has_code = analysis.has_code;
        note.meta.has_todo = analysis.has_todo;
        note.meta.has_link = analysis.has_link;
        note.meta.has_audio = !note.meta.recordings.is_empty();
        note.meta.note_kind =
            infer_note_kind(&note.meta.title, &note.body, &analysis, note.meta.has_audio);

        // 收集该笔记已有的受保护标签（用户手动 / 导入来源），AI 整理绝不删除它们
        let preserved_user_topics: Vec<(String, TopicSource)> = note
            .meta
            .topics
            .iter()
            .filter_map(|t| {
                let src = effective_topic_source(t, &note.meta.topic_sources, note.meta.topics_locked);
                if matches!(src, TopicSource::Manual | TopicSource::Imported) {
                    Some((t.clone(), src))
                } else {
                    None
                }
            })
            .collect();

        // 快速路径复核：满足极短随手记条件直接零向量零 Token 归入「随手记」，绝不走本地向量/related_notes 误配旧流
        let confirmed_fast_quick_note = fast_quick_note
            && !note.meta.has_audio
            && note.meta.recordings.is_empty()
            && transcript_text.trim().is_empty()
            && !note.meta.topics_locked
            && !topics_changed_concurrently
            && preserved_user_topics.is_empty()
            && kw_includes.is_empty()
            && cfg.short_note_fallback_mode != "uncategorized"
            && !final_forbidden.contains("随手记")
            && is_short_casual_note(&note.meta.title, &note.body);

        if confirmed_fast_quick_note {
            if note.meta.title_source != TitleSource::User {
                note.meta.title = analysis.auto_title.clone();
            }
            note.meta.summary = analysis.auto_summary.clone();
            note.meta.topics = vec!["随手记".to_string()];
            let mut next_sources = BTreeMap::new();
            next_sources.insert("随手记".to_string(), TopicSource::Ai);
            note.meta.topic_sources = next_sources;

            let mut tags: BTreeSet<String> = note.meta.tags.iter().cloned().collect();
            for t in &analysis.inline_tags {
                tags.insert(t.clone());
            }
            note.meta.tags = tags.into_iter().take(8).collect();
        } else if let Some(suggestion) = llm_suggestion {
            if note.meta.title_source != TitleSource::User {
                if let Some(title) = suggestion.title {
                    note.meta.title = title;
                }
            }
            if let Some(summary) = suggestion.summary {
                note.meta.summary = summary;
            }
            if !note.meta.topics_locked && !topics_changed_concurrently {
                // 先按 canonical_topic_key 对齐全库已有流（消除空格/大小写分裂），再经别名表归一化
                let aligned_raw: Vec<String> = suggestion
                    .topics
                    .into_iter()
                    .map(|t| {
                        let k = canonical_topic_key(&t);
                        canonical_existing_map.get(&k).cloned().unwrap_or(t)
                    })
                    .collect();
                let mut ai_normalized = normalize_topics(&aligned_raw, &taxonomy);
                ai_normalized.retain(|t| !final_forbidden.contains(t));

                let mut merged: Vec<String> = Vec::new();
                let mut next_sources: BTreeMap<String, TopicSource> = BTreeMap::new();
                // 1) 保留受保护的手动/导入标签
                for (t, src) in &preserved_user_topics {
                    if !merged.contains(t) {
                        merged.push(t.clone());
                        next_sources.insert(t.clone(), *src);
                    }
                }
                // 2) 确定性关键词 Include 规则
                for t in &kw_includes {
                    let norm_k = resolve_topic_alias(t, &taxonomy).to_string();
                    if !final_forbidden.contains(&norm_k) && !merged.contains(&norm_k) {
                        merged.push(norm_k.clone());
                        next_sources.insert(norm_k, TopicSource::Ai);
                    }
                }
                // 3) LLM 推荐流
                for t in ai_normalized {
                    if !merged.contains(&t) {
                        merged.push(t.clone());
                        next_sources.insert(t, TopicSource::Ai);
                    }
                }
                // 4) 若仍为空且属于极短纯文本随手记（排除录音笔记）且配置了归入「随手记」，兜底归入「随手记」
                if merged.is_empty()
                    && !note.meta.has_audio
                    && transcript_text.trim().is_empty()
                    && cfg.short_note_fallback_mode != "uncategorized"
                    && !final_forbidden.contains("随手记")
                    && is_short_casual_note(&note.meta.title, &note.body)
                {
                    merged.push("随手记".to_string());
                    next_sources.insert("随手记".to_string(), TopicSource::Ai);
                }

                merged.truncate(max_topics);
                next_sources.retain(|k, _| merged.contains(k));
                note.meta.topics = merged;
                note.meta.topic_sources = next_sources;
            }
            // 保留原有手工 Frontmatter tags，并与正文 inline_tags + LLM tags 合并去重
            let mut tags: BTreeSet<String> = note.meta.tags.iter().cloned().collect();
            for t in &analysis.inline_tags {
                tags.insert(t.clone());
            }
            for t in suggestion.tags {
                tags.insert(t);
            }
            if !tags.is_empty() {
                note.meta.tags = tags.into_iter().take(8).collect();
            }
        } else {
            // 未配置 LLM：克制降级到本地校准原型 + 确定性关键词规则，严禁用高频分词强造 1 篇垃圾流
            if note.meta.title_source != TitleSource::User {
                note.meta.title = analysis.auto_title.clone();
            }
            note.meta.summary = analysis.auto_summary.clone();

            if !note.meta.topics_locked && !topics_changed_concurrently {
                let note_vec = self
                    .index
                    .load_note_vector(&note.meta.id, self.embedder.model_id())
                    .or_else(|| {
                        let embed_text = build_embed_text(&note.meta, &note.body, &transcript_text);
                        if embed_text.trim().is_empty() {
                            None
                        } else {
                            self.embedder.try_embed_document(&embed_text)
                        }
                    });
                let mut inferred = self.infer_topics_fast(
                    &note.meta.title,
                    &note.body,
                    &analysis,
                    &taxonomy,
                    &cfg.pinned_streams,
                    note_vec.as_deref(),
                );

                // 若未命中，仅在最近邻超过校准强阈值时才继承旧流（宁缺毋滥）
                if inferred.is_empty() {
                    let cal = self
                        .index
                        .estimate_similarity_calibration(self.embedder.as_ref());
                    if let Ok(related) = self.related_notes(&note.meta.id, 3) {
                        for rel in related {
                            if rel.similarity >= cal.assign_threshold && !rel.note.topics.is_empty()
                            {
                                inferred = normalize_topics(&rel.note.topics, &taxonomy)
                                    .into_iter()
                                    .take(1)
                                    .collect();
                                break;
                            }
                        }
                    }
                }
                inferred.retain(|t| !final_forbidden.contains(t));

                let mut merged: Vec<String> = Vec::new();
                let mut next_sources: BTreeMap<String, TopicSource> = BTreeMap::new();
                for (t, src) in &preserved_user_topics {
                    if !merged.contains(t) {
                        merged.push(t.clone());
                        next_sources.insert(t.clone(), *src);
                    }
                }
                for t in &kw_includes {
                    let norm_k = resolve_topic_alias(t, &taxonomy).to_string();
                    if !final_forbidden.contains(&norm_k) && !merged.contains(&norm_k) {
                        merged.push(norm_k.clone());
                        next_sources.insert(norm_k, TopicSource::Ai);
                    }
                }
                for t in inferred {
                    if !merged.contains(&t) {
                        merged.push(t.clone());
                        next_sources.insert(t, TopicSource::Ai);
                    }
                }
                if merged.is_empty()
                    && !note.meta.has_audio
                    && transcript_text.trim().is_empty()
                    && cfg.short_note_fallback_mode != "uncategorized"
                    && !final_forbidden.contains("随手记")
                    && is_short_casual_note(&note.meta.title, &note.body)
                {
                    merged.push("随手记".to_string());
                    next_sources.insert("随手记".to_string(), TopicSource::Ai);
                }
                if !merged.is_empty() {
                    merged.truncate(max_topics);
                    next_sources.retain(|k, _| merged.contains(k));
                    note.meta.topics = merged;
                    note.meta.topic_sources = next_sources;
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

        // 确定性录音线索（单流兜底，严格尊重笔记级负样本）：仅无流且未被用户移出「会议纪要」时兜底归入
        ensure_meeting_topic_clue(&mut note.meta, &final_forbidden);

        // AI 整理仅更新摘要/标签/瀑布流等派生元数据，不修改 `updated_at`，不重算/不误删正文向量
        note.meta.version += 1;
        self.persist_active_note_metadata_only(&note)?;
        Ok(note)
    }

    /// Stage 1 语义召回：为单篇笔记召回最相关的候选已有流（含全部置顶流 + 语义 Top-18 + 高频 Top-8 + 流说明 + 代表标题）
    fn recall_candidate_streams_for_llm(
        &self,
        overview: &TaxonomyOverview,
        pinned_streams: &[String],
        stream_descriptions: &BTreeMap<String, String>,
        note_vec: Option<&[f32]>,
        title: &str,
        body: &str,
    ) -> Vec<CandidateStreamContext> {
        let mut count_map: HashMap<String, usize> = HashMap::new();
        for t in overview
            .active_topics
            .iter()
            .chain(overview.archived_topics.iter())
        {
            count_map.insert(t.name.clone(), t.note_count);
        }

        let pinned_set: HashSet<String> = pinned_streams
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !is_placeholder_topic(s))
            .collect();

        let mut selected_names: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        // 1. 全部置顶流优先进入候选
        for s in pinned_streams {
            let clean = s.trim();
            if !clean.is_empty() && !is_placeholder_topic(clean) && seen.insert(clean.to_string()) {
                selected_names.push(clean.to_string());
            }
        }

        // 2. 文本词边界直接提及的已有健康流（含具体项目/客户流核心专名，如「珂睿斯」->「01 珂睿斯 AI 项目」）优先召回
        let lower_text = format!("{}\n{}", title, body).to_lowercase();
        for t in overview
            .active_topics
            .iter()
            .chain(overview.archived_topics.iter())
        {
            let clean = t.name.trim();
            let direct_hit = clean.chars().count() >= 2 && contains_term_smart(&lower_text, clean);
            let core_entity_hit = extract_stream_core_entity(clean)
                .map(|ent| contains_term_smart(&lower_text, &ent))
                .unwrap_or(false);
            if !is_placeholder_topic(clean)
                && (pinned_set.contains(clean) || !is_generic_topic_name(clean))
                && !is_offline_compound_topic_name(clean)
                && (direct_hit || core_entity_hit)
                && seen.insert(clean.to_string())
            {
                selected_names.push(clean.to_string());
            }
        }

        // 3. 基于本地 Embedding 黄金质心语义召回 Top-18 最相关流（打破 24 流死截断）
        if let Some(nv) = note_vec.filter(|v| !v.is_empty()) {
            if let Ok(centroids) = self.index.load_topic_centroids_arc(self.embedder.as_ref()) {
                let mut scored: Vec<(String, f64)> = centroids
                    .iter()
                    .filter(|(name, c)| {
                        !is_placeholder_topic(name)
                            && (pinned_set.contains(name.as_str()) || !is_generic_topic_name(name))
                            && !is_offline_compound_topic_name(name)
                            && c.len() == nv.len()
                    })
                    .map(|(name, c)| (name.clone(), cosine_similarity(nv, c)))
                    .collect();
                scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for (name, _) in scored.into_iter().take(18) {
                    if seen.insert(name.clone()) {
                        selected_names.push(name);
                    }
                }
            }
        }

        // 4. 补齐 Top-8 高频活跃流（成熟度 >= 2 优先）防止冷启动空白
        for t in overview
            .active_topics
            .iter()
            .filter(|t| t.note_count >= 2)
            .take(8)
        {
            let clean = t.name.trim();
            if !clean.is_empty()
                && !is_placeholder_topic(clean)
                && !is_generic_topic_name(clean)
                && !is_offline_compound_topic_name(clean)
                && seen.insert(clean.to_string())
            {
                selected_names.push(clean.to_string());
            }
        }
        selected_names.truncate(30);

        let sample_titles_map = self
            .index
            .load_topic_representative_titles(&selected_names, 3)
            .unwrap_or_default();

        selected_names
            .into_iter()
            .map(|name| {
                let note_count = count_map.get(&name).copied().unwrap_or(0);
                let pinned = pinned_set.contains(&name);
                let sample_titles = sample_titles_map.get(&name).cloned().unwrap_or_default();
                let description = stream_descriptions.get(&name).cloned();
                CandidateStreamContext {
                    name,
                    note_count,
                    pinned,
                    sample_titles,
                    description,
                }
            })
            .collect()
    }

    /// 读取用户配置的分类规则（瀑布流说明 + 确定性关键词规则）
    pub fn get_classification_rules(&self) -> Result<ClassificationRules> {
        let store = self.load_taxonomy_cached()?;
        Ok(ClassificationRules {
            stream_descriptions: store.stream_descriptions,
            keyword_rules: store.keyword_rules,
        })
    }

    /// 保存用户配置的分类规则（瀑布流说明 + 确定性关键词规则）
    pub fn save_classification_rules(
        &self,
        rules: ClassificationRules,
    ) -> Result<ClassificationRules> {
        let mut clean_descs = BTreeMap::new();
        for (k, v) in rules.stream_descriptions {
            let ck = k.trim().trim_start_matches('#').trim().to_string();
            let cv = v.trim().to_string();
            if !ck.is_empty() && !cv.is_empty() {
                clean_descs.insert(ck, truncate_chars(&cv, 200));
            }
        }
        let mut clean_rules = Vec::new();
        let mut seen_rule = HashSet::new();
        for mut r in rules.keyword_rules {
            r.keyword = r.keyword.trim().to_string();
            r.topic = r.topic.trim().trim_start_matches('#').trim().to_string();
            if r.keyword.is_empty() || r.topic.is_empty() {
                continue;
            }
            if r.id.trim().is_empty() {
                r.id = format!("kr-{:08x}", rand::thread_rng().gen::<u32>());
            }
            let dedup_key = format!(
                "{}|{}|{:?}",
                r.keyword.to_lowercase(),
                r.topic.to_lowercase(),
                r.mode
            );
            if seen_rule.insert(dedup_key) {
                clean_rules.push(r);
            }
        }
        let descs_for_ret = clean_descs.clone();
        let rules_for_ret = clean_rules.clone();
        self.update_taxonomy(|store| {
            store.stream_descriptions = clean_descs;
            store.keyword_rules = clean_rules;
            Ok((true, ()))
        })?;
        Ok(ClassificationRules {
            stream_descriptions: descs_for_ret,
            keyword_rules: rules_for_ret,
        })
    }

    /// 按瀑布流批量标记该流下所有活跃笔记的标签来源（例如一键把某历史文件夹流标记为「我手动建的」），
    /// 仅更新 Frontmatter 与轻量索引，零向量重算，绝不触碰正文。
    pub fn mark_stream_source(
        &self,
        topic: &str,
        source: TopicSource,
    ) -> Result<MarkStreamSourceResult> {
        let clean = topic.trim().trim_start_matches('#').trim();
        if clean.is_empty() {
            return Err(MoteError::Config("瀑布流名称不能为空".into()));
        }
        let note_ids = self.index.list_active_note_ids_by_topic(clean)?;
        let mut updated_notes = 0usize;
        for nid in note_ids {
            if validate_note_id(&nid).is_err() {
                continue;
            }
            let _guard = self.lock_note(&nid);
            let Ok(mut note) = self.get_note(&nid) else {
                continue;
            };
            if !note.meta.topics.iter().any(|t| t == clean) {
                continue;
            }
            let cur_src =
                effective_topic_source(clean, &note.meta.topic_sources, note.meta.topics_locked);
            let should_unlock = source == TopicSource::Ai && note.meta.topics_locked;
            if cur_src == source
                && note.meta.topic_sources.get(clean) == Some(&source)
                && !should_unlock
            {
                continue;
            }
            note.meta.topic_sources.insert(clean.to_string(), source);
            // 降级为 Ai 时若笔记已无任何 Manual 标签，必须同步解锁 topics_locked，避免继续锁死
            if source == TopicSource::Ai && note.meta.topics_locked {
                let still_has_manual = note.meta.topics.iter().any(|t| {
                    note.meta.topic_sources.get(t).copied() == Some(TopicSource::Manual)
                });
                if !still_has_manual {
                    note.meta.topics_locked = false;
                }
            }
            note.meta.version += 1;
            self.persist_active_note_metadata_only(&note)?;
            updated_notes += 1;
        }
        Ok(MarkStreamSourceResult {
            topic: clean.to_string(),
            source,
            updated_notes,
        })
    }

    /// 基于当前笔记向量语义召回最相似的历史人工纠偏样本（替代“最近 10 条”）
    fn recall_relevant_corrections(
        &self,
        corrections: &[TopicCorrection],
        note_vec: Option<&[f32]>,
        limit: usize,
    ) -> Vec<TopicCorrection> {
        if corrections.is_empty() || limit == 0 {
            return Vec::new();
        }
        let Some(nv) = note_vec.filter(|v| !v.is_empty()) else {
            return corrections.iter().rev().take(limit).cloned().collect();
        };
        let items: Vec<(String, String)> = corrections
            .iter()
            .map(|c| (format!("corr:{}", c.note_id), c.sample_text.clone()))
            .collect();
        let vec_map = self
            .index
            .load_or_compute_auxiliary_vectors(&items, self.embedder.as_ref(), false)
            .unwrap_or_default();

        let mut scored: Vec<(usize, f64)> = corrections
            .iter()
            .enumerate()
            .filter_map(|(idx, c)| {
                let key = format!("corr:{}", c.note_id);
                let v = vec_map.get(&key)?;
                if v.len() != nv.len() {
                    return None;
                }
                Some((idx, cosine_similarity(nv, v)))
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));

        let min_sim = if self.embedder.is_dense_semantic() {
            0.35
        } else {
            0.10
        };
        let mut out: Vec<TopicCorrection> = scored
            .into_iter()
            .filter(|(_, sim)| *sim >= min_sim)
            .take(limit)
            .map(|(idx, _)| corrections[idx].clone())
            .collect();
        if out.is_empty() {
            // 若无高相似纠偏，仅兜底展示最近 2 条作风格示范
            out = corrections.iter().rev().take(2.min(limit)).cloned().collect();
        }
        out
    }

    /// 「问笔记」综合问答（单流极简）：
    /// 支持可选单流范围 `topic_scope`；先跑零 LLM 自然语言意图拆解（时间/单瀑布流/形态/待办）；
    /// 若拆出结构化条件则优先结构化混合检索，命中为空时自动回退无结构化过滤的混合检索兜底；
    /// 若配置了 LLM 则输出带 `[1][2]` 引用角标的中文综述，否则输出结构化本地检索摘录，不报错。
    pub fn ask_notes(
        &self,
        question: &str,
        limit: usize,
        cfg: &GlobalConfig,
    ) -> Result<AskNotesResponse> {
        self.ask_notes_in_topic(question, limit, None, cfg)
    }

    pub fn ask_notes_in_topic(
        &self,
        question: &str,
        limit: usize,
        topic_scope: Option<&str>,
        cfg: &GlobalConfig,
    ) -> Result<AskNotesResponse> {
        let trimmed_q = question.trim();
        if trimmed_q.is_empty() {
            return Ok(AskNotesResponse {
                answer: "请输入你想向笔记库提出的问题。".to_string(),
                used_llm: false,
                citations: Vec::new(),
                parsed_query: None,
            });
        }

        let effective_limit = if limit == 0 { 6 } else { limit.min(20) };
        let explicit_topic = topic_scope
            .map(|s| s.trim().trim_start_matches('#').trim().to_string())
            .filter(|s| !s.is_empty());
        let parsed = self.parse_natural_query(trimmed_q).unwrap_or_else(|_| {
            parse_natural_query_core(trimmed_q, Local::now(), &[])
        });
        let has_structured = parsed.has_structured_filters();
        let parsed_for_resp = has_structured.then_some(parsed.clone());

        let apply_single_topic_scope = |q: &mut SearchQuery| {
            if let Some(ref tp) = explicit_topic {
                // 单流极简：存在显式单流范围时强制以该流为唯一流筛选，绝不与自然语言意图拼成双流 AND 交集
                q.topic = Some(tp.clone());
                q.topics = vec![tp.clone()];
                q.soft_topics = false;
            }
        };

        let mut hits = if has_structured {
            let mut structured_q = parsed.to_search_query(effective_limit);
            apply_single_topic_scope(&mut structured_q);
            self.search_notes(&structured_q)?
        } else {
            let mut fallback_q = SearchQuery {
                query: trimmed_q.to_string(),
                limit: Some(effective_limit),
                mode: SearchMode::Hybrid,
                ..Default::default()
            };
            apply_single_topic_scope(&mut fallback_q);
            self.search_notes(&fallback_q)?
        };

        if hits.is_empty() && has_structured {
            let mut fallback_q = SearchQuery {
                query: trimmed_q.to_string(),
                limit: Some(effective_limit),
                mode: SearchMode::Hybrid,
                ..Default::default()
            };
            apply_single_topic_scope(&mut fallback_q);
            hits = self.search_notes(&fallback_q)?;
        }

        if hits.is_empty() {
            let empty_msg = match explicit_topic {
                Some(ref tp) => format!("在瀑布流「{}」中未检索到与「{}」直接相关的笔记。", tp, trimmed_q),
                None => format!("在当前笔记库中未检索到与「{}」直接相关的笔记。", trimmed_q),
            };
            return Ok(AskNotesResponse {
                answer: empty_msg,
                used_llm: false,
                citations: Vec::new(),
                parsed_query: parsed_for_resp,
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
                        parsed_query: parsed_for_resp,
                    });
                }
                Ok(_) | Err(_) => {
                    let fallback = build_local_ask_summary(trimmed_q, &hits, true);
                    return Ok(AskNotesResponse {
                        answer: fallback,
                        used_llm: false,
                        citations,
                        parsed_query: parsed_for_resp,
                    });
                }
            }
        }

        let answer = build_local_ask_summary(trimmed_q, &hits, false);
        Ok(AskNotesResponse {
            answer,
            used_llm: false,
            citations,
            parsed_query: parsed_for_resp,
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

    /// 轻量元数据落盘：仅变更 Frontmatter 元数据（topics/tags/title/summary/topics_locked）时使用，
    /// 零重复 Embedding 推理，且 100% 保留已有正文向量绝不误删。
    fn persist_active_note_metadata_only(&self, note: &Note) -> Result<()> {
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
            None,
            true,
        )?;
        Ok(())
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

        // 单流极简收敛：合并两张卡时保留优先级最高的 1 个主瀑布流（Manual > Imported > Ai；同级优先 target），
        // 被收敛掉的另一侧流名降级保留为 tags 关键词线索，绝不制造多流笔记且完整保留 topic_sources。
        let mut candidates: Vec<(String, TopicSource, bool, bool)> = Vec::new();
        for t in &target.meta.topics {
            let norm = resolve_topic_alias(t, &taxonomy).to_string();
            if norm.is_empty() {
                continue;
            }
            let src = effective_topic_source(t, &target.meta.topic_sources, target.meta.topics_locked);
            candidates.push((norm, src, true, target.meta.topics_locked));
        }
        for t in &source.meta.topics {
            let norm = resolve_topic_alias(t, &taxonomy).to_string();
            if norm.is_empty() {
                continue;
            }
            let src = effective_topic_source(t, &source.meta.topic_sources, source.meta.topics_locked);
            candidates.push((norm, src, false, source.meta.topics_locked));
        }

        let mut best_by_topic: Vec<(String, TopicSource, bool, bool)> = Vec::new();
        for (name, src, from_target, was_locked) in candidates {
            if let Some(existing) = best_by_topic.iter_mut().find(|x| x.0 == name) {
                if src > existing.1 {
                    existing.1 = src;
                }
                existing.2 = existing.2 || from_target;
                existing.3 = existing.3 || was_locked;
            } else {
                best_by_topic.push((name, src, from_target, was_locked));
            }
        }
        best_by_topic.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));

        let mut demoted_topic_tags: Vec<String> = Vec::new();
        if let Some((primary, primary_src, _, primary_locked)) = best_by_topic.first().cloned() {
            target.meta.topics = vec![primary.clone()];
            let mut next_sources = BTreeMap::new();
            next_sources.insert(primary.clone(), primary_src);
            target.meta.topic_sources = next_sources;
            target.meta.topics_locked = primary_src == TopicSource::Manual && primary_locked;
            for (other, _, _, _) in best_by_topic.into_iter().skip(1) {
                if other != primary && !is_placeholder_topic(&other) {
                    demoted_topic_tags.push(other);
                }
            }
        } else {
            target.meta.topics.clear();
            target.meta.topic_sources.clear();
            target.meta.topics_locked = false;
        }

        let mut tag_set: BTreeSet<String> = target.meta.tags.iter().cloned().collect();
        for t in &source.meta.tags {
            tag_set.insert(t.clone());
        }
        for t in &analysis.inline_tags {
            tag_set.insert(t.clone());
        }
        for t in demoted_topic_tags {
            tag_set.insert(t);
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

        let merged_title = if target.meta.title_source == TitleSource::Auto {
            if source.meta.title_source == TitleSource::User && !source.meta.title.trim().is_empty() {
                target.meta.title_source = TitleSource::User;
                source.meta.title.clone()
            } else {
                analysis.auto_title.clone()
            }
        } else {
            target.meta.title.clone()
        };
        target.meta.has_audio = !target.meta.recordings.is_empty();
        target.meta.note_kind = infer_note_kind(
            &merged_title,
            &merged_body,
            &analysis,
            target.meta.has_audio,
        );
        target.meta.title = merged_title;
        target.meta.summary = analysis.auto_summary;
        target.meta.has_image = analysis.has_image;
        target.meta.has_code = analysis.has_code;
        target.meta.has_todo = analysis.has_todo;
        target.meta.has_link = analysis.has_link;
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
            if new_second.meta.has_audio {
                new_second.meta.note_kind = NoteKind::Meeting;
            }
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

    /// 瀑布流全景台聚合视图（纯 SQLite 高效聚合，不逐篇读 `.md` 文件）
    pub fn get_stream_explorer(
        &self,
        query: Option<&str>,
        selected_topics: &[String],
        include_archived: bool,
        since: Option<&str>,
        until: Option<&str>,
    ) -> Result<StreamExplorerData> {
        self.index.get_stream_explorer(
            query,
            selected_topics,
            include_archived,
            self.active_topic_days,
            &self.pinned_streams,
            self.embedder.as_ref(),
            since,
            until,
        )
    }

    fn audit_undo_path(&self) -> PathBuf {
        self.meta_dir().join("last_audit_undo.json")
    }

    /// 老文件分类体检（纯只读分析、零写盘）：
    /// 严格遵循「对的不动、错的纠正、克制留白」三原则：
    /// 1. 构建含 `topics_locked`(3x) 与 `corrections`(3x) 的健康流黄金质心，检测同义/格式差异流；
    /// 2. 采用 Leave-One-Out 质心 + 词边界实体提及 + 自适应阈值逐篇逐标签体检：
    ///    - 健康老文件 100% 保持 Stay（0 改动、不耗 LLM Token）；
    ///    - 精准揪出孤立错配、多流错贴副标签（如金融笔记挂「做菜」）、伪流/泛词/1 篇碎片流与未分类笔记；
    /// 3. 若配置云端 LLM，仅对筛出的疑似错配/灰区项分批精审（对的二次保底 keep，错的给出自然语言理由）；
    /// 4. 返回完整变更账单，待用户在前端审阅勾选后再执行 `apply_classification_audit`。
    pub fn audit_classification_with_progress<F>(
        &self,
        cfg: &GlobalConfig,
        mut on_progress: F,
    ) -> Result<ClassificationAuditReport>
    where
        F: FnMut(ClassificationAuditProgress),
    {
        let audit_id = format!(
            "audit-{}-{:04x}",
            Local::now().format("%Y%m%d%H%M%S"),
            rand::thread_rng().gen::<u16>()
        );

        on_progress(ClassificationAuditProgress {
            stage: "scanning".to_string(),
            processed: 0,
            total: 0,
            message: "正在扫描笔记库与向量索引…".to_string(),
        });

        let active_notes: Vec<AuditNoteRow> = self.index.list_active_notes_for_audit()?;
        let total_notes = active_notes.len();
        let locked_count = active_notes.iter().filter(|n| n.topics_locked).count();
        let store = self.load_taxonomy_cached()?;
        let policy = ClassificationPromptPolicy::from_config(cfg);
        let max_topics: usize = 1;
        let vec_snapshot = self
            .index
            .extract_all_active_vectors_snapshot(self.embedder.as_ref())?;
        let cal = self
            .index
            .estimate_similarity_calibration(self.embedder.as_ref());
        let llm_client = LlmClient::from_config(cfg);

        // 建立 note_id -> vector row 索引
        let mut id_to_vec_row: HashMap<String, usize> =
            HashMap::with_capacity(vec_snapshot.ids.len());
        for (row, id) in vec_snapshot.ids.iter().enumerate() {
            id_to_vec_row.insert(id.clone(), row);
        }

        // 1. 收集用户锚定流（置顶流 ∪ 手动/导入来源流 ∪ 关键词规则目标流）与各流计数
        let mut pinned_set: HashSet<String> = HashSet::new();
        for s in &cfg.pinned_streams {
            let clean = s.trim().trim_start_matches('#').trim();
            if !clean.is_empty() && !is_placeholder_topic(clean) {
                pinned_set.insert(clean.to_string());
            }
        }
        let mut user_anchored_streams: HashSet<String> = pinned_set.clone();
        for rule in &store.keyword_rules {
            let t = rule.topic.trim().trim_start_matches('#').trim();
            if !t.is_empty() && !is_placeholder_topic(t) {
                user_anchored_streams.insert(t.to_string());
            }
        }
        for desc_stream in store.stream_descriptions.keys() {
            let t = desc_stream.trim();
            if !t.is_empty() && !is_placeholder_topic(t) {
                user_anchored_streams.insert(t.to_string());
            }
        }
        let mut raw_stream_counts: HashMap<String, usize> = HashMap::new();
        for row in &active_notes {
            let mut seen_in_note = HashSet::new();
            for raw in &row.topics {
                let clean = raw.trim().trim_start_matches('#').trim();
                let resolved = resolve_topic_alias(clean, &store);
                if resolved.is_empty() || is_placeholder_topic(resolved) {
                    continue;
                }
                if seen_in_note.insert(resolved.to_string()) {
                    *raw_stream_counts.entry(resolved.to_string()).or_insert(0) += 1;
                    let src = effective_topic_source(raw, &row.topic_sources, row.topics_locked);
                    if matches!(src, TopicSource::Manual | TopicSource::Imported) {
                        user_anchored_streams.insert(resolved.to_string());
                    }
                }
            }
        }

        on_progress(ClassificationAuditProgress {
            stage: "building_prototypes".to_string(),
            processed: 0,
            total: total_notes,
            message: "正在构建健康瀑布流黄金原型…".to_string(),
        });

        // 2. 检测规范化同义流（大小写/空格/连接符差异）以及带前导 1~2 位旧编号的流名规范化建议（默认不勾选）
        let mut by_canon_key: HashMap<String, Vec<(String, usize, bool)>> = HashMap::new();
        for (name, &cnt) in &raw_stream_counts {
            let key = canonical_topic_key(name);
            if key.is_empty() {
                continue;
            }
            by_canon_key.entry(key).or_default().push((
                name.clone(),
                cnt,
                user_anchored_streams.contains(name),
            ));
        }

        let mut merge_map: HashMap<String, String> = HashMap::new();
        let mut stream_merges: Vec<StreamMergeProposal> = Vec::new();
        for (_key, mut group) in by_canon_key {
            if group.len() <= 1 {
                continue;
            }
            group.sort_by(|a, b| {
                b.2.cmp(&a.2)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.0.len().cmp(&b.0.len()))
                    .then_with(|| a.0.cmp(&b.0))
            });
            let target = group[0].0.clone();
            let mut froms = Vec::new();
            let mut affected = 0usize;
            for (name, cnt, _) in group.into_iter().skip(1) {
                merge_map.insert(name.clone(), target.clone());
                froms.push(name);
                affected += cnt;
            }
            if !froms.is_empty() {
                stream_merges.push(StreamMergeProposal {
                    from_topics: froms,
                    target_topic: target,
                    affected_count: affected,
                    reason: "同义格式差异（空格/大小写）自动归一化".to_string(),
                    default_selected: true,
                    proposal_kind: "duplicate".to_string(),
                });
            }
        }

        // 旧编号/冗长流名规范化提案（如「01 珂睿斯 AI 项目」->「珂睿斯AI项目」）：默认不勾选，供用户自主确认
        for (name, &cnt) in &raw_stream_counts {
            if merge_map.contains_key(name) {
                continue;
            }
            if let Some(clean_name) = strip_leading_sort_prefix(name) {
                stream_merges.push(StreamMergeProposal {
                    from_topics: vec![name.clone()],
                    target_topic: clean_name,
                    affected_count: cnt,
                    reason: "去除前导排序编号、规范为简洁短名（默认不勾选）".to_string(),
                    default_selected: false,
                    proposal_kind: "normalize_prefix".to_string(),
                });
            }
        }

        let normalize_stream = |raw: &str, mmap: &HashMap<String, String>| -> String {
            let clean = raw.trim().trim_start_matches('#').trim();
            let resolved = resolve_topic_alias(clean, &store);
            mmap.get(resolved)
                .cloned()
                .unwrap_or_else(|| resolved.to_string())
        };

        // 3. 计算合并归一化后的流计数、成员索引与加权质心和（手动/锁定 3x + 导入 2x + 纠偏正样本 3x + AI 1x）
        let dims = vec_snapshot.dims;
        let mut stream_counts: HashMap<String, usize> = HashMap::new();
        let mut stream_locked_counts: HashMap<String, usize> = HashMap::new();
        let mut stream_members: HashMap<String, Vec<usize>> = HashMap::new();
        // (weighted_sum_vec, total_weight, raw_member_count)
        let mut stream_vec_sums: HashMap<String, (Vec<f32>, f32, usize)> = HashMap::new();
        // 记录纠偏正样本向量和，供重建黑洞流纯净核心质心复用
        let mut stream_corr_sums: HashMap<String, (Vec<f32>, f32)> = HashMap::new();

        for (note_idx, note_row) in active_notes.iter().enumerate() {
            let id = &note_row.id;
            let topics = &note_row.topics;
            let topic_sources = &note_row.topic_sources;
            let locked = note_row.topics_locked;
            let mut seen = HashSet::new();
            let row_vec_opt = id_to_vec_row.get(id).and_then(|&row| {
                if dims == 0 {
                    return None;
                }
                let slice = &vec_snapshot.data[row * dims..(row + 1) * dims];
                if dot_product(slice, slice) > 1e-10 {
                    Some(slice)
                } else {
                    None
                }
            });

            for raw in topics {
                let name = normalize_stream(raw, &merge_map);
                if name.is_empty() || is_placeholder_topic(&name) || !seen.insert(name.clone()) {
                    continue;
                }
                let src = effective_topic_source(raw, topic_sources, locked);
                let weight: f32 = match src {
                    TopicSource::Manual => 3.0,
                    TopicSource::Imported => 2.0,
                    TopicSource::Ai => 1.0,
                };
                *stream_counts.entry(name.clone()).or_insert(0) += 1;
                if matches!(src, TopicSource::Manual | TopicSource::Imported) {
                    *stream_locked_counts.entry(name.clone()).or_insert(0) += 1;
                }
                stream_members
                    .entry(name.clone())
                    .or_default()
                    .push(note_idx);
                if let Some(v) = row_vec_opt {
                    let entry = stream_vec_sums
                        .entry(name)
                        .or_insert_with(|| (vec![0.0f32; dims], 0.0, 0));
                    for (dst, &x) in entry.0.iter_mut().zip(v.iter()) {
                        *dst += x * weight;
                    }
                    entry.1 += weight;
                    entry.2 += 1;
                }
            }
        }

        // 将历史人工纠偏正样本也注入对应流质心（3x 权重），让用户过往纠偏在体检中真正生效
        if dims > 0 && !store.corrections.is_empty() {
            let corr_items: Vec<(String, String)> = store
                .corrections
                .iter()
                .filter(|c| !c.topics.is_empty())
                .map(|c| (format!("corr:{}", c.note_id), c.sample_text.clone()))
                .collect();
            let corr_vecs = self
                .index
                .load_or_compute_auxiliary_vectors(&corr_items, self.embedder.as_ref(), false)
                .unwrap_or_default();
            for c in &store.corrections {
                if c.topics.is_empty() {
                    continue;
                }
                let key = format!("corr:{}", c.note_id);
                let Some(cv) = corr_vecs.get(&key) else {
                    continue;
                };
                if cv.len() != dims {
                    continue;
                }
                for raw_t in &c.topics {
                    let name = normalize_stream(raw_t, &merge_map);
                    if name.is_empty() || is_placeholder_topic(&name) {
                        continue;
                    }
                    let entry = stream_vec_sums
                        .entry(name.clone())
                        .or_insert_with(|| (vec![0.0f32; dims], 0.0, 0));
                    for (dst, &x) in entry.0.iter_mut().zip(cv.iter()) {
                        *dst += x * 3.0;
                    }
                    entry.1 += 3.0;

                    let corr_entry = stream_corr_sums
                        .entry(name)
                        .or_insert_with(|| (vec![0.0f32; dims], 0.0));
                    for (dst, &x) in corr_entry.0.iter_mut().zip(cv.iter()) {
                        *dst += x * 3.0;
                    }
                    corr_entry.1 += 3.0;
                }
            }
        }

        // 判定健康流集合：
        // 1) 用户置顶/锁定流；
        // 2) 非泛词、非离线拼接、成员 >= 2 的成型流；
        // 3) 带有明确编号或项目/客户专名的具体项目流（如「01 珂睿斯 AI 项目」），哪怕当前仅 1 篇也必须受保护，绝不误判为碎片噪声！
        let mut healthy_streams: HashSet<String> = HashSet::new();
        let mut stream_core_entity: HashMap<String, String> = HashMap::new();
        let mut project_entity_streams: Vec<(String, String)> = Vec::new();
        for s in &user_anchored_streams {
            let name = normalize_stream(s, &merge_map);
            if !name.is_empty() && !is_placeholder_topic(&name) {
                healthy_streams.insert(name);
            }
        }
        for (name, &cnt) in &stream_counts {
            if let Some(core_ent) = extract_stream_core_entity(name) {
                healthy_streams.insert(name.clone());
                stream_core_entity.insert(name.clone(), core_ent.clone());
                project_entity_streams.push((core_ent, name.clone()));
            }
            if !is_placeholder_topic(name)
                && !is_offline_compound_topic_name(name)
                && !is_generic_topic_name(name)
                && cnt >= 2
            {
                healthy_streams.insert(name.clone());
            }
        }
        project_entity_streams.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.1.cmp(&b.1)));

        // 计算健康流的「流名本身」向量（复用 auxiliary_embeddings 的 topic:{name} 缓存），用于识别黑洞大杂烩流与精准抽样代表标题
        let topic_name_vecs: HashMap<String, Vec<f32>> = if dims > 0 && !healthy_streams.is_empty()
        {
            let name_items: Vec<(String, String)> = healthy_streams
                .iter()
                .map(|name| (format!("topic:{}", name), name.clone()))
                .collect();
            self.index
                .load_or_compute_auxiliary_vectors(&name_items, self.embedder.as_ref(), false)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(k, v)| {
                    if v.len() == dims {
                        k.strip_prefix("topic:").map(|name| (name.to_string(), v))
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            HashMap::new()
        };

        // 计算健康流归一化质心，并对「高离散度、未锁定的黑洞大杂烩流」重构纯净核心质心，
        // 避免历史错塞进去的杂文把大流质心稀释成万能吸尘器。
        let mut healthy_centroids: HashMap<String, Vec<f32>> = HashMap::new();
        // 黑洞/混杂大流 -> 流名语义警戒下限（低于该值说明与流名本身偏离显著，需送 LLM 复核）
        let mut noisy_large_streams: HashMap<String, f64> = HashMap::new();
        for name in &healthy_streams {
            let mut raw_centroid_opt: Option<Vec<f32>> = None;
            if let Some((sum_vec, total_w, _)) = stream_vec_sums.get(name) {
                if *total_w > 0.0 {
                    let mut c = sum_vec.clone();
                    l2_normalize(&mut c);
                    if dot_product(&c, &c) > 1e-10 {
                        raw_centroid_opt = Some(c);
                    }
                }
            }

            let member_indices = stream_members.get(name).map(|v| v.as_slice()).unwrap_or(&[]);
            let member_cnt = member_indices.len();
            let locked_cnt = stream_locked_counts.get(name).copied().unwrap_or(0);

            let mut final_centroid = raw_centroid_opt.clone();

            if dims > 0
                && cfg.audit_split_mixed_streams
                && member_cnt >= 6
                && !stream_core_entity.contains_key(name)
                && locked_cnt * 3 < member_cnt
            {
                if let Some(name_vec) = topic_name_vecs.get(name) {
                    let mut scored_members: Vec<(usize, bool, f64, f64)> = Vec::new();
                    for &m_idx in member_indices {
                        let m_row = &active_notes[m_idx];
                        let is_user_src = matches!(
                            effective_topic_source(name, &m_row.topic_sources, m_row.topics_locked),
                            TopicSource::Manual | TopicSource::Imported
                        );
                        let Some(&row) = id_to_vec_row.get(&m_row.id) else {
                            continue;
                        };
                        let nv = &vec_snapshot.data[row * dims..(row + 1) * dims];
                        if dot_product(nv, nv) <= 1e-10 {
                            continue;
                        }
                        let sim_name = dot_product(nv, name_vec);
                        let sim_raw = raw_centroid_opt
                            .as_ref()
                            .map(|rc| dot_product(nv, rc))
                            .unwrap_or(sim_name);
                        scored_members.push((m_idx, is_user_src, sim_name, sim_raw));
                    }

                    if scored_members.len() >= 6 {
                        let mut name_sims: Vec<f64> =
                            scored_members.iter().map(|x| x.2).collect();
                        name_sims.sort_by(|a, b| a.total_cmp(b));
                        let n = name_sims.len();
                        let q25 = name_sims[n / 4];
                        let median = name_sims[n / 2];
                        let q75 = name_sims[(n * 3) / 4];
                        let avg_cohesion = scored_members.iter().map(|x| x.3).sum::<f64>()
                            / (scored_members.len() as f64);

                        // 流内对流名相似度明显分化，或整体凝聚度偏低 -> 判定为疑似黑洞混杂大流
                        if (q75 - q25) >= 0.045 || avg_cohesion < cal.assign_threshold {
                            // 仅取已锁定成员 + 纠偏正样本 + 与流名最贴合的前 50% 核心成员重铸纯净质心
                            scored_members.sort_by(|a, b| b.2.total_cmp(&a.2));
                            let core_keep = (scored_members.len() / 2).max(3);
                            let mut pure_sum = vec![0.0f32; dims];
                            let mut pure_w = 0.0f32;

                            for (rank, &(m_idx, m_locked, _, _)) in
                                scored_members.iter().enumerate()
                            {
                                if !m_locked && rank >= core_keep {
                                    continue;
                                }
                                let w = if m_locked { 3.0 } else { 1.0 };
                                let m_id = &active_notes[m_idx].id;
                                if let Some(&row) = id_to_vec_row.get(m_id) {
                                    let nv = &vec_snapshot.data[row * dims..(row + 1) * dims];
                                    for (dst, &x) in pure_sum.iter_mut().zip(nv.iter()) {
                                        *dst += x * w;
                                    }
                                    pure_w += w;
                                }
                            }
                            if let Some((csum, cw)) = stream_corr_sums.get(name) {
                                for (dst, &x) in pure_sum.iter_mut().zip(csum.iter()) {
                                    *dst += x;
                                }
                                pure_w += *cw;
                            }
                            // 混入少量流名本身向量作为语义锚点，防止纯质心继续漂移
                            for (dst, &x) in pure_sum.iter_mut().zip(name_vec.iter()) {
                                *dst += x * 0.5;
                            }
                            pure_w += 0.5;

                            if pure_w > 0.0 {
                                l2_normalize(&mut pure_sum);
                                if dot_product(&pure_sum, &pure_sum) > 1e-10 {
                                    final_centroid = Some(pure_sum);
                                }
                            }
                            let name_floor = (median - 0.015).max(cal.suspect_threshold);
                            noisy_large_streams.insert(name.clone(), name_floor);
                        }
                    }
                }
            }

            if let Some(c) = final_centroid {
                healthy_centroids.insert(name.clone(), c);
            }
        }

        // 若存在离线 `词1 · 词2` 拼接流且高度贴近某健康流，追加合并建议
        for (name, &cnt) in &stream_counts {
            if !is_offline_compound_topic_name(name) || healthy_streams.contains(name) {
                continue;
            }
            if let Some((sum_vec, _, _)) = stream_vec_sums.get(name) {
                let mut c = sum_vec.clone();
                l2_normalize(&mut c);
                let mut best_target: Option<(String, f64)> = None;
                for (h_name, h_c) in &healthy_centroids {
                    if h_c.len() == c.len() {
                        let sim = dot_product(&c, h_c);
                        if sim >= cal.assign_threshold
                            && best_target.as_ref().map(|(_, s)| sim > *s).unwrap_or(true)
                        {
                            best_target = Some((h_name.clone(), sim));
                        }
                    }
                }
                if let Some((target, _)) = best_target {
                    merge_map.insert(name.clone(), target.clone());
                    stream_merges.push(StreamMergeProposal {
                        from_topics: vec![name.clone()],
                        target_topic: target,
                        affected_count: cnt,
                        reason: "离线拼接碎片流并入语义一致的健康流".to_string(),
                        default_selected: true,
                        proposal_kind: "compound".to_string(),
                    });
                }
            }
        }

        // 计算单篇笔记相对某流的 Leave-One-Out 相似度（剥离自身向量防止 2~3 篇小流自相关失真）
        let loo_similarity = |note_vec: &[f32], topic: &str, note_is_member: bool| -> Option<f64> {
            let (sum_vec, total_w, member_cnt) = stream_vec_sums.get(topic)?;
            if sum_vec.len() != note_vec.len() || *total_w <= 0.0 {
                return None;
            }
            if note_is_member && *member_cnt >= 2 && *total_w > 1.05 {
                let mut loo = sum_vec.clone();
                for (dst, &x) in loo.iter_mut().zip(note_vec.iter()) {
                    *dst -= x;
                }
                l2_normalize(&mut loo);
                if dot_product(&loo, &loo) > 1e-10 {
                    return Some(dot_product(note_vec, &loo));
                }
            }
            healthy_centroids
                .get(topic)
                .map(|c| dot_product(note_vec, c))
        };

        // 为单篇笔记查最接近的 Top-K 健康流
        let top_healthy_matches = |note_vec: &[f32], k: usize| -> Vec<(String, f64)> {
            let mut scored: Vec<(String, f64)> = healthy_centroids
                .iter()
                .filter(|(_, c)| c.len() == note_vec.len())
                .map(|(name, c)| (name.clone(), dot_product(note_vec, c)))
                .collect();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            scored.truncate(k);
            scored
        };

        on_progress(ClassificationAuditProgress {
            stage: "auditing".to_string(),
            processed: 0,
            total: total_notes,
            message: "正在逐篇体检老文件分类健康度…".to_string(),
        });

        struct AuditCandidateDraft {
            note_id: String,
            title: String,
            snippet: String,
            llm_excerpt: String,
            old_topics: Vec<String>,
            local_new_topics: Vec<String>,
            change_kind: AuditChangeKind,
            local_reason: String,
            diagnostic: String,
            confidence: f64,
            suggested_candidates: Vec<String>,
            protected_topics: Vec<String>,
            forbidden_topics: Vec<String>,
            touches_imported: bool,
            has_audio: bool,
            needs_llm_review: bool,
        }

        let mut kept_count = 0usize;
        let mut drafts: Vec<AuditCandidateDraft> = Vec::new();
        // 记录原本就未分类、且初筛保持留白的活跃笔记，供阶段 5 待归类池聚团成流统一扫描
        let mut uncategorized_stay_pool: Vec<(String, String, String, String, Vec<String>)> =
            Vec::new();

        for (idx, note_row) in active_notes.iter().enumerate() {
            let id = &note_row.id;
            let title = &note_row.title;
            let summary = &note_row.summary;
            let excerpt = &note_row.excerpt;
            let raw_old_topics = &note_row.topics;
            let topic_sources = &note_row.topic_sources;
            let locked = &note_row.topics_locked;
            let has_audio = note_row.has_audio;
            if idx % 200 == 0 {
                on_progress(ClassificationAuditProgress {
                    stage: "auditing".to_string(),
                    processed: idx,
                    total: total_notes,
                    message: format!("正在体检 {}/{} 篇笔记…", idx, total_notes),
                });
            }

            let lower_text = format!("{}\n{}\n{}", title, summary, excerpt).to_lowercase();
            let (kw_includes, kw_excludes) =
                apply_keyword_rules(&lower_text, &store.keyword_rules, max_topics);

            let mut forbidden_set: HashSet<String> = store
                .note_rejected_topics
                .get(id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect();
            for ex in &kw_excludes {
                forbidden_set.insert(ex.clone());
            }
            let mut forbidden_vec: Vec<String> = forbidden_set.iter().cloned().collect();
            forbidden_vec.sort();

            // 规则 1：用户手动锁定的整篇笔记，除非在设置中明确开启「允许 AI 体检调整手动分类」，否则 100% 跳过不动
            if *locked && !cfg.audit_allow_modify_manual {
                continue;
            }

            // 按单个标签评估来源：Manual / Imported / Ai
            let mut manual_protected: Vec<String> = Vec::new();
            let mut imported_tags: HashSet<String> = HashSet::new();
            for raw in raw_old_topics {
                let norm = normalize_stream(raw, &merge_map);
                if norm.is_empty() {
                    continue;
                }
                let src = effective_topic_source(raw, topic_sources, *locked);
                match src {
                    TopicSource::Manual => {
                        if !cfg.audit_allow_modify_manual && !manual_protected.contains(&norm) {
                            manual_protected.push(norm);
                        }
                    }
                    TopicSource::Imported => {
                        if cfg.audit_treat_imported_as_manual {
                            if !manual_protected.contains(&norm) {
                                manual_protected.push(norm);
                            }
                        } else {
                            imported_tags.insert(norm);
                        }
                    }
                    TopicSource::Ai => {}
                }
            }

            // 确定性关键词 Include 规则命中项（排除被禁流）
            let mut forced_kw_includes: Vec<String> = Vec::new();
            for k in &kw_includes {
                let norm_k = normalize_stream(k, &merge_map);
                if !norm_k.is_empty()
                    && !forbidden_set.contains(&norm_k)
                    && !forced_kw_includes.contains(&norm_k)
                {
                    forced_kw_includes.push(norm_k);
                }
            }
            let mut protected_topics: Vec<String> = manual_protected.clone();
            for k in &forced_kw_includes {
                if !protected_topics.contains(k) {
                    protected_topics.push(k.clone());
                }
            }

            let note_vec_opt = id_to_vec_row.get(id).and_then(|&row| {
                if dims == 0 {
                    return None;
                }
                let slice = &vec_snapshot.data[row * dims..(row + 1) * dims];
                if dot_product(slice, slice) > 1e-10 {
                    Some(slice)
                } else {
                    None
                }
            });
            let snippet = if summary.trim().is_empty() {
                title.clone()
            } else {
                truncate_chars(summary.trim(), 90)
            };
            let llm_excerpt = if excerpt.trim().is_empty() {
                snippet.clone()
            } else {
                truncate_chars(excerpt.trim(), 320)
            };

            let top_matches: Vec<(String, f64)> = note_vec_opt
                .map(|v| top_healthy_matches(v, 4))
                .unwrap_or_default();
            let mut suggested_names: Vec<String> =
                top_matches.iter().map(|(n, _)| n.clone()).collect();
            suggested_names.retain(|n| !forbidden_set.contains(n));

            // 跨流项目专名探测（辅助新建/捞回具体项目）
            let mut matched_project_streams: Vec<(String, String)> = Vec::new();
            for (core_ent, proj_stream) in &project_entity_streams {
                if !forbidden_set.contains(proj_stream)
                    && contains_term_smart(&lower_text, core_ent)
                    && !matched_project_streams
                        .iter()
                        .any(|(_, s)| s == proj_stream)
                {
                    matched_project_streams.push((core_ent.clone(), proj_stream.clone()));
                }
            }
            for (_, proj_stream) in matched_project_streams.iter().rev() {
                suggested_names.retain(|n| n != proj_stream);
                suggested_names.insert(0, proj_stream.clone());
            }
            for k in forced_kw_includes.iter().rev() {
                suggested_names.retain(|n| n != k);
                suggested_names.insert(0, k.clone());
            }
            suggested_names.truncate(5);

            // 场景 A：当前未分类老笔记
            if raw_old_topics.is_empty() {
                if !forced_kw_includes.is_empty() {
                    drafts.push(AuditCandidateDraft {
                        note_id: id.clone(),
                        title: title.clone(),
                        snippet,
                        llm_excerpt,
                        old_topics: Vec::new(),
                        local_new_topics: forced_kw_includes.clone(),
                        change_kind: AuditChangeKind::AssignUncategorized,
                        local_reason: format!(
                            "命中自定义关键词规则，归入「{}」",
                            forced_kw_includes.join("、")
                        ),
                        diagnostic: "命中用户自定义关键词归类规则".to_string(),
                        confidence: 0.98,
                        suggested_candidates: suggested_names,
                        protected_topics,
                        forbidden_topics: forbidden_vec,
                        touches_imported: false,
                        has_audio,
                        needs_llm_review: false,
                    });
                    continue;
                }

                // 极短随手记直接归入「随手记」（仅无录音纯文本，含音频/逐字稿绝不归入随手记）
                if !has_audio
                    && cfg.short_note_fallback_mode != "uncategorized"
                    && !forbidden_set.contains("随手记")
                    && is_short_casual_note(title, &llm_excerpt)
                {
                    drafts.push(AuditCandidateDraft {
                        note_id: id.clone(),
                        title: title.clone(),
                        snippet,
                        llm_excerpt,
                        old_topics: Vec::new(),
                        local_new_topics: vec!["随手记".to_string()],
                        change_kind: AuditChangeKind::AssignUncategorized,
                        local_reason: "极短随手记，归入「随手记」".to_string(),
                        diagnostic: "极短未分类随手记，建议归入「随手记」".to_string(),
                        confidence: 0.85,
                        suggested_candidates: suggested_names,
                        protected_topics,
                        forbidden_topics: forbidden_vec,
                        touches_imported: false,
                        has_audio,
                        needs_llm_review: llm_client.is_some(),
                    });
                    continue;
                }

                // 先检查正文/标题是否通过词边界显式提及健康流或具体项目专名
                let mut direct_hits: Vec<String> = Vec::new();
                for (_, proj_stream) in &matched_project_streams {
                    if !direct_hits.contains(proj_stream) {
                        direct_hits.push(proj_stream.clone());
                    }
                }
                for h_name in &healthy_streams {
                    if direct_hits.len() >= 2 {
                        break;
                    }
                    if h_name.chars().count() >= 2
                        && !forbidden_set.contains(h_name)
                        && contains_term_smart(&lower_text, h_name)
                        && !direct_hits.contains(h_name)
                    {
                        direct_hits.push(h_name.clone());
                    }
                }
                if !direct_hits.is_empty() {
                    direct_hits.sort();
                    direct_hits.truncate(max_topics);
                    drafts.push(AuditCandidateDraft {
                        note_id: id.clone(),
                        title: title.clone(),
                        snippet,
                        llm_excerpt,
                        old_topics: Vec::new(),
                        local_new_topics: direct_hits.clone(),
                        change_kind: AuditChangeKind::AssignUncategorized,
                        local_reason: format!("内容明确提及健康流「{}」", direct_hits.join("、")),
                        diagnostic: "未分类笔记，标题/正文直接提及已有瀑布流".to_string(),
                        confidence: 0.88,
                        suggested_candidates: suggested_names,
                        protected_topics,
                        forbidden_topics: forbidden_vec,
                        touches_imported: false,
                        has_audio,
                        needs_llm_review: llm_client.is_some(),
                    });
                    continue;
                }

                if let Some((best_name, best_sim)) = top_matches
                    .iter()
                    .find(|(n, _)| !forbidden_set.contains(n))
                {
                    let second_sim = top_matches.get(1).map(|x| x.1).unwrap_or(0.0);
                    let strong_semantic = *best_sim >= cal.assign_threshold
                        && (*best_sim - second_sim >= cal.margin * 0.6
                            || *best_sim >= cal.assign_threshold + 0.08);
                    if strong_semantic {
                        drafts.push(AuditCandidateDraft {
                            note_id: id.clone(),
                            title: title.clone(),
                            snippet,
                            llm_excerpt,
                            old_topics: Vec::new(),
                            local_new_topics: vec![best_name.clone()],
                            change_kind: AuditChangeKind::AssignUncategorized,
                            local_reason: format!(
                                "未分类笔记与「{}」语义高度匹配（{:.0}%）",
                                best_name,
                                best_sim * 100.0
                            ),
                            diagnostic: format!("未分类笔记，语义高度接近「{}」", best_name),
                            confidence: (*best_sim).clamp(0.5, 0.96),
                            suggested_candidates: suggested_names,
                            protected_topics,
                            forbidden_topics: forbidden_vec,
                            touches_imported: false,
                            has_audio,
                            needs_llm_review: llm_client.is_some(),
                        });
                        continue;
                    } else if llm_client.is_some()
                        && title.chars().filter(|c| !c.is_whitespace()).count() >= 4
                    {
                        drafts.push(AuditCandidateDraft {
                            note_id: id.clone(),
                            title: title.clone(),
                            snippet,
                            llm_excerpt,
                            old_topics: Vec::new(),
                            local_new_topics: Vec::new(),
                            change_kind: AuditChangeKind::AssignUncategorized,
                            local_reason: "待复核未分类笔记".to_string(),
                            diagnostic: format!(
                                "未分类笔记，近邻为「{}」，请判断是否归入已有流或新建清晰瀑布流",
                                best_name
                            ),
                            confidence: *best_sim,
                            suggested_candidates: suggested_names,
                            protected_topics,
                            forbidden_topics: forbidden_vec,
                            touches_imported: false,
                            has_audio,
                            needs_llm_review: true,
                        });
                        continue;
                    }
                }
                uncategorized_stay_pool.push((
                    id.clone(),
                    title.clone(),
                    snippet,
                    llm_excerpt,
                    forbidden_vec,
                ));
                kept_count += 1;
                continue;
            }

            // 场景 B：已有分类的老笔记 —— 按单标签来源分级保护 + 确定性关键词规则 + 语义健康度体检
            let mut merged_topics: Vec<String> = Vec::new();
            let mut seen_merged: HashSet<String> = HashSet::new();
            let mut has_merge_rename = false;
            for raw in raw_old_topics {
                let norm = normalize_stream(raw, &merge_map);
                if norm != raw.trim() {
                    has_merge_rename = true;
                }
                if !norm.is_empty() && seen_merged.insert(norm.clone()) {
                    merged_topics.push(norm);
                }
            }

            // 确定性关键词规则是否产生必须变更（新增 Include 或移除非手动的 Exclude）
            let missing_kw_includes: Vec<String> = forced_kw_includes
                .iter()
                .filter(|k| !merged_topics.iter().any(|t| t == *k))
                .cloned()
                .collect();
            let kw_excluded_current: Vec<String> = merged_topics
                .iter()
                .filter(|t| {
                    forbidden_set.contains(*t) && !manual_protected.iter().any(|m| m == *t)
                })
                .cloned()
                .collect();

            let missing_project_streams: Vec<(String, String)> = matched_project_streams
                .iter()
                .filter(|(_, proj_stream)| !merged_topics.iter().any(|t| t == proj_stream))
                .cloned()
                .collect();

            let mut healthy_kept: Vec<String> = Vec::new();
            let mut suspect_tags: Vec<(String, String, bool)> = Vec::new(); // (tag, diagnostic, llm_only_suspect)
            let mut noise_tags: Vec<String> = Vec::new();
            let mut touches_imported = false;

            let best_alt = top_matches
                .iter()
                .find(|(n, _)| !forbidden_set.contains(n))
                .cloned();

            for tag in &merged_topics {
                // 优先级 1：用户手动标签（未开修改开关）绝对保护，绝不动
                if manual_protected.iter().any(|m| m == tag) {
                    healthy_kept.push(tag.clone());
                    continue;
                }

                // 优先级 2：确定性关键词排除规则或该篇负样本命中 -> 强制移出
                if kw_excluded_current.iter().any(|e| e == tag) {
                    if imported_tags.contains(tag) {
                        touches_imported = true;
                    }
                    suspect_tags.push((
                        tag.clone(),
                        format!("命中排除规则或历史负样本，移出「{}」", tag),
                        false,
                    ));
                    continue;
                }

                let is_imported = imported_tags.contains(tag);

                if !healthy_streams.contains(tag) {
                    if is_imported {
                        // 导入来源标签默认保留，不因仅 1 篇判为碎片噪声
                        healthy_kept.push(tag.clone());
                    } else {
                        noise_tags.push(tag.clone());
                    }
                    continue;
                }

                // 保护通道 1：正文/标题通过词边界显式提及流名、核心项目专名或已沉淀关键词；
                // 或该流是仅 1~2 篇的具体项目/客户流
                let direct_mention = tag.chars().count() >= 2 && contains_term_smart(&lower_text, tag);
                let core_ent_mention = stream_core_entity
                    .get(tag)
                    .map(|ent| contains_term_smart(&lower_text, ent))
                    .unwrap_or(false);
                let small_specific_project = stream_core_entity.contains_key(tag)
                    && stream_counts.get(tag).copied().unwrap_or(0) <= 2;
                let kw_mention = store
                    .topic_keywords
                    .get(tag)
                    .map(|kws| kws.iter().any(|kw| contains_term_smart(&lower_text, kw)))
                    .unwrap_or(false);
                if direct_mention || core_ent_mention || kw_mention || small_specific_project {
                    healthy_kept.push(tag.clone());
                    continue;
                }

                // 极短随手记检查：仅无录音纯文本，含音频/逐字稿绝不改归「随手记」
                if !has_audio
                    && !is_imported
                    && tag != "随手记"
                    && cfg.short_note_fallback_mode != "uncategorized"
                    && !forbidden_set.contains("随手记")
                    && llm_client.is_some()
                    && is_short_casual_note(title, &llm_excerpt)
                {
                    suspect_tags.push((
                        tag.clone(),
                        format!("内容极短似随手记，核实是否应从「{}」改归「随手记」", tag),
                        true,
                    ));
                    continue;
                }

                // 保护通道 2：质心与流名双重语义体检
                if let Some(nv) = note_vec_opt {
                    let is_noisy_large = noisy_large_streams.get(tag).copied();
                    let sim_self_opt = if is_noisy_large.is_some() {
                        healthy_centroids.get(tag).map(|c| dot_product(nv, c))
                    } else {
                        loo_similarity(nv, tag, true)
                    };

                    if let Some(sim_self) = sim_self_opt {
                        let much_better_alt = best_alt.as_ref().filter(|(alt_name, alt_sim)| {
                            alt_name != tag
                                && !merged_topics.iter().any(|t| t == alt_name)
                                && *alt_sim >= cal.assign_threshold
                                && (*alt_sim - sim_self) >= cal.margin
                        });
                        if let Some((alt_name, alt_sim)) = much_better_alt {
                            if is_imported {
                                touches_imported = true;
                            }
                            suspect_tags.push((
                                tag.clone(),
                                format!(
                                    "与当前流「{}」偏离（{:.0}%），更契合「{}」（{:.0}%）",
                                    tag,
                                    sim_self * 100.0,
                                    alt_name,
                                    alt_sim * 100.0
                                ),
                                false,
                            ));
                            continue;
                        }

                        if sim_self < cal.suspect_threshold {
                            if is_imported {
                                touches_imported = true;
                            }
                            suspect_tags.push((
                                tag.clone(),
                                format!(
                                    "与当前流「{}」内容相关性极低（{:.0}%）",
                                    tag,
                                    sim_self * 100.0
                                ),
                                false,
                            ));
                            continue;
                        }

                        // 黑洞混杂大流专属校验（仅针对非导入的 AI 标签）：
                        // 当成员数 <= 80 且有云端 LLM 时，把未直接提及流名的 AI 成员全量送 LLM 彻底拆清；
                        // 超过 80 篇的大流则按流名相似度下限筛选离群项，兼顾万篇规模耗时。
                        if !is_imported {
                            if let Some(name_floor) = is_noisy_large {
                                if llm_client.is_some() && cfg.audit_split_mixed_streams {
                                    let stream_size = stream_counts.get(tag).copied().unwrap_or(0);
                                    let sim_name = topic_name_vecs
                                        .get(tag)
                                        .map(|nv_name| dot_product(nv, nv_name))
                                        .unwrap_or(sim_self);
                                    if stream_size <= 80
                                        || sim_name < name_floor
                                        || sim_self < cal.stay_threshold
                                    {
                                        suspect_tags.push((
                                            tag.clone(),
                                            format!(
                                                "所在大流「{}」较混杂，请核实本笔记是否真正属于「{}」（若属独立客户/项目/CRM产品/工具请拆出或建新流）",
                                                tag, tag
                                            ),
                                            true,
                                        ));
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }

                // 轻度灰区：遵循「对的不动、宁稳勿乱」，保守保留
                healthy_kept.push(tag.clone());
            }

            // 命中确定性关键词 Include 规则（且尚未挂上），立即生成变更（优先于一切 AI 猜测）
            if suspect_tags.is_empty() && noise_tags.is_empty() && !missing_kw_includes.is_empty() {
                let mut local_next = merged_topics.clone();
                for k in &missing_kw_includes {
                    if !local_next.contains(k) {
                        local_next.insert(0, k.clone());
                    }
                }
                local_next.truncate(max_topics);
                drafts.push(AuditCandidateDraft {
                    note_id: id.clone(),
                    title: title.clone(),
                    snippet,
                    llm_excerpt,
                    old_topics: raw_old_topics.clone(),
                    local_new_topics: local_next,
                    change_kind: AuditChangeKind::FixMisplaced,
                    local_reason: format!(
                        "命中自定义关键词规则，补充归入「{}」",
                        missing_kw_includes.join("、")
                    ),
                    diagnostic: format!(
                        "命中用户自定义关键词规则，必须归入「{}」",
                        missing_kw_includes.join("、")
                    ),
                    confidence: 0.98,
                    suggested_candidates: suggested_names,
                    protected_topics,
                    forbidden_topics: forbidden_vec,
                    touches_imported,
                    has_audio,
                    needs_llm_review: false,
                });
                continue;
            }

            // 若当前标签都未触发噪声/错配，但正文明确提及另一个具体项目流，发起跨流项目归拢复核
            if suspect_tags.is_empty() && noise_tags.is_empty() && !missing_project_streams.is_empty()
            {
                let (core_ent, proj_stream) = &missing_project_streams[0];
                let mut local_next = merged_topics.clone();
                if !local_next.contains(proj_stream) {
                    if local_next.len() >= max_topics {
                        local_next.pop();
                    }
                    local_next.insert(0, proj_stream.clone());
                }
                local_next.truncate(max_topics);
                drafts.push(AuditCandidateDraft {
                    note_id: id.clone(),
                    title: title.clone(),
                    snippet,
                    llm_excerpt,
                    old_topics: raw_old_topics.clone(),
                    local_new_topics: local_next,
                    change_kind: AuditChangeKind::FixMisplaced,
                    local_reason: format!(
                        "内容明确提及「{}」，建议归拢至项目流「{}」",
                        core_ent, proj_stream
                    ),
                    diagnostic: format!(
                        "标题/正文明确提及已有项目流「{}」（关键词「{}」），请确认是否改归该项目流",
                        proj_stream, core_ent
                    ),
                    confidence: 0.88,
                    suggested_candidates: suggested_names,
                    protected_topics,
                    forbidden_topics: forbidden_vec,
                    touches_imported,
                    has_audio,
                    needs_llm_review: llm_client.is_some(),
                });
                continue;
            }

            // 全部标签均健康：
            // 1) 若属于历史多流旧笔记（> 1 个流），按单流极简原则提出收敛为唯一主瀑布流的建议；
            // 2) 若仅需流名同义归一化，输出 MergeStream；
            // 3) 否则 100% 保持不动（Stay）！
            if suspect_tags.is_empty() && noise_tags.is_empty() {
                if merged_topics.len() > max_topics {
                    // 挑选唯一主瀑布流：受保护手动流优先 > 关键词规则流 > 语义匹配度最高/原主流
                    let primary = manual_protected
                        .first()
                        .cloned()
                        .or_else(|| forced_kw_includes.first().cloned())
                        .or_else(|| {
                            if let Some(nv) = note_vec_opt {
                                merged_topics
                                    .iter()
                                    .max_by(|a, b| {
                                        let sa = loo_similarity(nv, a, true).unwrap_or(-1.0);
                                        let sb = loo_similarity(nv, b, true).unwrap_or(-1.0);
                                        sa.total_cmp(&sb)
                                    })
                                    .cloned()
                            } else {
                                merged_topics.first().cloned()
                            }
                        })
                        .unwrap_or_else(|| merged_topics[0].clone());
                    let dropped: Vec<String> = merged_topics
                        .iter()
                        .filter(|t| *t != &primary)
                        .cloned()
                        .collect();
                    let dropped_touches_imported =
                        dropped.iter().any(|t| imported_tags.contains(t));
                    let local_next = vec![primary.clone()];
                    drafts.push(AuditCandidateDraft {
                        note_id: id.clone(),
                        title: title.clone(),
                        snippet,
                        llm_excerpt,
                        old_topics: raw_old_topics.clone(),
                        local_new_topics: local_next,
                        change_kind: AuditChangeKind::RemoveNoiseTag,
                        local_reason: format!(
                            "按单流原则收敛为主瀑布流「{}」，移出多余流「{}」",
                            primary,
                            dropped.join("、")
                        ),
                        diagnostic: format!(
                            "历史多流笔记包含「{}」，请按单流原则仅保留 1 个最核心主瀑布流",
                            merged_topics.join("、")
                        ),
                        confidence: 0.86,
                        suggested_candidates: suggested_names,
                        protected_topics,
                        forbidden_topics: forbidden_vec,
                        touches_imported: touches_imported || dropped_touches_imported,
                        has_audio,
                        needs_llm_review: llm_client.is_some() && manual_protected.is_empty(),
                    });
                } else if has_merge_rename && merged_topics != *raw_old_topics {
                    drafts.push(AuditCandidateDraft {
                        note_id: id.clone(),
                        title: title.clone(),
                        snippet,
                        llm_excerpt,
                        old_topics: raw_old_topics.clone(),
                        local_new_topics: merged_topics,
                        change_kind: AuditChangeKind::MergeStream,
                        local_reason: "同义/碎片瀑布流名称归一化合并".to_string(),
                        diagnostic: "仅流名同义归一化".to_string(),
                        confidence: 0.95,
                        suggested_candidates: suggested_names,
                        protected_topics,
                        forbidden_topics: forbidden_vec,
                        touches_imported: false,
                        has_audio,
                        needs_llm_review: false,
                    });
                } else {
                    kept_count += 1;
                }
                continue;
            }

            // 存在错配标签或噪声碎片标签 -> 构造本地候选修复方案并送 LLM 精审
            let all_suspects_llm_only = noise_tags.is_empty()
                && missing_kw_includes.is_empty()
                && kw_excluded_current.is_empty()
                && !suspect_tags.is_empty()
                && suspect_tags.iter().all(|s| s.2);
            let mut local_next = healthy_kept.clone();
            for k in &missing_kw_includes {
                if !local_next.contains(k) {
                    local_next.insert(0, k.clone());
                }
            }

            let (kind, reason, diag, conf) = if all_suspects_llm_only
                && missing_project_streams.is_empty()
            {
                local_next = raw_old_topics.clone();
                let d = suspect_tags
                    .first()
                    .map(|(_, why, _)| why.clone())
                    .unwrap_or_else(|| "所在大流较混杂，待核实是否匹配".to_string());
                (
                    AuditChangeKind::FixMisplaced,
                    "待云端复核是否错归大流".to_string(),
                    d,
                    0.70,
                )
            } else if !missing_project_streams.is_empty() && healthy_kept.is_empty() {
                let (core_ent, proj_stream) = &missing_project_streams[0];
                if !local_next.contains(proj_stream) {
                    local_next.push(proj_stream.clone());
                }
                let r = format!(
                    "内容明确提及「{}」，纠正归入项目流「{}」",
                    core_ent, proj_stream
                );
                let d = format!(
                    "原分类偏离，且正文明确提及已有项目流「{}」（关键词「{}」）",
                    proj_stream, core_ent
                );
                (AuditChangeKind::FixMisplaced, r, d, 0.90)
            } else if !healthy_kept.is_empty() {
                let bad_names: Vec<String> = suspect_tags
                    .iter()
                    .map(|(t, _, _)| t.clone())
                    .chain(noise_tags.iter().cloned())
                    .collect();
                let r = if !suspect_tags.is_empty() {
                    format!("保留匹配流，移除不相关的副流「{}」", bad_names.join("、"))
                } else {
                    format!("清理碎片/泛词副流「{}」", bad_names.join("、"))
                };
                let d = suspect_tags
                    .first()
                    .map(|(_, why, _)| why.clone())
                    .unwrap_or_else(|| format!("包含非健康碎片副流「{}」", bad_names.join("、")));
                (AuditChangeKind::RemoveNoiseTag, r, d, 0.82)
            } else if let Some((alt_name, alt_sim)) = best_alt
                .as_ref()
                .filter(|(n, s)| *s >= cal.assign_threshold && !raw_old_topics.iter().any(|old| old == n))
            {
                if !local_next.contains(alt_name) {
                    local_next.push(alt_name.clone());
                }
                let r = format!(
                    "原分类与内容不匹配，纠正归入「{}」（{:.0}%）",
                    alt_name,
                    alt_sim * 100.0
                );
                let d = suspect_tags
                    .first()
                    .map(|(_, why, _)| why.clone())
                    .unwrap_or_else(|| format!("原分类为碎片/泛词流，语义高度匹配「{}」", alt_name));
                (
                    AuditChangeKind::FixMisplaced,
                    r,
                    d,
                    (*alt_sim).clamp(0.65, 0.95),
                )
            } else if !noise_tags.is_empty() {
                let r = format!(
                    "清理无效碎片/泛词流「{}」，暂留「全部」等待同类积累",
                    noise_tags.join("、")
                );
                let d = format!("当前仅挂碎片/泛词流「{}」", noise_tags.join("、"));
                (AuditChangeKind::RemoveNoiseTag, r, d, 0.72)
            } else {
                let d = suspect_tags
                    .first()
                    .map(|(_, why, _)| why.clone())
                    .unwrap_or_else(|| "与当前分类相关性偏低".to_string());
                let r = format!("移除明显不匹配的错分类「{}」", raw_old_topics.join("、"));
                (AuditChangeKind::FixMisplaced, r, d, 0.65)
            };

            local_next.truncate(max_topics);

            drafts.push(AuditCandidateDraft {
                note_id: id.clone(),
                title: title.clone(),
                snippet,
                llm_excerpt,
                old_topics: raw_old_topics.clone(),
                local_new_topics: local_next,
                change_kind: kind,
                local_reason: reason,
                diagnostic: diag,
                confidence: conf,
                suggested_candidates: suggested_names,
                protected_topics,
                forbidden_topics: forbidden_vec,
                touches_imported,
                has_audio,
                needs_llm_review: llm_client.is_some(),
            });
        }

        // 4. 若配置云端 LLM，对筛出的可疑项分批精准复核（上限 150 篇，与新笔记共享同一四分支规则内核）
        let mut used_llm = false;
        let mut llm_decision_map: HashMap<String, crate::llm::AuditLlmDecision> = HashMap::new();
        let mut healthy_ctx_for_stage5: Vec<CandidateStreamContext> = Vec::new();
        if let Some(client) = llm_client.as_ref() {
            let mut review_indices: Vec<usize> = drafts
                .iter()
                .enumerate()
                .filter(|(_, d)| d.needs_llm_review)
                .map(|(i, _)| i)
                .collect();
            review_indices.sort_by_key(|&i| match drafts[i].change_kind {
                AuditChangeKind::FixMisplaced => 0u8,
                AuditChangeKind::RemoveNoiseTag => 1u8,
                AuditChangeKind::AssignUncategorized => 2u8,
                AuditChangeKind::MergeStream => 3u8,
            });
            review_indices.truncate(150);

            let mut healthy_list: Vec<String> = healthy_streams.iter().cloned().collect();
            healthy_list.sort_by(|a, b| {
                pinned_set
                    .contains(b)
                    .cmp(&pinned_set.contains(a))
                    .then_with(|| {
                        store
                            .stream_descriptions
                            .contains_key(b)
                            .cmp(&store.stream_descriptions.contains_key(a))
                    })
                    .then_with(|| {
                        stream_core_entity
                            .contains_key(b)
                            .cmp(&stream_core_entity.contains_key(a))
                    })
                    .then_with(|| {
                        stream_counts
                            .get(b)
                            .copied()
                            .unwrap_or(0)
                            .cmp(&stream_counts.get(a).copied().unwrap_or(0))
                    })
                    .then_with(|| a.cmp(b))
            });
            healthy_list.truncate(40);

            let pick_pure_sample_titles = |stream_name: &str| -> Vec<String> {
                let Some(m_indices) = stream_members.get(stream_name) else {
                    return Vec::new();
                };
                let centroid_opt = healthy_centroids.get(stream_name);
                let name_vec_opt = topic_name_vecs.get(stream_name);
                let stream_lc = stream_name.to_lowercase();
                let mut scored: Vec<(f64, String)> = Vec::new();
                for &m_idx in m_indices {
                    let m_row = &active_notes[m_idx];
                    let trimmed = m_row.title.trim();
                    if trimmed.is_empty() || trimmed == "未命名" || trimmed == "随手记" {
                        continue;
                    }
                    let is_user_src = matches!(
                        effective_topic_source(stream_name, &m_row.topic_sources, m_row.topics_locked),
                        TopicSource::Manual | TopicSource::Imported
                    );
                    let mut score = if is_user_src { 0.35 } else { 0.0 };
                    if trimmed.to_lowercase().contains(&stream_lc) {
                        score += 0.25;
                    }
                    if trimmed.chars().all(|c| {
                        c.is_ascii_digit() || matches!(c, '.' | '-' | '/' | '\'' | ' ')
                    }) {
                        score -= 0.25;
                    }
                    if dims > 0 {
                        if let Some(&row) = id_to_vec_row.get(&m_row.id) {
                            let nv = &vec_snapshot.data[row * dims..(row + 1) * dims];
                            if dot_product(nv, nv) > 1e-10 {
                                if let Some(c) = centroid_opt {
                                    score += 0.50 * dot_product(nv, c);
                                }
                                if let Some(nv_name) = name_vec_opt {
                                    score += 0.50 * dot_product(nv, nv_name);
                                }
                            }
                        }
                    }
                    scored.push((score, trimmed.to_string()));
                }
                scored.sort_by(|a, b| b.0.total_cmp(&a.0));
                let mut out = Vec::new();
                let mut seen_t = HashSet::new();
                for (_, t) in scored {
                    if seen_t.insert(t.clone()) {
                        out.push(t);
                        if out.len() >= 3 {
                            break;
                        }
                    }
                }
                out
            };

            let healthy_ctx: Vec<CandidateStreamContext> = healthy_list
                .into_iter()
                .map(|name| CandidateStreamContext {
                    note_count: stream_counts.get(&name).copied().unwrap_or(0),
                    pinned: pinned_set.contains(&name),
                    sample_titles: pick_pure_sample_titles(&name),
                    description: store.stream_descriptions.get(&name).cloned(),
                    name,
                })
                .collect();
            healthy_ctx_for_stage5 = healthy_ctx.clone();

            if !review_indices.is_empty() {
                on_progress(ClassificationAuditProgress {
                    stage: "llm_review".to_string(),
                    processed: 0,
                    total: review_indices.len(),
                    message: format!(
                        "云端 LLM 正在精准复核 {} 篇疑似错配/待归类笔记（其余 {} 篇已确认健康不动）…",
                        review_indices.len(),
                        kept_count
                    ),
                });

                let review_items: Vec<AuditLlmReviewItem> = review_indices
                    .iter()
                    .map(|&i| {
                        let d = &drafts[i];
                        let diag = if d.title.starts_with("会议记录") || d.title.starts_with("会议纪要") {
                            format!("{}（注：标题标明这是一篇会议记录，如属常规会议请归入「会议纪要」）", d.diagnostic)
                        } else {
                            d.diagnostic.clone()
                        };
                        AuditLlmReviewItem {
                            note_id: d.note_id.clone(),
                            title: d.title.clone(),
                            excerpt: d.llm_excerpt.clone(),
                            current_topics: d.old_topics.clone(),
                            diagnostic: diag,
                            suggested_candidates: d.suggested_candidates.clone(),
                            protected_topics: d.protected_topics.clone(),
                            forbidden_topics: d.forbidden_topics.clone(),
                        }
                    })
                    .collect();

                match client.review_audit_candidates_batch(
                    &review_items,
                    &healthy_ctx,
                    &cfg.pinned_streams,
                    &policy,
                ) {
                    Ok(decisions) => {
                        if !decisions.is_empty() {
                            used_llm = true;
                            for dec in decisions {
                                llm_decision_map.insert(dec.note_id.clone(), dec);
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[mote-audit] LLM batch review failed, falling back to local audit suggestions: {}",
                            err
                        );
                    }
                }
            }
        }

        // 5. 汇总逐篇结果，并对落入「空分类」的待归类池执行阶段 5：极短归「随手记」+ 高纯度聚团自动发现新流
        let mut canonical_existing_map: HashMap<String, String> = HashMap::new();
        let mut existing_stream_set: HashSet<String> = HashSet::new();
        for h in healthy_streams.iter().chain(raw_stream_counts.keys()) {
            existing_stream_set.insert(h.clone());
            canonical_existing_map
                .entry(canonical_topic_key(h))
                .or_insert_with(|| h.clone());
        }

        struct PendingChangeMeta {
            change: NoteClassificationChange,
            llm_excerpt: String,
            forbidden: HashSet<String>,
        }

        let mut pending_changes: Vec<PendingChangeMeta> = Vec::new();
        for draft in drafts {
            let forbidden_set: HashSet<String> = draft.forbidden_topics.iter().cloned().collect();
            let (mut final_topics, final_reason, final_kind, final_conf) =
                if let Some(dec) = llm_decision_map.remove(&draft.note_id) {
                    if dec.keep_original {
                        kept_count += 1;
                        continue;
                    }
                    let aligned: Vec<String> = dec
                        .topics
                        .into_iter()
                        .map(|t| {
                            let k = canonical_topic_key(&t);
                            canonical_existing_map.get(&k).cloned().unwrap_or(t)
                        })
                        .collect();
                    let mut norm = normalize_topics(&aligned, &store);
                    // 二次硬兜底：受保护标签必留（按原主流顺序前置，绝不倒序顶掉主流）、禁止标签必删
                    norm.retain(|t| !forbidden_set.contains(t));
                    for prot in draft.protected_topics.iter().rev() {
                        norm.retain(|t| t != prot);
                        norm.insert(0, prot.clone());
                    }
                    norm.truncate(max_topics);
                    if norm == draft.old_topics {
                        kept_count += 1;
                        continue;
                    }
                    let kind = if draft.old_topics.is_empty() {
                        AuditChangeKind::AssignUncategorized
                    } else if !norm.is_empty()
                        && norm.iter().all(|t| draft.old_topics.contains(t))
                        && norm.len() < draft.old_topics.len()
                    {
                        AuditChangeKind::RemoveNoiseTag
                    } else {
                        AuditChangeKind::FixMisplaced
                    };
                    let reason = if dec.reason.is_empty() {
                        draft.local_reason
                    } else {
                        dec.reason
                    };
                    (norm, reason, kind, 0.92)
                } else {
                    if draft.local_new_topics == draft.old_topics {
                        kept_count += 1;
                        continue;
                    }
                    let mut local = draft.local_new_topics;
                    local.retain(|t| !forbidden_set.contains(t));
                    for prot in draft.protected_topics.iter().rev() {
                        local.retain(|t| t != prot);
                        local.insert(0, prot.clone());
                    }
                    local.truncate(max_topics);
                    if local == draft.old_topics {
                        kept_count += 1;
                        continue;
                    }
                    (local, draft.local_reason, draft.change_kind, draft.confidence)
                };

            // 若仍落入空分类且属于无录音的极短随手记（且用户未改为留白模式），直接归入「随手记」
            let mut final_reason_mut = final_reason;
            if final_topics.is_empty()
                && !draft.has_audio
                && cfg.short_note_fallback_mode != "uncategorized"
                && !forbidden_set.contains("随手记")
                && is_short_casual_note(&draft.title, &draft.llm_excerpt)
            {
                final_topics.push("随手记".to_string());
                final_reason_mut = "极短随手记，归入「随手记」".to_string();
            }

            pending_changes.push(PendingChangeMeta {
                change: NoteClassificationChange {
                    note_id: draft.note_id,
                    title: draft.title,
                    snippet: draft.snippet,
                    old_topics: draft.old_topics,
                    new_topics: final_topics,
                    change_kind: final_kind,
                    reason: final_reason_mut,
                    confidence: final_conf,
                    default_selected: !draft.touches_imported,
                    is_new_stream: false,
                    new_stream_names: Vec::new(),
                    touches_imported: draft.touches_imported,
                },
                llm_excerpt: draft.llm_excerpt,
                forbidden: forbidden_set,
            });
        }

        // 阶段 5：待归类池自动聚团成流（Emerging Stream Discovery）
        // 汇总所有落入空分类 [] 的笔记（含从大流清出的 + 原先未分类留白的），
        // 用本地向量做高纯度凝聚聚类，对 >= 2 篇的明确同类团一次性由云端 LLM 统一命名。
        if cfg.auto_create_stream_enabled && dims > 0 {
            if let Some(client) = llm_client.as_ref() {
                enum PoolSource {
                    ExistingChange(usize),
                    UncategorizedStay(usize),
                }
                let mut pool: Vec<(PoolSource, String, String, Vec<f32>)> = Vec::new();
                for (ci, pm) in pending_changes.iter().enumerate() {
                    if !pm.change.new_topics.is_empty() {
                        continue;
                    }
                    if let Some(&row) = id_to_vec_row.get(&pm.change.note_id) {
                        let slice = &vec_snapshot.data[row * dims..(row + 1) * dims];
                        if dot_product(slice, slice) > 1e-10 {
                            pool.push((
                                PoolSource::ExistingChange(ci),
                                pm.change.title.clone(),
                                pm.llm_excerpt.clone(),
                                slice.to_vec(),
                            ));
                        }
                    }
                }
                for (ui, (uid, utitle, _usnip, uexc, _uforb)) in
                    uncategorized_stay_pool.iter().enumerate()
                {
                    if let Some(&row) = id_to_vec_row.get(uid) {
                        let slice = &vec_snapshot.data[row * dims..(row + 1) * dims];
                        if dot_product(slice, slice) > 1e-10 {
                            pool.push((
                                PoolSource::UncategorizedStay(ui),
                                utitle.clone(),
                                uexc.clone(),
                                slice.to_vec(),
                            ));
                        }
                    }
                }

                if pool.len() >= 2 {
                    let cluster_threshold = cal.assign_threshold.max(0.55);
                    let mut clusters: Vec<(Vec<usize>, Vec<f32>)> = Vec::new();
                    for (p_idx, (_, _, _, pvec)) in pool.iter().enumerate() {
                        let mut best_c: Option<(usize, f64)> = None;
                        for (c_idx, (_, centroid)) in clusters.iter().enumerate() {
                            let sim = dot_product(pvec, centroid);
                            if sim >= cluster_threshold
                                && best_c.map(|(_, s)| sim > s).unwrap_or(true)
                            {
                                best_c = Some((c_idx, sim));
                            }
                        }
                        if let Some((c_idx, _)) = best_c {
                            clusters[c_idx].0.push(p_idx);
                            let mut sum = vec![0.0f32; dims];
                            for &member_p in &clusters[c_idx].0 {
                                for (dst, &x) in sum.iter_mut().zip(pool[member_p].3.iter()) {
                                    *dst += x;
                                }
                            }
                            l2_normalize(&mut sum);
                            clusters[c_idx].1 = sum;
                        } else {
                            clusters.push((vec![p_idx], pvec.clone()));
                        }
                    }

                    let multi_clusters: Vec<Vec<usize>> = clusters
                        .into_iter()
                        .map(|(members, _)| members)
                        .filter(|m| m.len() >= 2)
                        .take(12)
                        .collect();

                    if !multi_clusters.is_empty() {
                        on_progress(ClassificationAuditProgress {
                            stage: "discovering_streams".to_string(),
                            processed: 0,
                            total: multi_clusters.len(),
                            message: format!(
                                "正在为 {} 组同类待归类笔记评估新建瀑布流…",
                                multi_clusters.len()
                            ),
                        });

                        let cluster_samples: Vec<Vec<String>> = multi_clusters
                            .iter()
                            .map(|members| {
                                members
                                    .iter()
                                    .take(6)
                                    .map(|&pi| {
                                        format!(
                                            "{}：{}",
                                            truncate_chars(&pool[pi].1, 24),
                                            truncate_chars(&pool[pi].2, 60)
                                        )
                                    })
                                    .collect()
                            })
                            .collect();

                        if let Ok(cluster_names) = client.name_emerging_clusters_batch(
                            &cluster_samples,
                            &healthy_ctx_for_stage5,
                            &policy,
                        ) {
                            used_llm = true;
                            for (members, opt_name) in
                                multi_clusters.into_iter().zip(cluster_names.into_iter())
                            {
                                let Some(raw_name) = opt_name else {
                                    continue;
                                };
                                let clean = raw_name.trim().trim_start_matches('#').trim();
                                if clean.is_empty()
                                    || is_placeholder_topic(clean)
                                    || is_generic_topic_name(clean)
                                    || is_offline_compound_topic_name(clean)
                                {
                                    continue;
                                }
                                let key = canonical_topic_key(clean);
                                let resolved_name = canonical_existing_map
                                    .get(&key)
                                    .cloned()
                                    .unwrap_or_else(|| resolve_topic_alias(clean, &store).to_string());
                                let cluster_len = members.len();
                                for pi in members {
                                    match pool[pi].0 {
                                        PoolSource::ExistingChange(ci) => {
                                            let pm = &mut pending_changes[ci];
                                            if !pm.forbidden.contains(&resolved_name) {
                                                pm.change.new_topics = vec![resolved_name.clone()];
                                                pm.change.reason = format!(
                                                    "同类聚团发现新瀑布流「{}」（共 {} 篇）",
                                                    resolved_name, cluster_len
                                                );
                                            }
                                        }
                                        PoolSource::UncategorizedStay(ui) => {
                                            let (ref uid, ref utitle, ref usnip, ref uexc, ref uforb) =
                                                uncategorized_stay_pool[ui];
                                            if !uforb.contains(&resolved_name) {
                                                kept_count = kept_count.saturating_sub(1);
                                                pending_changes.push(PendingChangeMeta {
                                                    change: NoteClassificationChange {
                                                        note_id: uid.clone(),
                                                        title: utitle.clone(),
                                                        snippet: usnip.clone(),
                                                        old_topics: Vec::new(),
                                                        new_topics: vec![resolved_name.clone()],
                                                        change_kind:
                                                            AuditChangeKind::AssignUncategorized,
                                                        reason: format!(
                                                            "同类聚团发现新瀑布流「{}」（共 {} 篇）",
                                                            resolved_name, cluster_len
                                                        ),
                                                        confidence: 0.88,
                                                        default_selected: true,
                                                        is_new_stream: false,
                                                        new_stream_names: Vec::new(),
                                                        touches_imported: false,
                                                    },
                                                    llm_excerpt: uexc.clone(),
                                                    forbidden: uforb.iter().cloned().collect(),
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 统一标注哪些变更引入了库中尚不存在的新流（供前端渲染「新流」徽章）
        let mut final_changes: Vec<NoteClassificationChange> =
            Vec::with_capacity(pending_changes.len());
        for mut pm in pending_changes {
            let new_names: Vec<String> = pm
                .change
                .new_topics
                .iter()
                .filter(|t| !existing_stream_set.contains(*t))
                .cloned()
                .collect();
            pm.change.is_new_stream = !new_names.is_empty();
            pm.change.new_stream_names = new_names;
            final_changes.push(pm.change);
        }

        // 按优先级排序：错配纠正 → 清除噪声副流 → 新归类 → 同义合并
        final_changes.sort_by(|a, b| {
            let rank = |k: AuditChangeKind| match k {
                AuditChangeKind::FixMisplaced => 0u8,
                AuditChangeKind::RemoveNoiseTag => 1u8,
                AuditChangeKind::AssignUncategorized => 2u8,
                AuditChangeKind::MergeStream => 3u8,
            };
            rank(a.change_kind)
                .cmp(&rank(b.change_kind))
                .then_with(|| b.confidence.total_cmp(&a.confidence))
                .then_with(|| a.note_id.cmp(&b.note_id))
        });

        let fix_misplaced_count = final_changes
            .iter()
            .filter(|c| c.change_kind == AuditChangeKind::FixMisplaced)
            .count();
        let remove_noise_count = final_changes
            .iter()
            .filter(|c| c.change_kind == AuditChangeKind::RemoveNoiseTag)
            .count();
        let assign_uncategorized_count = final_changes
            .iter()
            .filter(|c| c.change_kind == AuditChangeKind::AssignUncategorized)
            .count();
        let merge_streams_count = stream_merges.len();

        on_progress(ClassificationAuditProgress {
            stage: "done".to_string(),
            processed: total_notes,
            total: total_notes,
            message: format!(
                "体检完成：保持不变 {} 篇，建议优化 {} 篇",
                kept_count,
                final_changes.len()
            ),
        });

        Ok(ClassificationAuditReport {
            audit_id,
            generated_at: Local::now(),
            summary: ClassificationAuditSummary {
                total_notes,
                locked_count,
                kept_count,
                fix_misplaced_count,
                remove_noise_count,
                assign_uncategorized_count,
                merge_streams_count,
                used_llm,
                model_engine: self.embedder.model_id().to_string(),
            },
            stream_merges,
            changes: final_changes,
        })
    }

    /// 应用用户确认的分类体检变更账单（零重算向量、支持重启后一键完整无损撤销）。
    pub fn apply_classification_audit(
        &self,
        audit_id: &str,
        changes: &[ApplyAuditNoteChange],
        stream_merges: &[StreamMergeProposal],
    ) -> Result<ApplyAuditResult> {
        self.apply_classification_audit_with_pins(audit_id, changes, stream_merges, None)
    }

    /// 应用用户确认的分类体检变更账单（附带当前置顶流快照供撤销时完整恢复）：
    /// - 体检应用写入的新标签来源仍记为 `TopicSource::Ai`（保留未改动的手动/导入标签原来源）；
    /// - 若开启 `audit_allow_modify_manual` 替换了原手动锁定流，同步解除 `topics_locked = false` 避免矛盾态；
    /// - 勾选的流合并/旧编号规范化提案会同步迁移全部关联笔记、别名表、流说明、关键词规则与负样本，并全部纳入撤销快照。
    pub fn apply_classification_audit_with_pins(
        &self,
        audit_id: &str,
        changes: &[ApplyAuditNoteChange],
        stream_merges: &[StreamMergeProposal],
        current_pinned_streams: Option<&[String]>,
    ) -> Result<ApplyAuditResult> {
        let store_snapshot = self.load_taxonomy_cached()?;
        let old_aliases = store_snapshot.aliases.clone();
        let old_stream_descriptions = store_snapshot.stream_descriptions.clone();
        let old_keyword_rules = store_snapshot.keyword_rules.clone();

        let mut updated_notes = 0usize;
        let mut skipped_changed_notes = 0usize;
        let mut undo_entries: Vec<AuditUndoEntry> = Vec::with_capacity(changes.len());
        let mut touched_note_ids: HashSet<String> = HashSet::new();

        // 先构造本次用户勾选的合并/规范化映射表，便于同步归一化
        let mut merge_mapping: HashMap<String, String> = HashMap::new();
        for merge in stream_merges {
            let target = merge.target_topic.trim();
            if target.is_empty() || is_placeholder_topic(target) {
                continue;
            }
            for from in &merge.from_topics {
                let f = from.trim();
                if !f.is_empty() && f != target {
                    merge_mapping.insert(f.to_string(), target.to_string());
                }
            }
        }

        for item in changes {
            if validate_note_id(&item.note_id).is_err() {
                continue;
            }
            let _guard = self.lock_note(&item.note_id);
            let Ok(mut note) = self.get_note(&item.note_id) else {
                skipped_changed_notes += 1;
                continue;
            };
            // 若体检后用户已改动过该笔记分类，严格跳过绝不覆盖
            if note.meta.topics != item.old_topics {
                skipped_changed_notes += 1;
                continue;
            }

            let old_topics = note.meta.topics.clone();
            let old_sources = note.meta.topic_sources.clone();
            let old_locked = note.meta.topics_locked;

            let mapped_new: Vec<String> = item
                .new_topics
                .iter()
                .map(|t| merge_mapping.get(t).cloned().unwrap_or_else(|| t.clone()))
                .collect();
            // 单流极简原则：严格截断为最多 1 个主瀑布流
            let mut normalized = normalize_topics(&mapped_new, &store_snapshot);
            normalized.truncate(1);
            note.meta.topics = normalized;

            // 保留原有未动标签的来源；体检新增/替换的标签来源记为 Ai（不冻结）
            let mut next_sources = BTreeMap::new();
            for t in &note.meta.topics {
                let src = if old_topics.iter().any(|o| o == t) {
                    effective_topic_source(t, &old_sources, old_locked)
                } else {
                    TopicSource::Ai
                };
                next_sources.insert(t.clone(), src);
            }
            note.meta.topic_sources = next_sources;

            // 若原本锁定的手动流已被 AI 体检替换或清空，同步解锁 topics_locked，杜绝 locked=true + source=Ai 矛盾态
            if old_locked {
                let has_manual = note.meta.topics.iter().any(|t| {
                    note.meta.topic_sources.get(t).copied() == Some(TopicSource::Manual)
                });
                if !has_manual {
                    note.meta.topics_locked = false;
                }
            }

            // 录音单流兜底（严格尊重笔记级负样本，绝不强加用户曾移出的「会议纪要」）
            let rejected: HashSet<String> = store_snapshot
                .note_rejected_topics
                .get(&note.meta.id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect();
            ensure_meeting_topic_clue(&mut note.meta, &rejected);

            if note.meta.topics == old_topics
                && note.meta.topic_sources == old_sources
                && note.meta.topics_locked == old_locked
            {
                continue;
            }

            let applied_topics = note.meta.topics.clone();
            note.meta.version += 1;
            self.persist_active_note_metadata_only(&note)?;
            touched_note_ids.insert(item.note_id.clone());
            updated_notes += 1;
            undo_entries.push(AuditUndoEntry {
                note_id: item.note_id.clone(),
                old_topics,
                applied_topics,
                old_topic_sources: old_sources,
                old_topics_locked: old_locked,
            });
        }

        // 应用勾选的流合并 / 旧编号规范化提案：同步迁移关联笔记（保留最高优先级来源）与规则
        let mut merged_streams = 0usize;
        if !merge_mapping.is_empty() {
            for merge in stream_merges {
                let target = merge.target_topic.trim();
                if !target.is_empty()
                    && !is_placeholder_topic(target)
                    && merge
                        .from_topics
                        .iter()
                        .any(|f| !f.trim().is_empty() && f.trim() != target)
                {
                    merged_streams += 1;
                }
            }

            // 把挂着被合并旧流名的其余活跃笔记同步改名（保留最高优先级来源、单流收敛、不碰正文）
            let mut affected_ids: HashSet<String> = HashSet::new();
            for from in merge_mapping.keys() {
                if let Ok(ids) = self.index.list_active_note_ids_by_topic(from) {
                    for nid in ids {
                        if !touched_note_ids.contains(&nid) {
                            affected_ids.insert(nid);
                        }
                    }
                }
            }
            for nid in affected_ids {
                if validate_note_id(&nid).is_err() {
                    continue;
                }
                let _guard = self.lock_note(&nid);
                let Ok(mut note) = self.get_note(&nid) else {
                    continue;
                };
                let old_topics = note.meta.topics.clone();
                let old_sources = note.meta.topic_sources.clone();
                let old_locked = note.meta.topics_locked;

                let mut next_topics = Vec::new();
                let mut next_sources = BTreeMap::new();
                for t in &old_topics {
                    let mapped = merge_mapping.get(t).cloned().unwrap_or_else(|| t.clone());
                    let src = effective_topic_source(t, &old_sources, old_locked);
                    if !next_topics.contains(&mapped) {
                        next_topics.push(mapped.clone());
                    }
                    let entry = next_sources.entry(mapped).or_insert(src);
                    if src > *entry {
                        *entry = src;
                    }
                }
                next_topics.truncate(1);
                next_sources.retain(|k, _| next_topics.contains(k));
                if next_topics == old_topics && next_sources == old_sources {
                    continue;
                }
                note.meta.topics = next_topics.clone();
                note.meta.topic_sources = next_sources;
                note.meta.version += 1;
                self.persist_active_note_metadata_only(&note)?;
                updated_notes += 1;
                undo_entries.push(AuditUndoEntry {
                    note_id: nid,
                    old_topics,
                    applied_topics: next_topics,
                    old_topic_sources: old_sources,
                    old_topics_locked: old_locked,
                });
            }

            // 持 taxonomy 进程级写锁持久化别名、流说明、关键词规则与负样本迁移
            self.update_taxonomy(|store| {
                for (from, target) in &merge_mapping {
                    if !creates_alias_cycle(&store.aliases, from, target) {
                        store.aliases.insert(from.clone(), target.clone());
                    }
                    if let Some(desc) = store.stream_descriptions.remove(from) {
                        store
                            .stream_descriptions
                            .entry(target.clone())
                            .or_insert(desc);
                    }
                    for rule in &mut store.keyword_rules {
                        if rule.topic == *from {
                            rule.topic = target.clone();
                        }
                    }
                    for rej_list in store.note_rejected_topics.values_mut() {
                        if rej_list.iter().any(|r| r == from) {
                            let mut deduped = Vec::with_capacity(rej_list.len());
                            for r in rej_list.iter() {
                                let mapped = if r == from { target.as_str() } else { r.as_str() };
                                if !deduped.iter().any(|x: &String| x == mapped) {
                                    deduped.push(mapped.to_string());
                                }
                            }
                            *rej_list = deduped;
                        }
                    }
                }
                Ok((true, ()))
            })?;
        }

        let can_undo = !undo_entries.is_empty() || merged_streams > 0;
        if can_undo {
            let snapshot = AuditUndoSnapshot {
                audit_id: audit_id.to_string(),
                applied_at: Local::now(),
                entries: undo_entries,
                old_aliases: if merged_streams > 0 {
                    Some(old_aliases)
                } else {
                    None
                },
                old_stream_descriptions: if merged_streams > 0 {
                    Some(old_stream_descriptions)
                } else {
                    None
                },
                old_keyword_rules: if merged_streams > 0 {
                    Some(old_keyword_rules)
                } else {
                    None
                },
                old_pinned_streams: if merged_streams > 0 {
                    current_pinned_streams.map(|p| p.to_vec())
                } else {
                    None
                },
            };
            let json = serde_json::to_string_pretty(&snapshot)
                .map_err(|e| MoteError::Config(format!("序列化撤销快照失败: {}", e)))?;
            write_atomic(&self.audit_undo_path(), json.as_bytes())?;
        }

        Ok(ApplyAuditResult {
            audit_id: audit_id.to_string(),
            updated_notes,
            merged_streams,
            skipped_changed_notes,
            can_undo,
        })
    }

    /// 一键无损撤销最近一次分类体检应用（恢复笔记分类与标签来源、别名表、流说明、关键词规则，绝不触碰正文）
    pub fn undo_classification_audit(&self, audit_id: &str) -> Result<UndoAuditResult> {
        let (res, _) = self.undo_classification_audit_with_pins(audit_id)?;
        Ok(res)
    }

    /// 一键无损撤销最近一次分类体检应用，并返回需恢复的 `old_pinned_streams`（供桌面端同步恢复配置与共享快照）
    pub fn undo_classification_audit_with_pins(
        &self,
        audit_id: &str,
    ) -> Result<(UndoAuditResult, Option<Vec<String>>)> {
        let path = self.audit_undo_path();
        if !path.exists() {
            return Err(MoteError::Config("当前没有可撤销的分类整理记录".into()));
        }
        let raw = fs::read_to_string(&path)?;
        let snapshot: AuditUndoSnapshot = serde_json::from_str(&raw)
            .map_err(|e| MoteError::Config(format!("撤销快照解析失败: {}", e)))?;
        if !audit_id.trim().is_empty() && snapshot.audit_id != audit_id.trim() {
            return Err(MoteError::Config("该次整理记录已过期或已被新记录覆盖".into()));
        }

        let mut restored_notes = 0usize;
        let mut skipped_modified_notes = 0usize;

        for entry in &snapshot.entries {
            if validate_note_id(&entry.note_id).is_err() {
                continue;
            }
            let _guard = self.lock_note(&entry.note_id);
            let Ok(mut note) = self.get_note(&entry.note_id) else {
                skipped_modified_notes += 1;
                continue;
            };
            if note.meta.topics != entry.applied_topics
                || (note.meta.topics_locked && !entry.old_topics_locked)
            {
                skipped_modified_notes += 1;
                continue;
            }
            note.meta.topics = entry.old_topics.clone();
            note.meta.topic_sources = entry.old_topic_sources.clone();
            note.meta.topics_locked = entry.old_topics_locked;
            note.meta.version += 1;
            self.persist_active_note_metadata_only(&note)?;
            restored_notes += 1;
        }

        if snapshot.old_aliases.is_some()
            || snapshot.old_stream_descriptions.is_some()
            || snapshot.old_keyword_rules.is_some()
        {
            let old_aliases = snapshot.old_aliases;
            let old_descs = snapshot.old_stream_descriptions;
            let old_rules = snapshot.old_keyword_rules;
            self.update_taxonomy(|store| {
                if let Some(a) = old_aliases {
                    store.aliases = a;
                }
                if let Some(d) = old_descs {
                    store.stream_descriptions = d;
                }
                if let Some(r) = old_rules {
                    store.keyword_rules = r;
                }
                Ok((true, ()))
            })?;
        }

        let _ = fs::remove_file(&path);

        Ok((
            UndoAuditResult {
                audit_id: snapshot.audit_id,
                restored_notes,
                skipped_modified_notes,
            },
            snapshot.old_pinned_streams,
        ))
    }

    /// 删除指定命名瀑布流（仅剥离该流标签与关联规则/纠偏/负样本记录，所有笔记正文与文件 100% 保留在「全部」瀑布流中）
    pub fn delete_stream(&self, stream_name: &str) -> Result<usize> {
        let target = stream_name.trim();
        if target.is_empty() {
            return Ok(0);
        }

        // 1. 持进程级写锁彻底清理 taxonomy.json 中指向该流的所有记录，避免后续自动归类/关键词规则让它“复活”
        self.update_taxonomy(|store| {
            let mut store_changed = false;
            if store.topic_keywords.remove(target).is_some() {
                store_changed = true;
            }
            if store.stream_descriptions.remove(target).is_some() {
                store_changed = true;
            }
            let before_rules = store.keyword_rules.len();
            store.keyword_rules.retain(|r| r.topic != target);
            if store.keyword_rules.len() != before_rules {
                store_changed = true;
            }
            let before_aliases = store.aliases.len();
            store.aliases.retain(|k, v| k != target && v != target);
            if store.aliases.len() != before_aliases {
                store_changed = true;
            }
            for corr in &mut store.corrections {
                let before_t = corr.topics.len();
                corr.topics.retain(|t| t != target);
                let before_r = corr.removed_topics.len();
                corr.removed_topics.retain(|t| t != target);
                if corr.topics.len() != before_t || corr.removed_topics.len() != before_r {
                    store_changed = true;
                }
            }
            let before_corrs = store.corrections.len();
            store
                .corrections
                .retain(|c| !c.topics.is_empty() || !c.removed_topics.is_empty());
            if store.corrections.len() != before_corrs {
                store_changed = true;
            }
            let mut empty_rej_ids = Vec::new();
            for (nid, list) in store.note_rejected_topics.iter_mut() {
                let before = list.len();
                list.retain(|t| t != target);
                if list.len() != before {
                    store_changed = true;
                }
                if list.is_empty() {
                    empty_rej_ids.push(nid.clone());
                }
            }
            for nid in empty_rej_ids {
                store.note_rejected_topics.remove(&nid);
                store_changed = true;
            }
            Ok((store_changed, ()))
        })?;

        // 2. 先走 SQL 关联表精准定位受影响笔记，同步清理 topics 与 topic_sources + 单事务批更新（不重算向量）
        let affected_ids = self
            .index
            .find_note_ids_by_topics(&[target.to_string()], false)?;
        let mut batch_updates: Vec<NoteTopicBatchUpdate> = Vec::with_capacity(affected_ids.len());

        for id in affected_ids {
            let _note_guard = self.lock_note(&id);
            let path = self.note_path(&id);
            if !path.exists() {
                continue;
            }
            let mut note = self.read_note_at(&path, &id)?;
            let before = note.meta.topics.len();
            note.meta.topics.retain(|t| t != target);
            let removed_src = note.meta.topic_sources.remove(target).is_some();
            if note.meta.topics.len() != before || removed_src {
                if note.meta.topics.is_empty() {
                    note.meta.topics_locked = false;
                }
                note.meta.version += 1;
                let serialized = serialize_note_file(&note.meta, &note.body)?;
                let hash = sha256_hex(&serialized);
                write_atomic_fast(&path, serialized.as_bytes())?;
                self.register_suppressed_hash(&path, &hash);
                batch_updates.push(NoteTopicBatchUpdate {
                    id: note.meta.id,
                    topics: note.meta.topics,
                    topic_sources: note.meta.topic_sources,
                    topics_locked: note.meta.topics_locked,
                    version: note.meta.version,
                    content_hash: hash,
                });
            }
        }

        let updated_notes = batch_updates.len();
        if !batch_updates.is_empty() {
            sync_dir(&self.notes_dir());
            self.index.update_notes_topics_batch(&batch_updates)?;
        }

        Ok(updated_notes)
    }

    /// 无损重命名/合并指定瀑布流（同步更新所有活跃笔记归属、`topic_sources` 与完整 `taxonomy` 记忆，冲突按 Manual > Imported > Ai 取高优先级）
    pub fn rename_stream(&self, from_name: &str, to_name: &str) -> Result<usize> {
        let from = from_name.trim();
        let to = to_name.trim();
        if from.is_empty() || to.is_empty() || from == to {
            return Ok(0);
        }

        // 1. 持进程级写锁完整迁移 taxonomy.json 中的关键词、流说明、关键词规则、别名、纠偏样本与负样本
        self.update_taxonomy(|store| {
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

            if let Some(old_desc) = store.stream_descriptions.remove(from) {
                store
                    .stream_descriptions
                    .entry(to.to_string())
                    .or_insert(old_desc);
                store_changed = true;
            }

            let mut seen_rule_keys = HashSet::new();
            let mut next_rules = Vec::with_capacity(store.keyword_rules.len());
            for mut rule in store.keyword_rules.drain(..) {
                if rule.topic == from {
                    rule.topic = to.to_string();
                    store_changed = true;
                }
                let dedup_key = format!(
                    "{}|{}|{:?}",
                    rule.keyword.to_lowercase(),
                    rule.topic.to_lowercase(),
                    rule.mode
                );
                if seen_rule_keys.insert(dedup_key) {
                    next_rules.push(rule);
                } else {
                    store_changed = true;
                }
            }
            store.keyword_rules = next_rules;

            let mut next_aliases = std::collections::BTreeMap::new();
            for (k, v) in store.aliases.iter() {
                if k == to || k == from {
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
                if corr.removed_topics.iter().any(|t| t == from) {
                    let mut deduped = Vec::with_capacity(corr.removed_topics.len());
                    for t in &corr.removed_topics {
                        let mapped = if t == from { to } else { t.as_str() };
                        if !deduped.iter().any(|x: &String| x == mapped) {
                            deduped.push(mapped.to_string());
                        }
                    }
                    corr.removed_topics = deduped;
                    store_changed = true;
                }
            }

            for rej_list in store.note_rejected_topics.values_mut() {
                if rej_list.iter().any(|t| t == from) {
                    let mut deduped = Vec::with_capacity(rej_list.len());
                    for t in rej_list.iter() {
                        let mapped = if t == from { to } else { t.as_str() };
                        if !deduped.iter().any(|x: &String| x == mapped) {
                            deduped.push(mapped.to_string());
                        }
                    }
                    *rej_list = deduped;
                    store_changed = true;
                }
            }

            Ok((store_changed, ()))
        })?;

        // 2. 先走 SQL 关联表精准定位受影响笔记，同步迁移 topics 与 topic_sources（冲突按 Manual > Imported > Ai 取高优先级）
        let affected_ids = self
            .index
            .find_note_ids_by_topics(&[from.to_string()], false)?;
        let mut batch_updates: Vec<NoteTopicBatchUpdate> = Vec::with_capacity(affected_ids.len());

        for id in affected_ids {
            let _note_guard = self.lock_note(&id);
            let path = self.note_path(&id);
            if !path.exists() {
                continue;
            }
            let mut note = self.read_note_at(&path, &id)?;
            if note.meta.topics.iter().any(|t| t == from) {
                let old_sources = note.meta.topic_sources.clone();
                let old_locked = note.meta.topics_locked;
                let mut deduped = Vec::with_capacity(note.meta.topics.len());
                let mut next_sources = BTreeMap::new();
                for t in &note.meta.topics {
                    let mapped = if t == from { to } else { t.as_str() };
                    let src = effective_topic_source(t, &old_sources, old_locked);
                    if !deduped.iter().any(|x: &String| x == mapped) {
                        deduped.push(mapped.to_string());
                    }
                    let entry = next_sources.entry(mapped.to_string()).or_insert(src);
                    if src > *entry {
                        *entry = src;
                    }
                }
                note.meta.topics = deduped;
                note.meta.topic_sources = next_sources;
                note.meta.version += 1;
                let serialized = serialize_note_file(&note.meta, &note.body)?;
                let hash = sha256_hex(&serialized);
                write_atomic_fast(&path, serialized.as_bytes())?;
                self.register_suppressed_hash(&path, &hash);
                batch_updates.push(NoteTopicBatchUpdate {
                    id: note.meta.id,
                    topics: note.meta.topics,
                    topic_sources: note.meta.topic_sources,
                    topics_locked: note.meta.topics_locked,
                    version: note.meta.version,
                    content_hash: hash,
                });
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

    /// 为指定笔记挂载（或更新）一条录音元数据，同步写入 Frontmatter 并把逐字稿纳入 FTS5 全文索引；
    /// 同时更新形态为 `NoteKind::Meeting`。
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
        if note.meta.has_audio {
            note.meta.note_kind = NoteKind::Meeting;
            let rejected: HashSet<String> = self
                .load_taxonomy_cached()
                .ok()
                .and_then(|tax| tax.note_rejected_topics.get(note_id).cloned())
                .unwrap_or_default()
                .into_iter()
                .collect();
            ensure_meeting_topic_clue(&mut note.meta, &rejected);
        }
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

    /// 原子覆盖某条录音的 `.transcript.md` 逐字稿，并同步刷新形态与 SQLite FTS5 全文索引
    /// （供高精度/云端重新转写使用，不修改笔记正文与版本号；若形态发生变化则原子回写 Frontmatter）
    pub fn replace_recording_transcript(
        &self,
        note_id: &str,
        recording_id: &str,
        segments: &[TranscriptSegment],
    ) -> Result<(RecordingMeta, String)> {
        validate_note_id(note_id)?;
        let _note_guard = self.lock_note(note_id);
        let mut note = self.get_note(note_id)?;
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

        let transcript_text = self.collect_note_transcript_text(&note.meta);
        let mut meta_changed = false;
        if note.meta.note_kind != NoteKind::Meeting {
            note.meta.note_kind = NoteKind::Meeting;
            meta_changed = true;
        }

        // 若形态有更新则同步原子回写 .md（保持正文与 version 不变，避免破坏乐观锁与外部引用）
        let serialized = serialize_note_file(&note.meta, &note.body)?;
        let hash = sha256_hex(&serialized);
        if meta_changed {
            write_atomic(&note.path, serialized.as_bytes())?;
            self.register_suppressed_hash(&note.path, &hash);
        }

        // 同步刷新该笔记的 SQLite FTS5 与形态索引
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
        let body_analysis = analyze_body(&note.body);
        note.meta.note_kind = infer_note_kind(
            &note.meta.title,
            &note.body,
            &body_analysis,
            note.meta.has_audio,
        );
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
        let mut note = Self::parse_note_from_raw(path, stem, &raw)?;
        let mut final_hash = hash;
        // 外部编辑器（如 Obsidian）手改 frontmatter 的 topics 时，把新增但未标明来源的标签记为 Manual，
        // 并同步轻量回写磁盘 .md（登记 suppressed_watcher_hashes 防回声循环），避免重读或 reindex 时丢失保护。
        if !in_trash {
            if let Ok(Some(old_topics)) = self.index.get_note_topics(stem) {
                if old_topics != note.meta.topics {
                    let mut sources_updated = false;
                    for t in &note.meta.topics {
                        if !old_topics.contains(t) && !note.meta.topic_sources.contains_key(t) {
                            note.meta.topic_sources.insert(t.clone(), TopicSource::Manual);
                            sources_updated = true;
                        }
                    }
                    if sources_updated {
                        let _note_guard = self.lock_note(stem);
                        if let Ok(latest_raw) = fs::read_to_string(path) {
                            if sha256_hex(&latest_raw) == final_hash {
                                if let Ok(serialized) = serialize_note_file(&note.meta, &note.body) {
                                    let new_hash = sha256_hex(&serialized);
                                    if write_atomic(path, serialized.as_bytes()).is_ok() {
                                        self.register_suppressed_hash(path, &new_hash);
                                        final_hash = new_hash;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let transcript_text = self.collect_note_transcript_text(&note.meta);
        self.index.upsert_note_with_transcript(
            &note.meta,
            &note.body,
            &transcript_text,
            &final_hash,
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

    /// 批量导入散落的旧 `.md` 文件目录（默认选项：保留文件真实时间戳、跳过隐藏目录、兼容 Obsidian 附件搬运改写）。
    pub fn import_markdown_dir(&self, source_dir: &Path) -> Result<ImportReport> {
        self.import_markdown_dir_with_options(source_dir, &ImportOptions::default())
    }

    /// 批量导入外部 Markdown / Obsidian 目录（可配置目录扁平映射为 `topics`、保留时间戳、附件搬运改写与演练预览）：
    /// 采用批处理管线（`write_atomic_fast` + `sync_dir` + 预分词批量入库），
    /// 彻底消除逐篇 fsync / 重复读 taxonomy / 逐篇重建质心带来的数十倍开销。
    pub fn import_markdown_dir_with_options(
        &self,
        source_dir: &Path,
        options: &ImportOptions,
    ) -> Result<ImportReport> {
        let scanned = scan_source_dir(source_dir, options);
        let md_paths = scanned.md_paths;
        let asset_index = scanned.asset_index;

        let mut imported = 0usize;
        let mut skipped = 0usize;
        let mut copied_assets = 0usize;
        let mut missing_assets = Vec::new();
        let mut topics_summary: BTreeMap<String, usize> = BTreeMap::new();
        let mut created_ids = Vec::with_capacity(md_paths.len());

        if md_paths.is_empty() {
            return Ok(ImportReport {
                imported,
                skipped,
                created_ids,
                copied_assets,
                missing_assets,
                topics_summary,
                dry_run: options.dry_run,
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

                let (parsed_meta, raw_body) = parse_note_file(&raw).unwrap_or((None, raw));
                let fallback_title = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string());

                let (title_opt, fm_topics, tags_opt, summary_opt, fm_created, fm_updated) =
                    if let Some(m) = parsed_meta {
                        (
                            if m.title.is_empty() {
                                fallback_title
                            } else {
                                Some(m.title)
                            },
                            m.topics,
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
                            Some(m.created_at),
                            Some(m.updated_at),
                        )
                    } else {
                        (fallback_title, Vec::new(), None, None, None, None)
                    };

                let now = Local::now();
                let (created_at, updated_at) = match (fm_created, fm_updated) {
                    (Some(c), Some(u)) => (c, u),
                    _ if options.preserve_timestamps => extract_file_timestamps(path, now),
                    _ => (now, now),
                };

                let mut id = generate_note_id(created_at);
                while used_ids.contains(&id)
                    || self.note_path(&id).exists()
                    || self.trash_path(&id).exists()
                {
                    id = generate_note_id(created_at);
                }
                used_ids.insert(id.clone());

                let body = if options.resolve_obsidian_embeds && !asset_index.is_empty() {
                    let note_id_ref = id.as_str();
                    let rewrite = rewrite_embedded_assets(
                        &raw_body,
                        path,
                        source_dir,
                        &asset_index,
                        options.dry_run,
                        |file_name, bytes| self.save_attachment(note_id_ref, file_name, bytes),
                    )?;
                    copied_assets += rewrite.copied_assets;
                    missing_assets.extend(rewrite.missing_assets);
                    rewrite.body
                } else {
                    raw_body
                };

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

                // 单流极简目录映射：最具体的非泛词子目录作唯一主瀑布流，上层目录降级并入 tags，
                // 源文件自带的多余流同样降级为 tags，并记录来源为 TopicSource::Imported。
                let dir_clues = extract_dir_clues(source_dir, path, options.dir_topic_mode);
                for dt in dir_clues.dir_tags {
                    if !dt.is_empty() {
                        tag_set.insert(dt);
                    }
                }
                let mut combined_topics = Vec::new();
                if let Some(primary_dir_topic) = dir_clues.primary_topic {
                    combined_topics.push(primary_dir_topic);
                }
                combined_topics.extend(fm_topics);
                let normalized_all = if combined_topics.is_empty() {
                    Vec::new()
                } else {
                    normalize_topics(&combined_topics, &taxonomy)
                };
                let topics: Vec<String> = normalized_all.iter().take(1).cloned().collect();
                for extra_topic in normalized_all.into_iter().skip(1) {
                    if !extra_topic.is_empty() && !is_placeholder_topic(&extra_topic) {
                        tag_set.insert(extra_topic);
                    }
                }
                let tags: Vec<String> = tag_set.into_iter().collect();

                let summary = match summary_opt.as_deref().map(str::trim) {
                    Some(s) if !s.is_empty() => s.to_string(),
                    _ => analysis.auto_summary.clone(),
                };
                let mut topic_sources = BTreeMap::new();
                for t in &topics {
                    topic_sources.insert(t.clone(), TopicSource::Imported);
                }

                let note_kind = infer_note_kind(&title, &body, &analysis, false);
                let meta = NoteMeta {
                    id: id.clone(),
                    title,
                    title_source,
                    created_at,
                    updated_at,
                    deleted_at: None,
                    version: 1,
                    topics,
                    topics_locked: false,
                    topic_sources,
                    note_kind,
                    tags,
                    summary,
                    has_image: analysis.has_image,
                    has_code: analysis.has_code,
                    has_todo: analysis.has_todo,
                    has_link: analysis.has_link,
                    has_audio: false,
                    recordings: Vec::new(),
                };

                if !options.dry_run {
                    let embed_text = build_embed_text(&meta, &body, "");
                    embed_texts.push(embed_text);
                }
                raw_entries.push((meta, body, id));
            }

            if raw_entries.is_empty() {
                continue;
            }

            if options.dry_run {
                for (meta, _body, id) in raw_entries {
                    for t in &meta.topics {
                        *topics_summary.entry(t.clone()).or_insert(0) += 1;
                    }
                    created_ids.push(id);
                    imported += 1;
                }
                continue;
            }

            let batch_vecs = self.embedder.try_embed_documents_batch(&embed_texts);
            let mut prepared: Vec<ImportPrepared> = Vec::with_capacity(raw_entries.len());

            for ((mut meta, body, id), vec_opt) in raw_entries.into_iter().zip(batch_vecs.into_iter()) {
                if meta.topics.is_empty() && self.auto_organize_enabled {
                    let analysis = analyze_body(&body);
                    let inferred = self.infer_single_topic_local(
                        None,
                        &meta.title,
                        &body,
                        "",
                        &analysis,
                        &taxonomy,
                        &[],
                        vec_opt.as_deref(),
                    );
                    for t in &inferred {
                        meta.topic_sources.insert(t.clone(), TopicSource::Ai);
                    }
                    meta.topics = inferred;
                }
                for t in &meta.topics {
                    *topics_summary.entry(t.clone()).or_insert(0) += 1;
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
            copied_assets,
            missing_assets,
            topics_summary,
            dry_run: options.dry_run,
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

pub fn build_local_ask_summary(question: &str, hits: &[SearchHit], llm_failed: bool) -> String {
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

/// 确定性录音线索（单流兜底，严格尊重笔记级负样本）：
/// 凡 `has_audio == true`、`!topics_locked`、当前尚无主瀑布流且 `"会议纪要"` 不在负样本中，
/// 兜底归入 `"会议纪要"`（来源记为 Ai）；一旦已有项目流或用户曾移出「会议纪要」，绝不强插或加回。
fn ensure_meeting_topic_clue(meta: &mut NoteMeta, rejected: &HashSet<String>) {
    const MEETING_TOPIC: &str = "会议纪要";
    if !meta.has_audio || meta.topics_locked || rejected.contains(MEETING_TOPIC) {
        return;
    }

    let has_valid = meta.topics.iter().any(|t| !t.trim().is_empty());
    if !has_valid {
        meta.topics = vec![MEETING_TOPIC.to_string()];
        meta.topic_sources
            .insert(MEETING_TOPIC.to_string(), TopicSource::Ai);
    }
}
