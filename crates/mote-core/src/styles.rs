//! 文档输出文风管理（支持内置 4 档可微调/恢复默认 + 用户自由新建/编辑/删除自定义文风）。
//!
//! 数据存储于 `<vault_root>/.mote/styles.json`：
//! - 仅持久化自定义文风与用户编辑过的内置覆盖，未改动过的内置文风始终使用最新内置默认定义；
//! - 支持按「当次临时选择 → 模板专属文风 → 全局默认文风 → balanced 兜底」三级解析。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::Local;
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::error::{MoteError, Result};
use crate::storage::write_atomic;

pub const DEFAULT_STYLE_ID: &str = "balanced";

const BUILTIN_STYLE_IDS_ORDER: &[&str] = &[
    "balanced",
    "formal",
    "conversational",
    "professional",
];

const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WritingStyleItem {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub prompt: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveWritingStyleInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StyleStoreFile {
    #[serde(default)]
    items: Vec<WritingStyleItem>,
}

fn styles_file_path(vault_root: &Path) -> PathBuf {
    vault_root.join(".mote").join("styles.json")
}

pub fn is_builtin_style_id(id: &str) -> bool {
    BUILTIN_STYLE_IDS_ORDER.contains(&id)
}

/// 返回内置 4 套输出文风定义
pub fn builtin_writing_styles() -> Vec<WritingStyleItem> {
    let default_ts = "2026-12-19T00:00:00+08:00".to_string();
    vec![
        WritingStyleItem {
            id: "balanced".to_string(),
            name: "平衡清晰".to_string(),
            description: "自然书面语，条理清楚，适合大多数常规文档".to_string(),
            prompt: "采用自然、干净、条理清晰的书面中文，客观简洁，既不生硬官僚也不过度口语化。".to_string(),
            builtin: true,
            updated_at: default_ts.clone(),
        },
        WritingStyleItem {
            id: "formal".to_string(),
            name: "正式商务".to_string(),
            description: "措辞严谨克制，适合直接发给客户或正式汇报".to_string(),
            prompt: "采用严谨、克制、得体的正式商务书面语，主谓结构完整，避免口语词、情绪化表达或随意缩写，确保可直接通过邮件发给客户或作为正式汇报文档。".to_string(),
            builtin: true,
            updated_at: default_ts.clone(),
        },
        WritingStyleItem {
            id: "conversational".to_string(),
            name: "自然口语".to_string(),
            description: "保留交流节奏与亲和力，少公文腔".to_string(),
            prompt: "采用轻松、真诚、贴近真人沟通的自然表达，保留说话人的核心语气、生动比喻与交流温度，避免生硬的套话和公文腔，同时去除无意义的口水词和重复。".to_string(),
            builtin: true,
            updated_at: default_ts.clone(),
        },
        WritingStyleItem {
            id: "professional".to_string(),
            name: "专业严谨".to_string(),
            description: "强保留专有名词、技术参数与严谨因果".to_string(),
            prompt: "采用高度专业、精确的行业/技术书面语，严格保留专有名词、英文缩写、数据指标、边界条件与因果推演，表述精确无歧义，杜绝笼统概括。".to_string(),
            builtin: true,
            updated_at: default_ts,
        },
    ]
}

fn validate_style_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 64 {
        return Err(MoteError::InvalidId(id.to_string()));
    }
    let valid = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid || id.starts_with('.') || id.contains("..") {
        return Err(MoteError::InvalidId(id.to_string()));
    }
    Ok(())
}

fn generate_style_id() -> String {
    let mut rng = rand::thread_rng();
    let suffix: String = (0..6)
        .map(|_| {
            let idx = rng.gen_range(0..ID_ALPHABET.len());
            ID_ALPHABET[idx] as char
        })
        .collect();
    format!("style-{}", suffix)
}

static STYLE_STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn style_store_lock() -> &'static Mutex<()> {
    STYLE_STORE_LOCK.get_or_init(|| Mutex::new(()))
}

fn backup_corrupt_styles_file(path: &Path, err: &serde_json::Error) {
    let ts = Local::now().format("%Y%m%d%H%M%S%3f");
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("styles");
    let backup_path = path.with_file_name(format!("{}.corrupt.{}.json", stem, ts));
    match fs::rename(path, &backup_path).or_else(|_| fs::copy(path, &backup_path).map(|_| ())) {
        Ok(()) => {
            eprintln!(
                "[mote-core] WARN: 解析 {} 失败 ({})，已备份损坏原文件至 {} 并回退默认文风",
                path.display(),
                err,
                backup_path.display()
            );
        }
        Err(backup_err) => {
            eprintln!(
                "[mote-core] WARN: 解析 {} 失败 ({})，备份损坏文件至 {} 失败 ({})，回退默认文风",
                path.display(),
                err,
                backup_path.display(),
                backup_err
            );
        }
    }
}

fn load_store_file(vault_root: &Path) -> Result<StyleStoreFile> {
    let path = styles_file_path(vault_root);
    if !path.exists() {
        return Ok(StyleStoreFile::default());
    }
    let raw = fs::read_to_string(&path)?;
    match serde_json::from_str::<StyleStoreFile>(&raw) {
        Ok(store) => Ok(store),
        Err(err) => {
            backup_corrupt_styles_file(&path, &err);
            Ok(StyleStoreFile::default())
        }
    }
}

fn save_store_file(vault_root: &Path, store: &StyleStoreFile) -> Result<()> {
    let path = styles_file_path(vault_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(store)
        .map_err(|e| MoteError::Config(format!("serialize writing styles failed: {}", e)))?;
    write_atomic(&path, json.as_bytes())?;
    Ok(())
}

fn build_writing_styles_list(stored: StyleStoreFile) -> Vec<WritingStyleItem> {
    let mut result: Vec<WritingStyleItem> = Vec::new();

    for preset in builtin_writing_styles() {
        if let Some(overridden) = stored.items.iter().find(|i| i.id == preset.id) {
            let mut item = overridden.clone();
            item.builtin = true;
            result.push(item);
        } else {
            result.push(preset);
        }
    }

    let mut customs: Vec<WritingStyleItem> = stored
        .items
        .into_iter()
        .filter(|i| !is_builtin_style_id(&i.id))
        .map(|mut i| {
            i.builtin = false;
            i
        })
        .collect();
    customs.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    result.extend(customs);
    result
}

/// 列出全部可用文风（内置 4 套置顶按固定顺序，其后是用户自定义文风按更新时间倒序）
pub fn list_writing_styles(vault_root: &Path) -> Result<Vec<WritingStyleItem>> {
    let _guard = style_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let stored = load_store_file(vault_root)?;
    Ok(build_writing_styles_list(stored))
}

/// 新增或编辑文风（支持自定义文风，也支持微调内置文风）
pub fn save_writing_style(
    vault_root: &Path,
    input: SaveWritingStyleInput,
) -> Result<WritingStyleItem> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(MoteError::Config("文风名称不能为空".to_string()));
    }
    let prompt = input.prompt.trim();
    if prompt.is_empty() {
        return Err(MoteError::Config("文风提示词不能为空".to_string()));
    }

    let id = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(existing_id) => {
            validate_style_id(existing_id)?;
            existing_id.to_string()
        }
        None => generate_style_id(),
    };

    let item = WritingStyleItem {
        builtin: is_builtin_style_id(&id),
        id: id.clone(),
        name: name.to_string(),
        description: input.description.trim().to_string(),
        prompt: prompt.to_string(),
        updated_at: Local::now().to_rfc3339(),
    };

    let _guard = style_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut store = load_store_file(vault_root)?;
    if let Some(existing) = store.items.iter_mut().find(|i| i.id == id) {
        *existing = item.clone();
    } else {
        store.items.push(item.clone());
    }
    save_store_file(vault_root, &store)?;
    Ok(item)
}

/// 删除自定义文风（内置文风不可删除，需使用恢复默认）
pub fn delete_writing_style(vault_root: &Path, id: &str) -> Result<Vec<WritingStyleItem>> {
    validate_style_id(id)?;
    if is_builtin_style_id(id) {
        return Err(MoteError::Config(format!(
            "内置文风 '{}' 不可删除，如需还原请使用恢复默认功能",
            id
        )));
    }
    let _guard = style_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut store = load_store_file(vault_root)?;
    let before = store.items.len();
    store.items.retain(|i| i.id != id);
    if store.items.len() == before {
        return Err(MoteError::Config(format!("writing style not found: {}", id)));
    }
    save_store_file(vault_root, &store)?;
    Ok(build_writing_styles_list(store))
}

/// 恢复指定内置文风为系统默认版本
pub fn reset_builtin_writing_style(vault_root: &Path, id: &str) -> Result<WritingStyleItem> {
    validate_style_id(id)?;
    let preset = builtin_writing_styles()
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| MoteError::Config(format!("'{}' 不是内置文风，无法恢复默认", id)))?;

    let _guard = style_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut store = load_store_file(vault_root)?;
    store.items.retain(|i| i.id != id);
    save_store_file(vault_root, &store)?;
    Ok(preset)
}

/// 三级回退解析最终生效的文风：
/// 1. 当次显式指定的文风 ID（卡片临时切换）
/// 2. 模板专属默认文风 ID（`template.default_style`）
/// 3. 全局默认文风 ID（`config.document_writing_style`）
/// 4. 兜底回退内置 `"balanced"`
pub fn resolve_writing_style(
    vault_root: &Path,
    explicit_style_id: Option<&str>,
    template_default_style_id: Option<&str>,
    global_default_style_id: &str,
) -> WritingStyleItem {
    let styles = list_writing_styles(vault_root).unwrap_or_else(|_| builtin_writing_styles());

    let find_by_id = |raw: Option<&str>| -> Option<WritingStyleItem> {
        let trimmed = raw?.trim();
        if trimmed.is_empty() {
            return None;
        }
        styles
            .iter()
            .find(|s| s.id == trimmed)
            .or_else(|| {
                if trimmed == "casual" {
                    styles.iter().find(|s| s.id == "conversational")
                } else {
                    None
                }
            })
            .cloned()
    };

    find_by_id(explicit_style_id)
        .or_else(|| find_by_id(template_default_style_id))
        .or_else(|| find_by_id(Some(global_default_style_id)))
        .or_else(|| find_by_id(Some(DEFAULT_STYLE_ID)))
        .unwrap_or_else(|| builtin_writing_styles().remove(0))
}

/// 格式化文风的 System Prompt 段落
pub fn format_writing_style_directive(style: &WritingStyleItem) -> String {
    format!(
        "【输出文风：{}】{}",
        style.name.trim(),
        style.prompt.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn custom_style_crud_and_three_tier_resolution() {
        let dir = tempdir().unwrap();

        let initial = list_writing_styles(dir.path()).unwrap();
        assert_eq!(initial.len(), 4);
        assert!(initial.iter().all(|s| s.builtin));

        // 新建自定义文风
        let custom = save_writing_style(
            dir.path(),
            SaveWritingStyleInput {
                id: None,
                name: "高管一页纸".into(),
                description: "结论先行，每条不超过两句话".into(),
                prompt: "始终采用金字塔原则，结论先行，用极简要点呈现核心决策与数据。".into(),
            },
        )
        .unwrap();
        assert!(!custom.builtin);
        assert!(custom.id.starts_with("style-"));

        let all = list_writing_styles(dir.path()).unwrap();
        assert_eq!(all.len(), 5);

        // 三级优先级验证：显式 > 模板专属 > 全局默认
        let r1 = resolve_writing_style(dir.path(), Some("formal"), Some(&custom.id), "balanced");
        assert_eq!(r1.id, "formal");

        let r2 = resolve_writing_style(dir.path(), None, Some(&custom.id), "balanced");
        assert_eq!(r2.id, custom.id);
        assert_eq!(r2.name, "高管一页纸");

        let r3 = resolve_writing_style(dir.path(), None, None, "professional");
        assert_eq!(r3.id, "professional");

        // 删除自定义文风后，绑定了该文风的模板优雅回退至全局默认
        let after_del = delete_writing_style(dir.path(), &custom.id).unwrap();
        assert_eq!(after_del.len(), 4);
        let fallback = resolve_writing_style(dir.path(), None, Some(&custom.id), "formal");
        assert_eq!(fallback.id, "formal");

        // 修改内置文风并恢复默认
        let edited_builtin = save_writing_style(
            dir.path(),
            SaveWritingStyleInput {
                id: Some("formal".into()),
                name: "我的客户汇报风".into(),
                description: "更简洁".into(),
                prompt: "正式且精简".into(),
            },
        )
        .unwrap();
        assert!(edited_builtin.builtin);
        assert_eq!(
            resolve_writing_style(dir.path(), Some("formal"), None, "balanced").name,
            "我的客户汇报风"
        );
        let reset = reset_builtin_writing_style(dir.path(), "formal").unwrap();
        assert_eq!(reset.name, "正式商务");
    }

    #[test]
    fn resolve_writing_style_aliases_casual_to_conversational_and_backs_up_corrupt_store() {
        let dir = tempdir().unwrap();

        let aliased = resolve_writing_style(dir.path(), Some("casual"), None, "balanced");
        assert_eq!(aliased.id, "conversational");

        let store_path = styles_file_path(dir.path());
        fs::create_dir_all(store_path.parent().unwrap()).unwrap();
        fs::write(&store_path, "{corrupt styles json").unwrap();

        let styles = list_writing_styles(dir.path()).unwrap();
        assert_eq!(styles.len(), 4);

        let backups: Vec<_> = fs::read_dir(store_path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("styles.corrupt.") && name.ends_with(".json"))
            .collect();
        assert_eq!(backups.len(), 1, "expected corrupt styles backup, found {:?}", backups);
    }
}
