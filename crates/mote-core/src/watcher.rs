use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};

use crate::config::GlobalConfig;
use crate::embedder::Embedder;
use crate::error::{MoteError, Result};
use crate::index::SharedVectorCache;
use crate::storage::sha256_hex_bytes;
use crate::vault::Vault;

pub const DEFAULT_WATCH_DEBOUNCE: Duration = Duration::from_millis(250);
/// 抑制删除事件（如 trash_note / restore_note 移走旧路径）使用的特殊哨兵值
pub(crate) const SUPPRESSED_DELETED_SENTINEL: &str = "__MOTE_DELETED__";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultChangeEvent {
    pub changed_paths: Vec<PathBuf>,
    pub synced_count: usize,
}

enum ControlMsg {
    Paths(Vec<PathBuf>),
    Stop,
}

/// 基于 `notify` 的 Vault 文件监听器：
/// 监听 `notes/` 与 `.trash/` 下的 `.md` 文件变更，去抖后调用 `Vault::sync_file_if_changed`
/// （利用内容 Hash 去重彻底避免自身写盘触发重索引循环），仅当存在真实变化时通过回调通知外部。
pub struct VaultWatcher {
    _watcher: RecommendedWatcher,
    control_tx: Option<mpsc::Sender<ControlMsg>>,
    worker: Option<JoinHandle<()>>,
}

impl VaultWatcher {
    pub fn start_default<F>(vault_root: impl AsRef<Path>, on_change: F) -> Result<Self>
    where
        F: Fn(VaultChangeEvent) + Send + 'static,
    {
        Self::start(vault_root, DEFAULT_WATCH_DEBOUNCE, on_change)
    }

    pub fn start_default_with_config<F>(cfg: &GlobalConfig, on_change: F) -> Result<Self>
    where
        F: Fn(VaultChangeEvent) + Send + 'static,
    {
        Self::start_with_config(cfg, DEFAULT_WATCH_DEBOUNCE, on_change)
    }

    pub fn start<F>(vault_root: impl AsRef<Path>, debounce: Duration, on_change: F) -> Result<Self>
    where
        F: Fn(VaultChangeEvent) + Send + 'static,
    {
        let vault = Vault::open(vault_root.as_ref())?;
        Self::start_with_vault(vault, None, debounce, on_change)
    }

    pub fn start_with_config<F>(
        cfg: &GlobalConfig,
        debounce: Duration,
        on_change: F,
    ) -> Result<Self>
    where
        F: Fn(VaultChangeEvent) + Send + 'static,
    {
        let vault = Vault::open_with_config(cfg)?;
        Self::start_with_vault(vault, None, debounce, on_change)
    }

    pub fn start_default_with_shared<F>(
        vault_root: impl AsRef<Path>,
        embedder: Arc<dyn Embedder>,
        vector_cache: SharedVectorCache,
        active_topic_days: u32,
        pinned_streams: Vec<String>,
        suppressed_hashes: Arc<Mutex<HashMap<PathBuf, String>>>,
        on_change: F,
    ) -> Result<Self>
    where
        F: Fn(VaultChangeEvent) + Send + 'static,
    {
        Self::start_with_shared(
            vault_root,
            embedder,
            vector_cache,
            active_topic_days,
            pinned_streams,
            suppressed_hashes,
            DEFAULT_WATCH_DEBOUNCE,
            on_change,
        )
    }

    /// 复用全局共享 `Arc<dyn Embedder>`、`SharedVectorCache` 及写入回声抑制表启动监听，
    /// 彻底杜绝第二份 ONNX 模型加载与批量重洗触发的 FSEvents 二次 I/O 风暴。
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_shared<F>(
        vault_root: impl AsRef<Path>,
        embedder: Arc<dyn Embedder>,
        vector_cache: SharedVectorCache,
        active_topic_days: u32,
        pinned_streams: Vec<String>,
        suppressed_hashes: Arc<Mutex<HashMap<PathBuf, String>>>,
        debounce: Duration,
        on_change: F,
    ) -> Result<Self>
    where
        F: Fn(VaultChangeEvent) + Send + 'static,
    {
        let vault = Vault::open_with_shared_state(
            vault_root,
            embedder,
            vector_cache,
            active_topic_days,
            pinned_streams,
        )?;
        Self::start_with_vault(vault, Some(suppressed_hashes), debounce, on_change)
    }

    fn start_with_vault<F>(
        vault: Vault,
        suppressed_hashes: Option<Arc<Mutex<HashMap<PathBuf, String>>>>,
        debounce: Duration,
        on_change: F,
    ) -> Result<Self>
    where
        F: Fn(VaultChangeEvent) + Send + 'static,
    {
        let notes_dir = vault.notes_dir();
        let trash_dir = vault.trash_dir();

        let (tx, rx) = mpsc::channel::<ControlMsg>();
        let notify_tx = tx.clone();

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                let md_paths: Vec<PathBuf> = event
                    .paths
                    .into_iter()
                    .filter(|p| is_watchable_markdown(p))
                    .collect();
                if !md_paths.is_empty() {
                    let _ = notify_tx.send(ControlMsg::Paths(md_paths));
                }
            }
        })
        .map_err(|e| MoteError::Watcher(format!("failed to create watcher: {}", e)))?;

        watcher
            .watch(&notes_dir, RecursiveMode::NonRecursive)
            .map_err(|e| MoteError::Watcher(format!("failed to watch notes dir: {}", e)))?;
        watcher
            .watch(&trash_dir, RecursiveMode::NonRecursive)
            .map_err(|e| MoteError::Watcher(format!("failed to watch trash dir: {}", e)))?;

        let debounce = debounce.max(Duration::from_millis(20));
        let worker = thread::Builder::new()
            .name("mote-vault-watcher".to_string())
            .spawn(move || {
                run_debounce_loop(vault, suppressed_hashes, rx, debounce, on_change);
            })
            .map_err(|e| MoteError::Watcher(format!("failed to spawn watcher thread: {}", e)))?;

        Ok(Self {
            _watcher: watcher,
            control_tx: Some(tx),
            worker: Some(worker),
        })
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(tx) = self.control_tx.take() {
            let _ = tx.send(ControlMsg::Stop);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for VaultWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_debounce_loop<F>(
    vault: Vault,
    suppressed_hashes: Option<Arc<Mutex<HashMap<PathBuf, String>>>>,
    rx: mpsc::Receiver<ControlMsg>,
    debounce: Duration,
    on_change: F,
) where
    F: Fn(VaultChangeEvent) + Send + 'static,
{
    let mut pending: HashSet<PathBuf> = HashSet::new();
    let max_wait = (debounce * 4).max(Duration::from_millis(800));
    let mut batch_started: Option<Instant> = None;

    loop {
        if pending.is_empty() {
            batch_started = None;
            match rx.recv() {
                Ok(ControlMsg::Paths(paths)) => {
                    if !paths.is_empty() {
                        pending.extend(paths);
                        batch_started = Some(Instant::now());
                    }
                }
                Ok(ControlMsg::Stop) | Err(_) => break,
            }
        } else {
            let started = batch_started.get_or_insert_with(Instant::now);
            let elapsed = started.elapsed();
            if elapsed >= max_wait {
                flush_pending(&vault, suppressed_hashes.as_ref(), &mut pending, &on_change);
                batch_started = None;
                continue;
            }
            let wait_dur = debounce.min(max_wait - elapsed);
            match rx.recv_timeout(wait_dur) {
                Ok(ControlMsg::Paths(paths)) => {
                    pending.extend(paths);
                }
                Ok(ControlMsg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    flush_pending(&vault, suppressed_hashes.as_ref(), &mut pending, &on_change);
                    batch_started = None;
                }
            }
        }
    }
}

/// 真实校验回声抑制表：
/// - 取出对应路径（含 canonical 别名）的登记 hash；
/// - 仅当磁盘内容 SHA-256 与登记 hash 完全一致（或删除哨兵且文件确实不存在）时才抑制跳过；
/// - 若去抖窗口内文件已被外部修改，hash 不一致，绝不误吞，照常放行同步！
fn consume_suppressed_path(
    suppressed: &Arc<Mutex<HashMap<PathBuf, String>>>,
    path: &Path,
) -> bool {
    let expected_hash: Option<String> = {
        let Ok(mut guard) = suppressed.lock() else {
            return false;
        };
        if guard.is_empty() {
            return false;
        }
        let direct = guard.remove(path);
        let mut canon_hit = None;
        if let Ok(canon) = fs::canonicalize(path) {
            if canon != path {
                canon_hit = guard.remove(&canon);
            }
        } else if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            // 文件已删除时 canonicalize(path) 会失败，尝试规范化父目录匹配别名键
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                let canon_path = canon_parent.join(name);
                if canon_path != path {
                    canon_hit = guard.remove(&canon_path);
                }
            }
        }
        direct.or(canon_hit)
    };

    let Some(expected) = expected_hash else {
        return false;
    };

    if expected == SUPPRESSED_DELETED_SENTINEL {
        return !path.exists();
    }

    match fs::read(path) {
        Ok(bytes) => sha256_hex_bytes(&bytes) == expected,
        Err(_) => false,
    }
}

fn flush_pending<F>(
    vault: &Vault,
    suppressed_hashes: Option<&Arc<Mutex<HashMap<PathBuf, String>>>>,
    pending: &mut HashSet<PathBuf>,
    on_change: &F,
) where
    F: Fn(VaultChangeEvent),
{
    let mut changed_paths = Vec::new();
    let mut synced_count = 0usize;

    for path in pending.drain() {
        if let Some(suppressed) = suppressed_hashes {
            if consume_suppressed_path(suppressed, &path) {
                continue;
            }
        }
        match vault.sync_file_if_changed(&path) {
            Ok(true) => {
                synced_count += 1;
                changed_paths.push(path);
            }
            Ok(false) => {}
            Err(err) => {
                eprintln!("[mote-watcher] sync failed for {:?}: {}", path, err);
            }
        }
    }

    if synced_count > 0 {
        changed_paths.sort();
        on_change(VaultChangeEvent {
            changed_paths,
            synced_count,
        });
    }
}

fn is_watchable_markdown(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) != Some("md") {
        return false;
    }
    // 忽略 write_atomic 产生的隐藏临时文件（如 `.xxx.md.tmp-...`）
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name.starts_with('.') {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;

    use crate::model::{CreateNoteInput, SearchQuery};

    #[test]
    fn watcher_syncs_external_markdown_edit_and_deduplicates_same_hash() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();
        let note = vault
            .create_note(CreateNoteInput {
                body: "初始正文内容".into(),
                ..Default::default()
            })
            .unwrap();

        let events: Arc<Mutex<Vec<VaultChangeEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);

        let watcher = VaultWatcher::start(
            dir.path(),
            Duration::from_millis(80),
            move |ev| {
                events_cb.lock().unwrap().push(ev);
            },
        )
        .unwrap();

        // 给 macOS FSEvents 极短初始化时间
        thread::sleep(Duration::from_millis(120));

        // 1. 模拟外部编辑器（不经过 Vault API）直接修改 .md 文件
        let orig = fs::read_to_string(&note.path).unwrap();
        let updated = format!("{}\n外部新增的独特关键词QuantumSync", orig);
        fs::write(&note.path, &updated).unwrap();

        // 等待 watcher 去抖并完成增量同步
        let mut received = false;
        for _ in 0..30 {
            if !events.lock().unwrap().is_empty() {
                received = true;
                break;
            }
            thread::sleep(Duration::from_millis(80));
        }
        assert!(received, "watcher should notify on external markdown edit");

        let hits = vault
            .search_notes(&SearchQuery {
                query: "QuantumSync".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].note.id, note.meta.id);

        let count_after_external = events.lock().unwrap().len();

        // 2. 使用 Vault API 自身写盘（persist_active_note 已更新 SQLite content_hash），
        //    watcher 收到 FSEvents 后通过 Hash 去重不应再次触发同步回调
        vault
            .append_note(&note.meta.id, "通过 Vault 自身追加的文字")
            .unwrap();
        thread::sleep(Duration::from_millis(350));
        assert_eq!(
            events.lock().unwrap().len(),
            count_after_external,
            "self-write with matching hash must not trigger duplicate watcher sync"
        );

        watcher.stop();
    }

    #[test]
    fn watcher_trash_restore_does_not_delete_index_and_verifies_suppressed_hash() {
        let dir = tempdir().unwrap();
        let embedder: Arc<dyn Embedder> =
            Arc::new(crate::embedder::LocalLexicalEmbedder::default());
        let cache = crate::index::new_shared_vector_cache();
        let suppressed: Arc<Mutex<HashMap<PathBuf, String>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let mut vault = Vault::open_with_shared_state(
            dir.path(),
            Arc::clone(&embedder),
            Arc::clone(&cache),
            30,
            Vec::new(),
        )
        .unwrap();
        vault.set_suppressed_watcher_hashes(Arc::clone(&suppressed));

        let note = vault
            .create_note(CreateNoteInput {
                body: "跨目录软删恢复测试核心词AlphaDelta".into(),
                ..Default::default()
            })
            .unwrap();

        let events: Arc<Mutex<Vec<VaultChangeEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let watcher = VaultWatcher::start_with_shared(
            dir.path(),
            Arc::clone(&embedder),
            Arc::clone(&cache),
            30,
            Vec::new(),
            Arc::clone(&suppressed),
            Duration::from_millis(60),
            move |ev| {
                events_cb.lock().unwrap().push(ev);
            },
        )
        .unwrap();

        thread::sleep(Duration::from_millis(120));

        // 1. 软删后等待 watcher 处理：回收站索引绝不能被 notes/<id>.md 的删除事件误删
        vault.trash_note(&note.meta.id).unwrap();
        thread::sleep(Duration::from_millis(250));
        assert_eq!(vault.count_trash().unwrap(), 1);
        assert_eq!(vault.list_trash().unwrap().len(), 1);

        // 2. 恢复后等待 watcher 处理：活跃笔记索引绝不能被 .trash/<id>.md 的删除事件误删
        vault.restore_note(&note.meta.id).unwrap();
        thread::sleep(Duration::from_millis(250));
        assert_eq!(vault.count_trash().unwrap(), 0);
        let hits = vault
            .search_notes(&SearchQuery {
                query: "AlphaDelta".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);

        // 3. 验证 suppressed_hashes 做真实内容 Hash 校验：
        //    即便 suppressed 中登记了旧 hash，若外部改写了磁盘文件，Watcher 必须同步新内容而非误吞
        {
            let mut guard = suppressed.lock().unwrap();
            guard.insert(note.path.clone(), "stale-hash-not-matching-disk".to_string());
        }
        let orig = fs::read_to_string(&note.path).unwrap();
        fs::write(&note.path, format!("{}\n外部并发新词RealHashCheck99", orig)).unwrap();

        let mut synced = false;
        for _ in 0..30 {
            let h = vault
                .search_notes(&SearchQuery {
                    query: "RealHashCheck99".into(),
                    ..Default::default()
                })
                .unwrap();
            if !h.is_empty() {
                synced = true;
                break;
            }
            thread::sleep(Duration::from_millis(80));
        }
        assert!(
            synced,
            "external edit must NOT be swallowed by stale suppressed_hashes entry"
        );

        watcher.stop();
    }
}
