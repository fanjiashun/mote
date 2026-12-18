use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use chrono::{DateTime, Local};
use regex::Regex;
use walkdir::{DirEntry, WalkDir};

use crate::error::Result;
use crate::frontmatter::validate_note_id;
use crate::model::{DirTopicMode, ImportOptions};
use crate::organize::{is_generic_topic_name, is_placeholder_topic};

/// 导入源目录中的非 Markdown 附件索引（用于高效解析 Obsidian `![[...]]` 与本地相对路径图片）
pub struct SourceAssetIndex {
    source_root: PathBuf,
    source_root_canon: PathBuf,
    /// 标准化相对路径（`/` 分隔）-> 绝对路径
    by_rel_path: HashMap<String, PathBuf>,
    /// 小写标准化相对路径 -> 绝对路径（兼容 macOS 大小写不敏感引用）
    by_rel_path_lower: HashMap<String, PathBuf>,
    /// 文件名（basename）-> 所有同名附件绝对路径列表
    by_file_name: HashMap<String, Vec<PathBuf>>,
    /// 小写文件名 -> 所有同名附件绝对路径列表
    by_file_name_lower: HashMap<String, Vec<PathBuf>>,
}

impl SourceAssetIndex {
    pub fn build(source_root: &Path, non_md_paths: &[PathBuf]) -> Self {
        let source_root_canon =
            fs::canonicalize(source_root).unwrap_or_else(|_| source_root.to_path_buf());
        let mut by_rel_path = HashMap::with_capacity(non_md_paths.len());
        let mut by_rel_path_lower = HashMap::with_capacity(non_md_paths.len());
        let mut by_file_name: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let mut by_file_name_lower: HashMap<String, Vec<PathBuf>> = HashMap::new();

        for abs in non_md_paths {
            if let Ok(rel) = abs.strip_prefix(source_root) {
                let norm = normalize_rel_path(rel);
                let lower = norm.to_lowercase();
                by_rel_path.insert(norm, abs.clone());
                by_rel_path_lower.entry(lower).or_insert_with(|| abs.clone());
            }
            if let Some(name) = abs.file_name().and_then(|s| s.to_str()) {
                by_file_name
                    .entry(name.to_string())
                    .or_default()
                    .push(abs.clone());
                by_file_name_lower
                    .entry(name.to_lowercase())
                    .or_default()
                    .push(abs.clone());
            }
        }

        Self {
            source_root: source_root.to_path_buf(),
            source_root_canon,
            by_rel_path,
            by_rel_path_lower,
            by_file_name,
            by_file_name_lower,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.by_rel_path.is_empty()
    }

    /// 按优先级解析附件实体路径：
    /// 1. 相对于当前 `.md` 所在目录的相对路径
    /// 2. 相对于导入根目录 `source_root` 的相对路径
    /// 3. 按 basename 全局查找（同名冲突时优先选与当前 `.md` 共享最长公共目录前缀的文件）
    pub fn resolve(&self, md_path: &Path, raw_target: &str) -> Option<PathBuf> {
        let cleaned = strip_query_and_fragment(raw_target.trim());
        if cleaned.is_empty() {
            return None;
        }
        let decoded = percent_decode_lossy(cleaned);
        let candidates = if decoded != cleaned {
            vec![cleaned.to_string(), decoded]
        } else {
            vec![cleaned.to_string()]
        };

        let md_dir = md_path.parent().unwrap_or(&self.source_root);
        for cand in &candidates {
            let norm_cand = cand.replace('\\', "/");
            let trimmed = norm_cand.trim_start_matches("./");

            // 1. 相对于当前 .md 所在目录（校验规范路径不越出导入根目录，防止路径穿越）
            let rel_to_md = md_dir.join(trimmed);
            if rel_to_md.is_file() {
                if let Ok(canon) = fs::canonicalize(&rel_to_md) {
                    if canon.starts_with(&self.source_root_canon) {
                        return Some(rel_to_md);
                    }
                }
            }

            // 2. 相对于导入根目录
            let root_key = trimmed.trim_start_matches('/').to_string();
            if let Some(found) = self.by_rel_path.get(&root_key) {
                return Some(found.clone());
            }
            if let Some(found) = self.by_rel_path_lower.get(&root_key.to_lowercase()) {
                return Some(found.clone());
            }

            // 3. 按文件名（basename）查找，同名时按与当前笔记的公共路径前缀最长者消歧
            let basename = Path::new(&root_key)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if !basename.is_empty() {
                if let Some(list) = self
                    .by_file_name
                    .get(basename)
                    .or_else(|| self.by_file_name_lower.get(&basename.to_lowercase()))
                {
                    if list.len() == 1 {
                        return Some(list[0].clone());
                    }
                    if !list.is_empty() {
                        return pick_closest_path(md_path, list);
                    }
                }
            }
        }

        None
    }
}

pub struct ScannedSource {
    pub md_paths: Vec<PathBuf>,
    pub asset_index: SourceAssetIndex,
}

/// 扫描源目录，分离 `.md` 笔记与非 Markdown 附件，按选项跳过隐藏目录与排除路径
pub fn scan_source_dir(source_dir: &Path, options: &ImportOptions) -> ScannedSource {
    let mut md_paths = Vec::new();
    let mut non_md_paths = Vec::new();

    let normalized_excludes: Vec<String> = options
        .exclude_dirs
        .iter()
        .map(|s| s.trim().replace('\\', "/").trim_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let walker = WalkDir::new(source_dir)
        .into_iter()
        .filter_entry(|e| should_visit_entry(e, source_dir, options.skip_hidden, &normalized_excludes));

    for entry in walker.filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if options.skip_hidden && is_hidden_name(path) {
            continue;
        }
        let is_md = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("md"))
            .unwrap_or(false);
        if is_md {
            md_paths.push(path.to_path_buf());
        } else if options.resolve_obsidian_embeds {
            non_md_paths.push(path.to_path_buf());
        }
    }

    md_paths.sort();
    non_md_paths.sort();

    ScannedSource {
        md_paths,
        asset_index: SourceAssetIndex::build(source_dir, &non_md_paths),
    }
}

/// 单流极简目录映射结果：至多 1 个最具体的主瀑布流 + 其余祖先目录降级为高召回 tags
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedDirClues {
    pub primary_topic: Option<String>,
    pub dir_tags: Vec<String>,
}

/// 从文件相对路径提取单流目录线索（单流极简原则）：
/// - 取最具体且非空泛容器词的子目录名作为唯一 `primary_topic`（若全为泛词则退取最后一级有效目录名）；
/// - 其余所有祖先/未入选目录名全部降级为 `dir_tags`，保留完整目录检索线索而不制造多流叠加。
pub fn extract_dir_clues(
    source_dir: &Path,
    md_path: &Path,
    mode: DirTopicMode,
) -> ExtractedDirClues {
    if mode == DirTopicMode::None {
        return ExtractedDirClues::default();
    }
    let Ok(rel) = md_path.strip_prefix(source_dir) else {
        return ExtractedDirClues::default();
    };
    let Some(parent) = rel.parent() else {
        return ExtractedDirClues::default();
    };

    let mut seen = BTreeSet::new();
    let mut segments = Vec::new();
    for comp in parent.components() {
        if let Component::Normal(os) = comp {
            let seg = os.to_string_lossy().trim().to_string();
            if seg.is_empty() || seg.starts_with('.') {
                continue;
            }
            if seen.insert(seg.clone()) {
                segments.push(seg);
            }
        }
    }
    if segments.is_empty() {
        return ExtractedDirClues::default();
    }

    // 从最具体子目录（倒序）优先挑选非泛词、非占位词目录作为唯一主瀑布流
    let primary_idx = segments
        .iter()
        .rposition(|s| !is_generic_topic_name(s) && !is_placeholder_topic(s))
        .or_else(|| segments.iter().rposition(|s| !is_placeholder_topic(s)));

    let Some(idx) = primary_idx else {
        return ExtractedDirClues {
            primary_topic: None,
            dir_tags: segments,
        };
    };

    let primary_topic = Some(segments[idx].clone());
    let dir_tags = segments
        .into_iter()
        .enumerate()
        .filter_map(|(i, s)| if i == idx { None } else { Some(s) })
        .collect();

    ExtractedDirClues {
        primary_topic,
        dir_tags,
    }
}

/// 从文件相对路径提取单流 `topics`（至多 1 个最具体主瀑布流；兼容旧调用方）
pub fn extract_dir_topics(
    source_dir: &Path,
    md_path: &Path,
    mode: DirTopicMode,
) -> Vec<String> {
    extract_dir_clues(source_dir, md_path, mode)
        .primary_topic
        .into_iter()
        .collect()
}

/// 读取源文件的真实创建时间与修改时间（保证 `created_at <= updated_at`，避免复制导致时间倒挂）
pub fn extract_file_timestamps(path: &Path, fallback: DateTime<Local>) -> (DateTime<Local>, DateTime<Local>) {
    let Ok(meta) = fs::metadata(path) else {
        return (fallback, fallback);
    };
    let updated_at = meta
        .modified()
        .ok()
        .map(DateTime::<Local>::from)
        .unwrap_or(fallback);
    let created_raw = meta
        .created()
        .ok()
        .map(DateTime::<Local>::from)
        .unwrap_or(updated_at);
    let created_at = if created_raw > updated_at {
        updated_at
    } else {
        created_raw
    };
    (created_at, updated_at)
}

pub struct RewriteResult {
    pub body: String,
    pub copied_assets: usize,
    pub missing_assets: Vec<String>,
}

/// 将正文中的 Obsidian 嵌入 `![[file]]` / `![[file|width]]` 与本地相对路径图片
/// 重写为 Mote 标准 `![alt](../assets/<note_id>/<file>)` 并通过回调落盘附件。
pub fn rewrite_embedded_assets<F>(
    body: &str,
    md_path: &Path,
    source_dir: &Path,
    asset_index: &SourceAssetIndex,
    dry_run: bool,
    mut save_asset: F,
) -> Result<RewriteResult>
where
    F: FnMut(&str, &[u8]) -> Result<String>,
{
    if !body.contains("![[") && !body.contains("](") {
        return Ok(RewriteResult {
            body: body.to_string(),
            copied_assets: 0,
            missing_assets: Vec::new(),
        });
    }

    static WIKI_EMBED_RE: OnceLock<Regex> = OnceLock::new();
    static MD_IMG_RE: OnceLock<Regex> = OnceLock::new();
    let wiki_re = WIKI_EMBED_RE
        .get_or_init(|| Regex::new(r#"!\[\[([^\[\]\r\n]+)\]\]"#).expect("valid wiki embed regex"));
    let md_img_re = MD_IMG_RE.get_or_init(|| {
        Regex::new(r#"!\[([^\]]*)\]\(\s*(?:<([^>\r\n]+)>|([^)\r\n]+))\s*\)"#)
            .expect("valid md image regex")
    });

    let rel_md_label = md_path
        .strip_prefix(source_dir)
        .map(normalize_rel_path)
        .unwrap_or_else(|_| md_path.to_string_lossy().to_string());

    let mut copied_map: HashMap<PathBuf, String> = HashMap::new();
    let mut copied_assets = 0usize;
    let mut missing_assets = Vec::new();
    let mut out_lines = Vec::new();
    let mut in_fence = false;

    for segment in body.split_inclusive('\n') {
        let trimmed = segment.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out_lines.push(segment.to_string());
            continue;
        }
        if in_fence {
            out_lines.push(segment.to_string());
            continue;
        }

        let mut line = segment.to_string();

        // 1. 转换 Obsidian ![[target]] 或 ![[target|width_or_alias]]
        if line.contains("![[") {
            let mut replaced = String::with_capacity(line.len());
            let mut last = 0usize;
            for cap in wiki_re.captures_iter(&line) {
                let m = cap.get(0).unwrap();
                replaced.push_str(&line[last..m.start()]);
                let inner = cap.get(1).unwrap().as_str();
                let (raw_target, raw_alias) = match inner.split_once('|') {
                    Some((t, a)) => (t.trim(), Some(a.trim())),
                    None => (inner.trim(), None),
                };

                // 跳过指向其他 Markdown 笔记的内嵌（如 ![[某笔记]] 或 ![[a.md]]）
                let target_no_frag = strip_query_and_fragment(raw_target);
                let ext = Path::new(target_no_frag)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_lowercase());
                let is_note_embed = ext.is_none() || ext.as_deref() == Some("md");

                if is_note_embed {
                    replaced.push_str(m.as_str());
                } else if let Some(abs_src) = asset_index.resolve(md_path, target_no_frag) {
                    let rel_dest = if let Some(existing) = copied_map.get(&abs_src) {
                        existing.clone()
                    } else {
                        let fname = abs_src
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("attachment");
                        let dest = if dry_run {
                            format!("../assets/<dry-run>/{}", fname)
                        } else {
                            let bytes = fs::read(&abs_src)?;
                            save_asset(fname, &bytes)?
                        };
                        copied_assets += 1;
                        copied_map.insert(abs_src.clone(), dest.clone());
                        dest
                    };

                    let alt = build_alt_text(target_no_frag, raw_alias);
                    if is_image_ext(ext.as_deref()) {
                        replaced.push_str(&format!("![{}]({})", alt, rel_dest));
                    } else {
                        replaced.push_str(&format!("[{}]({})", alt, rel_dest));
                    }
                } else {
                    missing_assets.push(format!("{}: {}", rel_md_label, raw_target));
                    replaced.push_str(m.as_str());
                }
                last = m.end();
            }
            replaced.push_str(&line[last..]);
            line = replaced;
        }

        // 2. 转换本地相对路径标准 Markdown 图片 ![alt](local/path.png)（保留在线 URL 与已有 assets/ 路径）
        if line.contains("![") && line.contains("](") {
            let mut replaced = String::with_capacity(line.len());
            let mut last = 0usize;
            for cap in md_img_re.captures_iter(&line) {
                let m = cap.get(0).unwrap();
                replaced.push_str(&line[last..m.start()]);
                let alt = cap.get(1).map(|g| g.as_str()).unwrap_or("");
                let raw_path = cap
                    .get(2)
                    .or_else(|| cap.get(3))
                    .map(|g| g.as_str().trim())
                    .unwrap_or("");

                if is_remote_or_mote_asset(raw_path) {
                    replaced.push_str(m.as_str());
                } else if let Some(abs_src) = asset_index.resolve(md_path, raw_path) {
                    let rel_dest = if let Some(existing) = copied_map.get(&abs_src) {
                        existing.clone()
                    } else {
                        let fname = abs_src
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("image.png");
                        let dest = if dry_run {
                            format!("../assets/<dry-run>/{}", fname)
                        } else {
                            let bytes = fs::read(&abs_src)?;
                            save_asset(fname, &bytes)?
                        };
                        copied_assets += 1;
                        copied_map.insert(abs_src.clone(), dest.clone());
                        dest
                    };
                    replaced.push_str(&format!("![{}]({})", alt, rel_dest));
                } else {
                    replaced.push_str(m.as_str());
                }
                last = m.end();
            }
            replaced.push_str(&line[last..]);
            line = replaced;
        }

        out_lines.push(line);
    }

    Ok(RewriteResult {
        body: out_lines.concat(),
        copied_assets,
        missing_assets,
    })
}

fn should_visit_entry(
    entry: &DirEntry,
    source_dir: &Path,
    skip_hidden: bool,
    excludes: &[String],
) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    if skip_hidden && is_hidden_name(entry.path()) {
        return false;
    }
    if excludes.is_empty() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    let rel = entry
        .path()
        .strip_prefix(source_dir)
        .map(normalize_rel_path)
        .unwrap_or_default();
    !excludes.iter().any(|ex| {
        name.as_ref() == ex.as_str()
            || rel == *ex
            || rel.starts_with(&format!("{}/", ex))
    })
}

fn is_hidden_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.starts_with('.'))
        .unwrap_or(false)
}

fn normalize_rel_path(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn strip_query_and_fragment(raw: &str) -> &str {
    let no_frag = raw.split('#').next().unwrap_or(raw);
    no_frag.split('?').next().unwrap_or(no_frag).trim()
}

fn is_remote_or_mote_asset(path: &str) -> bool {
    let trimmed = path.trim();
    let lower = trimmed.to_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("file://")
    {
        return true;
    }
    // 仅跳过已符合 Mote 专属资产路径格式 `../assets/<YYYYMMDD-HHMMSS-xxxx>/<file>` 的链接，
    // 避免误跳过外部 Obsidian/Typora 笔记常见的 `assets/foo.png`、`./assets/foo.png` 或 `../assets/foo.png`
    if let Some(rest) = trimmed.strip_prefix("../assets/") {
        if let Some((note_id, file_part)) = rest.split_once('/') {
            if !file_part.is_empty() && (note_id == "<dry-run>" || looks_like_mote_note_id(note_id))
            {
                return true;
            }
        }
    }
    false
}

fn looks_like_mote_note_id(id: &str) -> bool {
    if validate_note_id(id).is_err() {
        return false;
    }
    let bytes = id.as_bytes();
    // 标准 Mote 笔记 ID 前缀：YYYYMMDD-HHMMSS-xxxx（16 字节日期时间前缀 + 随机/序号后缀）
    bytes.len() >= 19
        && bytes[8] == b'-'
        && bytes[15] == b'-'
        && bytes[..8].iter().all(|b| b.is_ascii_digit())
        && bytes[9..15].iter().all(|b| b.is_ascii_digit())
}

fn is_image_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif" | "heic")
    )
}

fn build_alt_text(target: &str, alias: Option<&str>) -> String {
    if let Some(a) = alias {
        let trimmed = a.trim();
        // 忽略 Obsidian 尺寸语法（如 `|697` 或 `|600x400`）
        let is_size_spec = !trimmed.is_empty()
            && trimmed
                .chars()
                .all(|c| c.is_ascii_digit() || c == 'x' || c == 'X');
        if !trimmed.is_empty() && !is_size_spec {
            return trimmed.to_string();
        }
    }
    Path::new(target)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("image")
        .to_string()
}

fn pick_closest_path(md_path: &Path, candidates: &[PathBuf]) -> Option<PathBuf> {
    let md_comps: Vec<_> = md_path
        .parent()
        .map(|p| p.components().collect())
        .unwrap_or_default();

    candidates
        .iter()
        .max_by_key(|cand| {
            let cand_comps: Vec<_> = cand
                .parent()
                .map(|p| p.components().collect())
                .unwrap_or_default();
            md_comps
                .iter()
                .zip(cand_comps.iter())
                .take_while(|(a, b)| a == b)
                .count()
        })
        .cloned()
}

fn percent_decode_lossy(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn extract_dir_clues_picks_most_specific_stream_and_demotes_ancestors_to_tags() {
        let root = Path::new("/tmp/obs");
        let md = Path::new("/tmp/obs/项目/深圳远邦/随手记.md");
        let clues = extract_dir_clues(root, md, DirTopicMode::AllLevels);
        assert_eq!(clues.primary_topic.as_deref(), Some("深圳远邦"));
        assert_eq!(clues.dir_tags, vec!["项目"]);

        // 多层具体目录：最具体非泛词目录为主流，上层降级为 tags
        let md2 = Path::new("/tmp/obs/AI漫剧/边防旧事/场景/17.md");
        let clues2 = extract_dir_clues(root, md2, DirTopicMode::AllLevels);
        assert_eq!(clues2.primary_topic.as_deref(), Some("场景"));
        assert_eq!(clues2.dir_tags, vec!["AI漫剧", "边防旧事"]);

        // 末尾是空泛词时自动上溯挑选有具体语义的父目录作主流
        let md3 = Path::new("/tmp/obs/深圳远邦/记录/day1.md");
        let clues3 = extract_dir_clues(root, md3, DirTopicMode::AllLevels);
        assert_eq!(clues3.primary_topic.as_deref(), Some("深圳远邦"));
        assert_eq!(clues3.dir_tags, vec!["记录"]);
    }

    #[test]
    fn rewrite_embedded_assets_copies_external_assets_dir_but_skips_mote_native_assets() {
        let dir = tempdir().unwrap();
        let src = dir.path();
        fs::create_dir_all(src.join("assets")).unwrap();
        fs::write(src.join("assets/shot.png"), b"png-bytes").unwrap();
        let md_path = src.join("note.md");
        fs::write(&md_path, "").unwrap();

        let scanned = scan_source_dir(src, &ImportOptions::default());
        let body = concat!(
            "![外部相对图](assets/shot.png)\n",
            "![带点相对图](./assets/shot.png)\n",
            "![已有Mote图](../assets/20261218-100000-abcd/keep.png)\n"
        );
        let res = rewrite_embedded_assets(
            body,
            &md_path,
            src,
            &scanned.asset_index,
            false,
            |fname, _| Ok(format!("../assets/20261218-120000-new1/{}", fname)),
        )
        .unwrap();
        assert_eq!(res.copied_assets, 1);
        assert!(res
            .body
            .contains("![外部相对图](../assets/20261218-120000-new1/shot.png)"));
        assert!(res
            .body
            .contains("![带点相对图](../assets/20261218-120000-new1/shot.png)"));
        assert!(res
            .body
            .contains("![已有Mote图](../assets/20261218-100000-abcd/keep.png)"));
    }
}
