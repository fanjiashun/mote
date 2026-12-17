use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::Local;
use rand::Rng;
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::error::Result;

    /// 原子写盘：先写入同目录临时文件 -> 原子 rename，保障进程崩溃/并发读取时绝无半写损坏；
    /// `f.sync_data()` 在 macOS APFS 仍会触发 F_FULLFSYNC 级 ~9ms 物理屏障，故与 SQLite `synchronous = NORMAL` 保持一致，
    /// 避免每次单条笔记保存/自动保存承受 ~10ms 同步阻塞（如需硬断电落盘由调用方显式 `sync_dir`）。
    pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.exists() {
                fs::create_dir_all(parent)?;
            }
        }
        let rand_suffix: u32 = rand::thread_rng().gen();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        let tmp_path = path.with_file_name(format!(".{}.tmp-{}-{}", file_name, std::process::id(), rand_suffix));

        let write_res = (|| -> std::io::Result<()> {
            let mut f = File::create(&tmp_path)?;
            f.write_all(data)?;
            Ok(())
        })();

        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }

        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }

        Ok(())
    }

/// 高吞吐原子写盘（用于批量重洗/删流/改名流）：
/// 先写入同目录临时文件 -> 原子 rename（省略单文件 `sync_all()`），
/// 由调用方在批次结束时调用一次 `sync_dir` 统一刷盘，避免万次 fsync 导致磁盘卡顿。
pub fn write_atomic_fast(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    let rand_suffix: u32 = rand::thread_rng().gen();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let tmp_path = path.with_file_name(format!(
        ".{}.tmp-{}-{}",
        file_name,
        std::process::id(),
        rand_suffix
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(data)?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    Ok(())
}

/// 批量写盘内部路径（父目录已确认存在、且文件名已知为合法 ASCII 笔记 ID）：
/// 省去每次 `parent.exists()` stat 与 UTF-8 路径解析，并用栈原子计数器替代 `thread_rng` 命名临时文件。
pub fn write_atomic_fast_in_existing_dir(dir: &Path, file_name: &str, data: &[u8]) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let target = dir.join(file_name);
    let tmp_path = dir.join(format!(".{}.tmp-{}-{}", file_name, std::process::id(), seq));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(data)?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    if let Err(e) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    Ok(())
}

/// 原子写盘（私有权限 `0600`，用于保存含 API Key 等敏感字段的配置文件）
pub fn write_atomic_private(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let rand_suffix: u32 = rand::thread_rng().gen();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let tmp_path = path.with_file_name(format!(
        ".{}.tmp-{}-{}",
        file_name,
        std::process::id(),
        rand_suffix
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    Ok(())
}

/// 批次写盘结束后的目录级 fsync（在不支持目录 sync 的平台上安全静默忽略）
pub fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

/// 主动向操作系统归还进程堆分配器中已释放但尚未还给内核的空闲内存页。
///
/// 原理说明：
/// - 在 macOS 上，本地 ONNX 模型卸载、大批量重建索引或离线 WAV 转写结束后，即使 Rust/C++ 对象
///   已经 `drop`/`free`，libmalloc 的 zone magazine/cache 往往仍会保留大量未回收的物理页，
///   导致 `footprint` 与活动监视器内存长期滞留在峰值附近；
/// - 通过系统 libSystem 的标准接口 `malloc_zone_pressure_relief(NULL, 0)`（`zone = NULL` 扫描全部
///   malloc zone，`goal = 0` 尽可能归还所有空闲页），可立即将空闲堆页交还 OS 内核；
/// - 非 macOS 平台安全 no-op。
///
/// 使用约束：
/// - 仅用于低频大内存脉冲结束边界（大模型在锁外 `drop` 之后、全量重建索引缓冲释放之后、
///   离线转写结束之后）；
/// - 禁止放进高频热路径（如单次保存笔记、单条搜索/分词、逐帧音频回调），以免引入全局
///   zone 扫描锁竞争与缺页开销。
pub fn release_unused_heap_memory() {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: `zone = NULL, goal = 0` 是 macOS `<malloc/malloc.h>` 定义的标准调用方式，
        // 线程安全地扫描所有 malloc zone 并归还空闲内存页，不触碰任何活跃对象。
        let _ = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }
}

pub fn sha256_hex(content: &str) -> String {
    sha256_hex_bytes(content.as_bytes())
}

pub fn sha256_hex_bytes(bytes: &[u8]) -> String {
    const HEX_LUT: &[u8; 16] = b"0123456789abcdef";
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = [0u8; 64];
    for (i, &b) in digest.iter().enumerate() {
        out[i * 2] = HEX_LUT[(b >> 4) as usize];
        out[i * 2 + 1] = HEX_LUT[(b & 0x0f) as usize];
    }
    // SAFETY: HEX_LUT 仅含 ASCII 字符
    String::from_utf8(out.to_vec()).expect("valid ascii hex")
}

pub fn save_conflict_copy(conflicts_dir: &Path, note_id: &str, content: &str) -> Result<PathBuf> {
    fs::create_dir_all(conflicts_dir)?;
    let now = Local::now();
    let ts = now.format("%Y%m%d-%H%M%S-%3f");
    let suffix: u16 = rand::thread_rng().gen();
    let path = conflicts_dir.join(format!("{}-conflict-{}-{:04x}.md", note_id, ts, suffix));
    write_atomic(&path, content.as_bytes())?;
    Ok(path)
}

fn normalize_asset_ref(raw_target: &str) -> Option<String> {
    let trimmed = raw_target
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned = trimmed
        .replace('\\', "/")
        .split('?')
        .next()
        .unwrap_or("")
        .split('#')
        .next()
        .unwrap_or("")
        .to_string();
    let stripped = cleaned
        .strip_prefix("../")
        .or_else(|| cleaned.strip_prefix("./"))
        .unwrap_or(&cleaned);
    if stripped.starts_with("assets/") && stripped.len() > "assets/".len() {
        Some(stripped.to_string())
    } else {
        None
    }
}

/// 从 Markdown 正文中提取所有指向 `assets/` 的相对附件路径（标准化为 `assets/<id>/<file>`）：
/// 同时兼容图片 `![alt](path)`、普通 Markdown 链接 `[name](path)`、尖括号路径及 HTML `<img>`/`<a>`/`<source>`。
pub fn extract_referenced_assets(body: &str) -> HashSet<String> {
    if !body.contains("assets/") && !body.contains("assets\\") {
        return HashSet::new();
    }
    static MD_LINK_RE: OnceLock<Regex> = OnceLock::new();
    static HTML_ATTR_RE: OnceLock<Regex> = OnceLock::new();
    let md_re = MD_LINK_RE.get_or_init(|| {
        Regex::new(r#"!?\[[^\]]*\]\(\s*(?:<([^>\r\n]+)>|([^)\s\r\n]+))(?:\s+(?:"[^"]*"|'[^']*'))?\s*\)"#)
            .expect("valid markdown asset regex")
    });
    let html_re = HTML_ATTR_RE.get_or_init(|| {
        Regex::new(r#"(?i)<(?:img|a|source|audio|video)\b[^>]*?\b(?:src|href)\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s>]+))"#)
            .expect("valid html asset regex")
    });

    let mut refs = HashSet::new();
    for cap in md_re.captures_iter(body) {
        if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
            if let Some(norm) = normalize_asset_ref(m.as_str()) {
                refs.insert(norm);
            }
        }
    }
    for cap in html_re.captures_iter(body) {
        if let Some(m) = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)) {
            if let Some(norm) = normalize_asset_ref(m.as_str()) {
                refs.insert(norm);
            }
        }
    }
    refs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_asset_references() {
        let body = concat!(
            "看图 ![架构](../assets/20261216-190630-a1b2/p1.png) ",
            "和普通链接 [设计稿](../assets/20261216-190630-a1b2/spec.pdf) ",
            "和 HTML <img src=\"../assets/20261216-190630-a1b2/h1.jpg\" alt=\"x\"> ",
            "和 <a href='./assets/20261216-190630-a1b2/doc.zip'>下载</a> ",
            "和 ![远端](https://a.com/x.png)"
        );
        let refs = extract_referenced_assets(body);
        assert!(refs.contains("assets/20261216-190630-a1b2/p1.png"));
        assert!(refs.contains("assets/20261216-190630-a1b2/spec.pdf"));
        assert!(refs.contains("assets/20261216-190630-a1b2/h1.jpg"));
        assert!(refs.contains("assets/20261216-190630-a1b2/doc.zip"));
        assert_eq!(refs.len(), 4);
    }

    #[test]
    fn sha256_lut_and_conflict_copy_uniqueness() {
        assert_eq!(
            sha256_hex("hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        let dir = tempfile::tempdir().unwrap();
        let p1 = save_conflict_copy(dir.path(), "n1", "first").unwrap();
        let p2 = save_conflict_copy(dir.path(), "n1", "second").unwrap();
        assert_ne!(p1, p2);
        assert_eq!(fs::read_to_string(&p1).unwrap(), "first");
        assert_eq!(fs::read_to_string(&p2).unwrap(), "second");
    }

    #[test]
    fn release_unused_heap_memory_is_safe_to_call() {
        // 模拟大块临时堆内存分配与释放后调用归还函数，验证单线程与多线程下均安全无崩溃
        let mut buf: Vec<u8> = vec![0xA5; 4 * 1024 * 1024];
        assert_eq!(buf[0], 0xA5);
        buf.clear();
        drop(buf);

        release_unused_heap_memory();
        release_unused_heap_memory();

        let handles: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    let tmp = vec![1u64; 64 * 1024];
                    drop(tmp);
                    release_unused_heap_memory();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }
}
