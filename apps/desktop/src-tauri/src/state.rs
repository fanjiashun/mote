use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender};
use mote_core::config::{expand_tilde, AsrPreset, EmbeddingPreset};
use mote_core::local_asr::LocalAsrManager;
use mote_core::{
    detect_system_hardware, Embedder, GlobalConfig, HistoryRecorder, IndexDb, LocalModelManager,
    SharedVectorCache, Vault, VaultWatcher,
};
use tauri::{AppHandle, Emitter, Manager};

use crate::audio::RecordingManager;
use crate::shortcuts::ShortcutRegistration;
use crate::updater::UpdateManager;

pub const DEFAULT_READ_POOL_SIZE: usize = 5;
const LOW_MEMORY_UNLOAD_THRESHOLD_GB: f64 = 4.0;
const BACKFILL_COALESCE_WINDOW: Duration = Duration::from_millis(200);
const BACKFILL_MAX_BATCH: usize = 32;

/// 专用于高并发只读查询的 SQLite 只读连接池（借还式无队头阻塞对象池，WAL + `query_only = ON`）。
/// 任何连接归还瞬间即刻唤醒等待中的读请求，彻底消除固定槽位盲等造成的队头阻塞。
pub struct ReadPool {
    tx: Sender<IndexDb>,
    rx: Receiver<IndexDb>,
}

struct PooledConnGuard<'a> {
    tx: &'a Sender<IndexDb>,
    conn: Option<IndexDb>,
}

impl Drop for PooledConnGuard<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = self.tx.send(conn);
        }
    }
}

impl ReadPool {
    pub fn open(
        db_path: &Path,
        vector_cache: SharedVectorCache,
        pool_size: usize,
    ) -> Result<Self, String> {
        let count = pool_size.max(1);
        let (tx, rx) = bounded::<IndexDb>(count);
        for _ in 0..count {
            let db = IndexDb::open_read_only(db_path, vector_cache.clone())
                .map_err(|e| format!("打开只读索引连接失败: {}", e))?;
            tx.send(db)
                .map_err(|_| "初始化只读索引连接池失败".to_string())?;
        }
        Ok(Self { tx, rx })
    }

    pub fn with_conn<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&IndexDb) -> Result<T, String>,
    {
        let conn = self
            .rx
            .recv()
            .map_err(|_| "只读索引连接池已关闭，请重试".to_string())?;
        let guard = PooledConnGuard {
            tx: &self.tx,
            conn: Some(conn),
        };
        let db = guard.conn.as_ref().expect("pooled conn must be present");
        f(db)
    }
}

/// 供后台任务零冷加载打开 Vault 的轻量共享句柄集合（全程复用全局单例模型、向量缓存与 Watcher 抑制表）。
#[derive(Clone)]
pub struct SharedVaultHandles {
    pub vault_path: PathBuf,
    pub config: GlobalConfig,
    pub embedder: Arc<dyn Embedder>,
    pub vector_cache: SharedVectorCache,
    pub suppressed_hashes: Arc<Mutex<HashMap<PathBuf, String>>>,
}

impl SharedVaultHandles {
    pub fn open_vault(&self) -> Result<Vault, String> {
        let mut vault = Vault::open_with_shared_state(
            &self.vault_path,
            Arc::clone(&self.embedder),
            self.vector_cache.clone(),
            self.config.active_topic_days,
            self.config.pinned_streams.clone(),
        )
        .map_err(|e| format!("打开共享 Vault 句柄失败: {}", e))?;
        vault.set_auto_organize_enabled(self.config.auto_organize_enabled);
        vault.set_suppressed_watcher_hashes(Arc::clone(&self.suppressed_hashes));
        Ok(vault)
    }
}

/// 常驻后台 Embedding 回填 Worker：
/// 持久复用单一 `Vault` / SQLite 连接并对 200ms 窗口内的新建笔记微批合入，
/// 彻底消除每新建一篇笔记重开 SQLite 连接与跑 `init_schema()` 的开销。
enum BackfillMsg {
    Enqueue { note_id: String, note_path: String },
    Reset(SharedVaultHandles),
    Shutdown,
}

pub struct EmbeddingBackfillWorker {
    tx: Mutex<Option<Sender<BackfillMsg>>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl EmbeddingBackfillWorker {
    pub fn spawn(app: AppHandle, initial_handles: SharedVaultHandles) -> Self {
        let (tx, rx) = unbounded::<BackfillMsg>();
        let join = thread::Builder::new()
            .name("mote-embed-backfill".to_string())
            .spawn(move || run_backfill_loop(app, initial_handles, rx))
            .ok();
        Self {
            tx: Mutex::new(Some(tx)),
            handle: Mutex::new(join),
        }
    }

    pub fn enqueue(&self, note_id: String, note_path: String) {
        if let Ok(guard) = self.tx.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(BackfillMsg::Enqueue { note_id, note_path });
            }
        }
    }

    pub fn reset(&self, new_handles: SharedVaultHandles) {
        if let Ok(guard) = self.tx.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(BackfillMsg::Reset(new_handles));
            }
        }
    }

    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.tx.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(BackfillMsg::Shutdown);
            }
        }
        if let Ok(mut guard) = self.handle.lock() {
            if let Some(h) = guard.take() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for EmbeddingBackfillWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_backfill_loop(
    app: AppHandle,
    mut handles: SharedVaultHandles,
    rx: Receiver<BackfillMsg>,
) {
    let mut cached_vault: Option<Vault> = None;

    loop {
        let first = match rx.recv() {
            Ok(msg) => msg,
            Err(_) => break,
        };

        let mut batch: Vec<(String, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut should_exit = false;

        match first {
            BackfillMsg::Shutdown => break,
            BackfillMsg::Reset(new_handles) => {
                cached_vault = None;
                handles = new_handles;
                continue;
            }
            BackfillMsg::Enqueue { note_id, note_path } => {
                if seen.insert(note_id.clone()) {
                    batch.push((note_id, note_path));
                }
            }
        }

        // 200ms 微批聚合并去重，降低高频连续速记时的事件与 SQLite 抖动
        let deadline = Instant::now() + BACKFILL_COALESCE_WINDOW;
        while batch.len() < BACKFILL_MAX_BATCH {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(BackfillMsg::Enqueue { note_id, note_path }) => {
                    if seen.insert(note_id.clone()) {
                        batch.push((note_id, note_path));
                    }
                }
                Ok(BackfillMsg::Reset(new_handles)) => {
                    cached_vault = None;
                    handles = new_handles;
                    batch.clear();
                    break;
                }
                Ok(BackfillMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    should_exit = true;
                    break;
                }
                Err(RecvTimeoutError::Timeout) => break,
            }
        }

        if !batch.is_empty() {
            if cached_vault.is_none() {
                match handles.open_vault() {
                    Ok(v) => cached_vault = Some(v),
                    Err(err) => {
                        eprintln!("[mote-desktop] 回填 worker 打开共享 Vault 失败: {}", err);
                        if should_exit {
                            break;
                        }
                        continue;
                    }
                }
            }

            if let Some(vault) = cached_vault.as_ref() {
                let mut changed_paths = Vec::new();
                let mut last_note_id: Option<String> = None;

                for (note_id, note_path) in batch {
                    match vault.backfill_note_embedding(&note_id) {
                        Ok(true) => {
                            changed_paths.push(note_path);
                            last_note_id = Some(note_id);
                        }
                        Ok(false) => {}
                        Err(err) => {
                            eprintln!(
                                "[mote-desktop] 后台补算笔记 {} 向量失败: {}",
                                note_id, err
                            );
                        }
                    }
                }

                if !changed_paths.is_empty() {
                    let single_id = if changed_paths.len() == 1 {
                        last_note_id.as_deref()
                    } else {
                        None
                    };
                    emit_vault_changed(&app, changed_paths, single_id);
                }
            }
        }

        if should_exit {
            break;
        }
    }
}

/// 统一打开 Vault、只读连接池与共享 Watcher 的打包结果。
pub struct OpenedVaultBundle {
    pub vault_path: PathBuf,
    pub vault: Vault,
    pub embedder: Arc<dyn Embedder>,
    pub vector_cache: SharedVectorCache,
    pub read_pool: Arc<ReadPool>,
    pub watcher: Option<VaultWatcher>,
}

/// 原子聚合的顶层共享只读资源，彻底消除多把独立 RwLock 在热替换时的读写撕裂窗口
pub struct SharedResources {
    pub vault_path: PathBuf,
    pub config: GlobalConfig,
    pub embedder: Arc<dyn Embedder>,
    pub vector_cache: SharedVectorCache,
    pub read_pool: Arc<ReadPool>,
}

pub struct VaultRuntime {
    pub vault_path: PathBuf,
    pub vault: Vault,
    pub config: GlobalConfig,
    pub watcher: Option<VaultWatcher>,
    pub shortcuts: ShortcutRegistration,
}

pub struct AppState {
    pub runtime: Arc<Mutex<VaultRuntime>>,
    pub shared: RwLock<SharedResources>,
    pub suppressed_hashes: Arc<Mutex<HashMap<PathBuf, String>>>,
    pub watcher_active: AtomicBool,
    pub recording: Arc<RecordingManager>,
    pub asr_manager: Mutex<Arc<LocalAsrManager>>,
    pub retranscribe_cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    pub reindex_generation: Arc<AtomicU64>,
    pub reindex_cancel: Mutex<Arc<AtomicBool>>,
    pub backfill_worker: EmbeddingBackfillWorker,
    pub history: HistoryRecorder,
    pub updater: Arc<UpdateManager>,
}

impl AppState {
    pub fn snapshot_vault_and_config(&self) -> Result<(PathBuf, GlobalConfig), String> {
        let guard = self
            .shared
            .read()
            .map_err(|_| "应用共享状态锁异常，请重试".to_string())?;
        Ok((guard.vault_path.clone(), guard.config.clone()))
    }

    pub fn update_config_snapshot(&self, vault_path: PathBuf, config: GlobalConfig) {
        if let Ok(mut guard) = self.shared.write() {
            guard.vault_path = vault_path;
            guard.config = config;
        }
    }

    pub fn embedder(&self) -> Result<Arc<dyn Embedder>, String> {
        let guard = self
            .shared
            .read()
            .map_err(|_| "嵌入模型状态锁异常，请重试".to_string())?;
        Ok(Arc::clone(&guard.embedder))
    }

    #[allow(dead_code)]
    pub fn vector_cache(&self) -> Result<SharedVectorCache, String> {
        let guard = self
            .shared
            .read()
            .map_err(|_| "向量缓存状态锁异常，请重试".to_string())?;
        Ok(guard.vector_cache.clone())
    }

    pub fn read_pool(&self) -> Result<Arc<ReadPool>, String> {
        let guard = self
            .shared
            .read()
            .map_err(|_| "只读连接池状态锁异常，请重试".to_string())?;
        Ok(Arc::clone(&guard.read_pool))
    }

    /// 单次读锁一次性获取完全一致的 (vault_path, config, embedder, read_pool) 快照
    pub fn snapshot_read_context(
        &self,
    ) -> Result<(PathBuf, GlobalConfig, Arc<dyn Embedder>, Arc<ReadPool>), String> {
        let guard = self
            .shared
            .read()
            .map_err(|_| "应用共享状态锁异常，请重试".to_string())?;
        Ok((
            guard.vault_path.clone(),
            guard.config.clone(),
            Arc::clone(&guard.embedder),
            Arc::clone(&guard.read_pool),
        ))
    }

    pub fn suppressed_hashes(&self) -> Arc<Mutex<HashMap<PathBuf, String>>> {
        Arc::clone(&self.suppressed_hashes)
    }

    pub fn clear_suppressed_hashes(&self) {
        if let Ok(mut guard) = self.suppressed_hashes.lock() {
            guard.clear();
        }
    }

    pub fn set_watcher_active(&self, active: bool) {
        self.watcher_active.store(active, Ordering::SeqCst);
    }

    pub fn is_watcher_active(&self) -> bool {
        self.watcher_active.load(Ordering::SeqCst)
    }

    pub fn snapshot_shared_vault_handles(&self) -> Result<SharedVaultHandles, String> {
        let guard = self
            .shared
            .read()
            .map_err(|_| "应用共享状态锁异常，请重试".to_string())?;
        Ok(SharedVaultHandles {
            vault_path: guard.vault_path.clone(),
            config: guard.config.clone(),
            embedder: Arc::clone(&guard.embedder),
            vector_cache: guard.vector_cache.clone(),
            suppressed_hashes: Arc::clone(&self.suppressed_hashes),
        })
    }

    /// 单次写锁原子替换 `vault_path`、`config`、`embedder`、`vector_cache`、`read_pool`，
    /// 彻底杜绝多锁交替替换时的中间撕裂态；并在锁外卸载旧 ONNX 权重与重置回填 worker。
    pub fn replace_shared_resources(
        &self,
        vault_path: PathBuf,
        config: GlobalConfig,
        new_embedder: Arc<dyn Embedder>,
        new_vector_cache: SharedVectorCache,
        new_read_pool: Arc<ReadPool>,
    ) {
        let old_embedder = {
            if let Ok(mut guard) = self.shared.write() {
                let prev = if !Arc::ptr_eq(&guard.embedder, &new_embedder) {
                    Some(Arc::clone(&guard.embedder))
                } else {
                    None
                };
                guard.vault_path = vault_path.clone();
                guard.config = config.clone();
                guard.embedder = Arc::clone(&new_embedder);
                guard.vector_cache = new_vector_cache.clone();
                guard.read_pool = new_read_pool;
                prev
            } else {
                None
            }
        };

        self.backfill_worker.reset(SharedVaultHandles {
            vault_path,
            config,
            embedder: new_embedder,
            vector_cache: new_vector_cache,
            suppressed_hashes: Arc::clone(&self.suppressed_hashes),
        });

        if let Some(prev) = old_embedder {
            prev.force_unload();
        }
    }

    /// 发起新一代全库重算：立刻置位取消上一代令牌，并返回 `(new_generation, new_cancel_token)`
    pub fn begin_reindex(&self) -> (u64, Arc<AtomicBool>) {
        let new_cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.reindex_cancel.lock() {
            guard.store(true, Ordering::SeqCst);
            *guard = Arc::clone(&new_cancel);
        }
        let gen = self.reindex_generation.fetch_add(1, Ordering::SeqCst) + 1;
        (gen, new_cancel)
    }

    /// 主动取消当前进行中的后台重算任务（应用退出等场景）
    pub fn cancel_active_reindex(&self) {
        if let Ok(guard) = self.reindex_cancel.lock() {
            guard.store(true, Ordering::SeqCst);
        }
        self.reindex_generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn enqueue_embedding_backfill(&self, note_id: String, note_path: String) {
        self.backfill_worker.enqueue(note_id, note_path);
    }

    pub fn asr_manager(&self) -> Result<Arc<LocalAsrManager>, String> {
        let guard = self
            .asr_manager
            .lock()
            .map_err(|_| "ASR 状态锁异常，请重试".to_string())?;
        Ok(Arc::clone(&guard))
    }

    pub fn register_retranscribe_cancel(&self, key: String) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.retranscribe_cancels.lock() {
            if let Some(prev) = map.insert(key, Arc::clone(&flag)) {
                prev.store(true, Ordering::Release);
            }
        }
        flag
    }

    pub fn cancel_retranscribe(&self, key: &str) -> bool {
        if let Ok(map) = self.retranscribe_cancels.lock() {
            if let Some(flag) = map.get(key) {
                flag.store(true, Ordering::Release);
                return true;
            }
        }
        false
    }

    pub fn refresh_asr_manager(&self, config: &GlobalConfig) {
        let old = if let Ok(mut guard) = self.asr_manager.lock() {
            let prev = Arc::clone(&guard);
            *guard = Arc::new(LocalAsrManager::from_config(config));
            Some(prev)
        } else {
            None
        };
        if let Some(prev) = old {
            prev.force_unload();
        }
    }

    pub fn is_recording_active(&self) -> bool {
        self.recording.is_busy()
    }

    /// 端侧模型内存协调器（Embedding 重算方向）：
    /// 批量重算本地 ONNX Embedding 前，若当前未在录音，主动释放闲置本地 ASR 模型内存。
    pub fn maybe_unload_asr_for_local_reindex(
        &self,
        target_preset: &EmbeddingPreset,
        is_remote_embedding: bool,
    ) {
        if is_remote_embedding || matches!(target_preset, EmbeddingPreset::LexicalOnly) {
            return;
        }
        if self.is_recording_active() {
            return;
        }
        if let Ok(asr) = self.asr_manager() {
            asr.force_unload();
            eprintln!(
                "[mote-desktop] 批量重算本地 ONNX Embedding ({:?}) 前已释放闲置 ASR 模型内存",
                target_preset
            );
        }
    }
}

pub fn maybe_unload_embedder_for_local_asr_with(
    vault_path: &Path,
    embedder: &Arc<dyn Embedder>,
    target_preset: AsrPreset,
) {
    if !matches!(
        target_preset,
        AsrPreset::SenseVoiceSmallInt8 | AsrPreset::FunAsrNano2512Int8
    ) {
        return;
    }
    let hw = detect_system_hardware(vault_path);
    if hw.available_memory_gb < LOW_MEMORY_UNLOAD_THRESHOLD_GB {
        embedder.force_unload();
        eprintln!(
            "[mote-desktop] 可用内存 {:.2} GB < {:.1} GB，启动本地 ASR ({:?}) 前已主动释放 ONNX Embedding 内存",
            hw.available_memory_gb, LOW_MEMORY_UNLOAD_THRESHOLD_GB, target_preset
        );
    }
}

pub fn build_shared_embedder(config: &GlobalConfig) -> Arc<dyn Embedder> {
    LocalModelManager::from_config(config).build_shared_embedder(config)
}

/// 最小权限原则：仅授权当前 Vault 的 `assets/` 与 `.mote/recordings/` 供 WebView 媒体加载，
/// 绝不暴露整个 Vault 目录或 `.mote/index.db` / `taxonomy.json`。
pub fn allow_vault_asset_scope(app: &AppHandle, vault_path: &Path) {
    let scope = app.asset_protocol_scope();
    let assets_dir = vault_path.join("assets");
    let _ = std::fs::create_dir_all(&assets_dir);
    let _ = scope.allow_directory(&assets_dir, true);

    let recordings_dir = vault_path.join(".mote").join("recordings");
    let _ = std::fs::create_dir_all(&recordings_dir);
    let _ = scope.allow_directory(&recordings_dir, true);
}

pub fn emit_vault_changed(app: &AppHandle, paths: Vec<String>, note_id: Option<&str>) {
    let payload = match note_id {
        Some(id) => serde_json::json!({ "paths": paths, "note_id": id }),
        None => serde_json::json!({ "paths": paths }),
    };
    let _ = app.emit("vault-changed", payload);
}

pub fn start_vault_watcher_shared(
    app: &AppHandle,
    vault_path: &Path,
    config: &GlobalConfig,
    embedder: Arc<dyn Embedder>,
    vector_cache: SharedVectorCache,
    suppressed_hashes: Arc<Mutex<HashMap<PathBuf, String>>>,
) -> Option<VaultWatcher> {
    let handle = app.clone();
    match VaultWatcher::start_default_with_shared(
        vault_path,
        embedder,
        vector_cache,
        config.active_topic_days,
        config.pinned_streams.clone(),
        suppressed_hashes,
        move |event| {
            let paths: Vec<String> = event
                .changed_paths
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            let payload = serde_json::json!({
                "paths": paths,
                "synced_count": event.synced_count,
            });
            let _ = handle.emit("vault-changed", payload);
        },
    ) {
        Ok(w) => Some(w),
        Err(err) => {
            eprintln!("[mote-desktop] VaultWatcher 启动失败: {}", err);
            None
        }
    }
}

pub fn open_vault_bundle(
    app: &AppHandle,
    config: &GlobalConfig,
    existing_embedder: Option<Arc<dyn Embedder>>,
    suppressed_hashes: Arc<Mutex<HashMap<PathBuf, String>>>,
) -> Result<OpenedVaultBundle, String> {
    let resolved = expand_tilde(&config.vault_path);
    let mut resolved_cfg = config.clone();
    resolved_cfg.vault_path = resolved.clone();

    let embedder = existing_embedder.unwrap_or_else(|| build_shared_embedder(&resolved_cfg));
    let mut vault = Vault::open_with_shared_embedder(
        &resolved,
        Arc::clone(&embedder),
        resolved_cfg.active_topic_days,
        resolved_cfg.pinned_streams.clone(),
    )
    .map_err(|e| format!("打开 Vault 失败: {}", e))?;

    let vector_cache = vault.vector_cache();
    vault.set_auto_organize_enabled(resolved_cfg.auto_organize_enabled);
    vault.set_suppressed_watcher_hashes(Arc::clone(&suppressed_hashes));

    let read_pool = Arc::new(ReadPool::open(
        &vault.index_db_path(),
        vector_cache.clone(),
        DEFAULT_READ_POOL_SIZE,
    )?);

    allow_vault_asset_scope(app, &resolved);
    let watcher = start_vault_watcher_shared(
        app,
        &resolved,
        &resolved_cfg,
        Arc::clone(&embedder),
        vector_cache.clone(),
        suppressed_hashes,
    );

    Ok(OpenedVaultBundle {
        vault_path: resolved,
        vault,
        embedder,
        vector_cache,
        read_pool,
        watcher,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mote_core::{CreateNoteInput, StreamQuery};

    #[test]
    fn read_pool_supports_concurrent_queries_and_avoids_head_of_line_blocking() {
        let dir = std::env::temp_dir().join(format!(
            "mote_tauri_read_pool_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let vault = Vault::init(&dir).unwrap();
        let created = vault
            .create_note(CreateNoteInput {
                body: "测试只读连接池并发读取 #架构".into(),
                ..Default::default()
            })
            .unwrap();

        // 2 个连接：一个被慢查询占用 200ms，其余短查询必须立即通过另一个空闲连接完成（无队头阻塞）
        let pool = Arc::new(
            ReadPool::open(&vault.index_db_path(), vault.vector_cache(), 2).unwrap(),
        );
        let embedder = vault.embedder();
        let note_id = created.meta.id.clone();

        let (entered_tx, entered_rx) = bounded::<()>(1);
        let slow_pool = Arc::clone(&pool);
        let slow_handle = std::thread::spawn(move || {
            slow_pool
                .with_conn(|_db| {
                    let _ = entered_tx.send(());
                    std::thread::sleep(Duration::from_millis(180));
                    Ok(())
                })
                .unwrap();
        });
        entered_rx.recv().unwrap();

        let fast_start = Instant::now();
        let mut fast_handles = Vec::new();
        for _ in 0..4 {
            let pool_c = Arc::clone(&pool);
            let emb_c = Arc::clone(&embedder);
            let id_c = note_id.clone();
            fast_handles.push(std::thread::spawn(move || {
                let page = pool_c
                    .with_conn(|db| {
                        db.list_stream(&StreamQuery::default(), emb_c.as_ref())
                            .map_err(|e| e.to_string())
                    })
                    .unwrap();
                assert_eq!(page.items.len(), 1);
                assert_eq!(page.items[0].note.id, id_c);

                let ts = pool_c
                    .with_conn(|db| db.get_note_created_at(&id_c).map_err(|e| e.to_string()))
                    .unwrap();
                assert!(ts.is_some());
            }));
        }
        for h in fast_handles {
            h.join().unwrap();
        }
        // 所有 4 个短查询应远早于 180ms 慢查询结束（无单槽队头阻塞）
        assert!(
            fast_start.elapsed() < Duration::from_millis(150),
            "fast queries should not wait on slow slot: {:?}",
            fast_start.elapsed()
        );
        slow_handle.join().unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_pool_recovers_connection_after_closure_panic() {
        let dir = std::env::temp_dir().join(format!(
            "mote_tauri_read_pool_panic_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let vault = Vault::init(&dir).unwrap();
        let pool = ReadPool::open(&vault.index_db_path(), vault.vector_cache(), 1).unwrap();

        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pool.with_conn(|_db| -> Result<(), String> {
                panic!("simulated query panic");
            });
        }));
        assert!(res.is_err());

        // 连接必须通过 RAII Guard 归还，后续查询不能永久死锁
        let ok = pool
            .with_conn(|db| db.get_note_created_at("nonexistent").map_err(|e| e.to_string()))
            .unwrap();
        assert!(ok.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
