//! 基于「导出 Word」隐式定稿信号的 AI 文档写作习惯与术语自学习引擎（策略 B：稳健防误学）。
//!
//! 工作流：
//! 1. AI 按模板生成文档完成后，静默保存一份轻量的「AI 初稿快照」到 `.mote/learning/drafts/<note_id>.json`；
//! 2. 用户修改润色并触发「导出为 Word 文档」时，后台异步比对「AI 初稿」与「导出终稿」；
//! 3. 严格过滤单次会议/文档的新增事实、人名与业务数据，只提炼跨文档可复用的结构/文风/术语偏好；
//! 4. 策略 B 防误学：首次观察记为 `candidate`（观察中 1/2），同一习惯累计 ≥ 2 次（或用户手动确认）自动晋升为 `active`；
//! 5. 术语纠偏联动：当 `terminology` 条目晋升为 `active` 时，自动返回正确术语同步至 ASR 热词表。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::Local;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{MoteError, Result};
use crate::llm::{ChatMessage, LlmClient};
use crate::storage::write_atomic;
use crate::templates::{SUMMARY_END_MARKER, SUMMARY_START_MARKER};

/// 自动晋升为正式生效规则所需的最小观察次数（策略 B）
pub const AUTO_PROMOTE_MIN_HITS: u32 = 2;
/// 正式生效规则上限（防止 System Prompt 膨胀）
const MAX_ACTIVE_PREFERENCES: usize = 12;
/// 观察中候选规则上限
const MAX_CANDIDATE_PREFERENCES: usize = 20;
/// 最多保留的 AI 初稿快照份数（超出按修改时间裁剪最旧文件，防万级库目录膨胀）
const MAX_DRAFT_SNAPSHOTS: usize = 200;
/// 触发学习所需的最小有效文本改动字符数
const MIN_MEANINGFUL_DIFF_CHARS: usize = 4;

const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PreferenceCategory {
    /// 结构与版式习惯（如：行动项改用表格、省略某固定章节、固定抬头字段）
    Structure,
    /// 措辞与称呼习惯（如：将 [我]/[对方] 改写为「我方/客户方」、更精炼短句）
    Tone,
    /// 专有名词与固定术语纠偏（错词 → 正确写法，生效后联动 ASR 热词表）
    Terminology,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PreferenceStatus {
    /// 观察中（尚未自动注入 Prompt，等待再次确认或用户手动启用）
    Candidate,
    /// 已生效（自动注入下次文档生成，术语条目同步至 ASR 热词表）
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedPreference {
    pub id: String,
    pub category: PreferenceCategory,
    /// `"global"` 表示全局文档生效，或填写具体 `template_id` 表示仅对该模板生效
    pub scope: String,
    /// 简明清晰的中文规则描述
    pub rule: String,
    /// 仅 `Terminology`：常见识别/生成错误写法
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrong_term: Option<String>,
    /// 仅 `Terminology`：用户期望的标准正确写法（将同步至 ASR 热词表）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correct_term: Option<String>,
    pub hits: u32,
    pub status: PreferenceStatus,
    #[serde(default)]
    pub synced_to_hotwords: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreferenceStore {
    #[serde(default)]
    pub items: Vec<LearnedPreference>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftSnapshot {
    pub note_id: String,
    pub template_id: String,
    pub template_name: String,
    #[serde(default = "default_snapshot_style_id")]
    pub style_id: String,
    #[serde(default = "default_snapshot_style_name")]
    pub style_name: String,
    pub draft_markdown: String,
    pub generated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_learned_hash: Option<String>,
}

fn default_snapshot_style_id() -> String {
    "balanced".to_string()
}

fn default_snapshot_style_name() -> String {
    "平衡清晰".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LearningOutcome {
    pub analyzed: bool,
    pub added_candidates: usize,
    pub updated_hits: usize,
    pub promoted_to_active: usize,
    pub newly_synced_hotwords: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct DiffExtractionPayload {
    #[serde(default)]
    findings: Vec<DiffFinding>,
}

#[derive(Debug, Clone, Deserialize)]
struct DiffFinding {
    #[serde(default)]
    matched_id: Option<String>,
    #[serde(default)]
    category: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    rule: String,
    #[serde(default)]
    wrong_term: Option<String>,
    #[serde(default)]
    correct_term: Option<String>,
}

fn learning_dir(vault_root: &Path) -> PathBuf {
    vault_root.join(".mote").join("learning")
}

fn drafts_dir(vault_root: &Path) -> PathBuf {
    learning_dir(vault_root).join("drafts")
}

fn preferences_file(vault_root: &Path) -> PathBuf {
    learning_dir(vault_root).join("preferences.json")
}

fn safe_note_filename(note_id: &str) -> Result<String> {
    let trimmed = note_id.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err(MoteError::Config(format!("invalid note id for learning: {}", note_id)));
    }
    Ok(format!("{}.json", trimmed))
}

fn generate_pref_id() -> String {
    let mut rng = rand::thread_rng();
    let suffix: String = (0..8)
        .map(|_| {
            let idx = rng.gen_range(0..ID_ALPHABET.len());
            ID_ALPHABET[idx] as char
        })
        .collect();
    format!("pref-{}", suffix)
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// 留存某篇笔记最近一次由 AI 模板生成的文档初稿快照（写入后自动裁剪目录最多保留 200 份）
pub fn save_draft_snapshot(vault_root: &Path, snapshot: &DraftSnapshot) -> Result<()> {
    let dir = drafts_dir(vault_root);
    fs::create_dir_all(&dir)?;
    let filename = safe_note_filename(&snapshot.note_id)?;
    let path = dir.join(filename);
    let json = serde_json::to_string_pretty(snapshot)
        .map_err(|e| MoteError::Config(format!("serialize draft snapshot failed: {}", e)))?;
    write_atomic(&path, json.as_bytes())?;
    prune_old_draft_snapshots(&dir);
    Ok(())
}

/// 删除指定笔记关联的 AI 初稿快照（供彻底删除笔记时联动清理孤儿文件）
pub fn purge_draft_snapshot(vault_root: &Path, note_id: &str) {
    let Ok(filename) = safe_note_filename(note_id) else {
        return;
    };
    let path = drafts_dir(vault_root).join(filename);
    let _ = fs::remove_file(path);
}

fn prune_old_draft_snapshots(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, std::time::SystemTime)> = rd
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .map(|p| {
            let mtime = fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (p, mtime)
        })
        .collect();

    if files.len() <= MAX_DRAFT_SNAPSHOTS {
        return;
    }
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (old_path, _) in files.into_iter().skip(MAX_DRAFT_SNAPSHOTS) {
        let _ = fs::remove_file(old_path);
    }
}

static PREFERENCE_STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn preference_store_lock() -> &'static Mutex<()> {
    PREFERENCE_STORE_LOCK.get_or_init(|| Mutex::new(()))
}

fn backup_corrupt_json(path: &Path, err: &serde_json::Error) {
    let ts = Local::now().format("%Y%m%d%H%M%S%3f");
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("preferences");
    let backup_path = path.with_file_name(format!("{}.corrupt.{}.json", stem, ts));
    match fs::rename(path, &backup_path).or_else(|_| fs::copy(path, &backup_path).map(|_| ())) {
        Ok(()) => {
            eprintln!(
                "[mote-core] WARN: 解析 {} 失败 ({})，已备份损坏原文件至 {} 并回退默认配置",
                path.display(),
                err,
                backup_path.display()
            );
        }
        Err(backup_err) => {
            eprintln!(
                "[mote-core] WARN: 解析 {} 失败 ({})，备份损坏文件至 {} 失败 ({})，回退默认配置",
                path.display(),
                err,
                backup_path.display(),
                backup_err
            );
        }
    }
}

/// 读取某篇笔记最近一次的 AI 文档初稿快照
pub fn load_draft_snapshot(vault_root: &Path, note_id: &str) -> Result<Option<DraftSnapshot>> {
    let filename = safe_note_filename(note_id)?;
    let path = drafts_dir(vault_root).join(filename);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)?;
    match serde_json::from_str::<DraftSnapshot>(&raw) {
        Ok(snap) => Ok(Some(snap)),
        Err(err) => {
            backup_corrupt_json(&path, &err);
            Ok(None)
        }
    }
}

/// 读取全部已学习/观察中的偏好条目（已生效优先，按命中次数和更新时间倒序）
pub fn list_learned_preferences(vault_root: &Path) -> Result<Vec<LearnedPreference>> {
    let _guard = preference_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let store = load_preference_store(vault_root)?;
    let mut items = store.items;
    sort_preferences(&mut items);
    Ok(items)
}

fn load_preference_store(vault_root: &Path) -> Result<PreferenceStore> {
    let path = preferences_file(vault_root);
    if !path.exists() {
        return Ok(PreferenceStore::default());
    }
    let raw = fs::read_to_string(&path)?;
    match serde_json::from_str::<PreferenceStore>(&raw) {
        Ok(store) => Ok(store),
        Err(err) => {
            backup_corrupt_json(&path, &err);
            Ok(PreferenceStore::default())
        }
    }
}

fn save_preference_store(vault_root: &Path, store: &PreferenceStore) -> Result<()> {
    let dir = learning_dir(vault_root);
    fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(store)
        .map_err(|e| MoteError::Config(format!("serialize preferences failed: {}", e)))?;
    write_atomic(&preferences_file(vault_root), json.as_bytes())?;
    Ok(())
}

fn sort_preferences(items: &mut [LearnedPreference]) {
    items.sort_by(|a, b| {
        let status_rank = |s: PreferenceStatus| match s {
            PreferenceStatus::Active => 0u8,
            PreferenceStatus::Candidate => 1u8,
        };
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then_with(|| b.hits.cmp(&a.hits))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn enforce_capacity_limits(store: &mut PreferenceStore) {
    let mut active: Vec<LearnedPreference> = store
        .items
        .iter()
        .filter(|i| i.status == PreferenceStatus::Active)
        .cloned()
        .collect();
    let mut candidates: Vec<LearnedPreference> = store
        .items
        .iter()
        .filter(|i| i.status == PreferenceStatus::Candidate)
        .cloned()
        .collect();

    sort_preferences(&mut active);
    sort_preferences(&mut candidates);

    active.truncate(MAX_ACTIVE_PREFERENCES);
    candidates.truncate(MAX_CANDIDATE_PREFERENCES);

    active.extend(candidates);
    store.items = active;
}

/// 手动将某条观察中的偏好立即启用为正式生效；
/// 若为未同步热词表的术语纠偏条目，返回需要同步到 ASR 热词表的正确术语。
pub fn confirm_learned_preference(
    vault_root: &Path,
    id: &str,
) -> Result<(Vec<LearnedPreference>, Option<String>)> {
    let _guard = preference_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut store = load_preference_store(vault_root)?;
    let now = Local::now().to_rfc3339();
    let mut hotword_to_sync: Option<String> = None;

    let item = store
        .items
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or_else(|| MoteError::Config(format!("未找到写作习惯条目: {}", id)))?;

    item.status = PreferenceStatus::Active;
    item.hits = item.hits.max(AUTO_PROMOTE_MIN_HITS);
    item.updated_at = now;

    if item.category == PreferenceCategory::Terminology && !item.synced_to_hotwords {
        if let Some(term) = item
            .correct_term
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            hotword_to_sync = Some(term.to_string());
            item.synced_to_hotwords = true;
        }
    }

    enforce_capacity_limits(&mut store);
    save_preference_store(vault_root, &store)?;
    let mut items = store.items;
    sort_preferences(&mut items);
    Ok((items, hotword_to_sync))
}

/// 删除指定偏好条目
pub fn delete_learned_preference(vault_root: &Path, id: &str) -> Result<Vec<LearnedPreference>> {
    let _guard = preference_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut store = load_preference_store(vault_root)?;
    let before = store.items.len();
    store.items.retain(|p| p.id != id);
    if store.items.len() != before {
        save_preference_store(vault_root, &store)?;
    }
    let mut items = store.items;
    sort_preferences(&mut items);
    Ok(items)
}

/// 清空全部已学习与观察中的写作习惯
pub fn clear_learned_preferences(vault_root: &Path) -> Result<()> {
    let _guard = preference_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let store = PreferenceStore::default();
    save_preference_store(vault_root, &store)
}

/// 为指定模板生成可注入 System Prompt 的「已生效写作习惯与术语纠偏对照」文本；
/// 若当前没有任何适用的生效习惯则返回 `None`。
pub fn build_learned_preferences_prompt(vault_root: &Path, template_id: &str) -> Option<String> {
    let _guard = preference_store_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let store = load_preference_store(vault_root).ok()?;
    let active: Vec<&LearnedPreference> = store
        .items
        .iter()
        .filter(|p| {
            p.status == PreferenceStatus::Active
                && (p.scope == "global" || p.scope == template_id)
        })
        .collect();

    if active.is_empty() {
        return None;
    }

    let mut style_and_struct = Vec::new();
    let mut terms = Vec::new();

    for pref in active {
        match pref.category {
            PreferenceCategory::Structure | PreferenceCategory::Tone => {
                if !pref.rule.trim().is_empty() {
                    style_and_struct.push(format!("- {}", pref.rule.trim()));
                }
            }
            PreferenceCategory::Terminology => {
                match (
                    pref.wrong_term.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    pref.correct_term.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                ) {
                    (Some(w), Some(c)) => terms.push(format!("- 「{}」→「{}」", w, c)),
                    (None, Some(c)) => terms.push(format!("- 专有名词标准写法：「{}」", c)),
                    _ if !pref.rule.trim().is_empty() => {
                        terms.push(format!("- {}", pref.rule.trim()))
                    }
                    _ => {}
                }
            }
        }
    }

    if style_and_struct.is_empty() && terms.is_empty() {
        return None;
    }

    let mut sections = Vec::new();
    if !style_and_struct.is_empty() {
        sections.push(format!(
            "【用户已确认的文档写作习惯（请直接遵循）】\n{}",
            style_and_struct.join("\n")
        ));
    }
    if !terms.is_empty() {
        sections.push(format!(
            "【专有名词标准写法与纠偏对照（如出现请统一修正）】\n{}",
            terms.join("\n")
        ));
    }

    Some(sections.join("\n\n"))
}

/// 提取终稿中属于 AI 生成区块的内容（若存在 `mote:summary` 标记，则只取该区块，
/// 避免将笔记下方用户原本的手写草稿误当成“改稿差异”；若标记已被移除则取全文）。
pub fn extract_comparable_document(markdown: &str) -> String {
    let normalized = markdown.replace("\r\n", "\n");
    if let Some(start_idx) = normalized.find(SUMMARY_START_MARKER) {
        let after_start = &normalized[start_idx + SUMMARY_START_MARKER.len()..];
        if let Some(end_idx) = after_start.find(SUMMARY_END_MARKER) {
            return after_start[..end_idx].trim().to_string();
        }
    }
    normalized
        .replace(SUMMARY_START_MARKER, "")
        .replace(SUMMARY_END_MARKER, "")
        .trim()
        .to_string()
}

/// 判断终稿相较初稿是否存在有意义的实质改动（忽略纯空白差异）
pub fn has_meaningful_edit(draft: &str, final_doc: &str) -> bool {
    let norm = |s: &str| -> String {
        s.chars().filter(|c| !c.is_whitespace()).collect()
    };
    let a = norm(draft);
    let b = norm(final_doc);
    if a == b || b.is_empty() {
        return false;
    }
    let len_diff = a.chars().count().abs_diff(b.chars().count());
    if len_diff >= MIN_MEANINGFUL_DIFF_CHARS {
        return true;
    }
    // 长度接近时，统计公共前后缀外的改动字符量（覆盖如术语替换、标题改写等）
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let prefix = a_chars
        .iter()
        .zip(b_chars.iter())
        .take_while(|(x, y)| x == y)
        .count();
    let a_rem = a_chars.len().saturating_sub(prefix);
    let b_rem = b_chars.len().saturating_sub(prefix);
    let suffix = a_chars[prefix..]
        .iter()
        .rev()
        .zip(b_chars[prefix..].iter().rev())
        .take(a_rem.min(b_rem))
        .take_while(|(x, y)| x == y)
        .count();
    let changed = a_rem.max(b_rem).saturating_sub(suffix);
    changed >= 2
}

/// 在用户导出 Word 文档后，异步比对「AI 初稿快照」与「导出终稿」，提炼并累计写作偏好（策略 B）
pub fn learn_from_exported_document(
    vault_root: &Path,
    client: &LlmClient,
    note_id: &str,
    exported_markdown: &str,
) -> Result<LearningOutcome> {
    let Some(mut snapshot) = load_draft_snapshot(vault_root, note_id)? else {
        return Ok(LearningOutcome::default());
    };

    let final_doc = extract_comparable_document(exported_markdown);
    if !has_meaningful_edit(&snapshot.draft_markdown, &final_doc) {
        return Ok(LearningOutcome::default());
    }

    let final_hash = sha256_hex(&final_doc);
    if snapshot.last_learned_hash.as_deref() == Some(final_hash.as_str()) {
        // 同一份定稿重复导出，幂等跳过，绝不刷高 hits
        return Ok(LearningOutcome::default());
    }

    // 调 LLM 前仅持锁读取快照以构造 Prompt，避免网络 I/O 期间持锁阻塞或覆写并发变更
    let existing_snapshot = {
        let _guard = preference_store_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        load_preference_store(vault_root)?.items
    };
    let messages = build_diff_learning_messages(&snapshot, &final_doc, &existing_snapshot);
    let raw_resp = client.chat_messages(&messages, 0.1, 60)?;

    let findings = parse_diff_findings(&raw_resp);
    // LLM 返回后再加锁重读磁盘最新 PreferenceStore 合并落盘，防止丢弃并发修改
    let outcome = {
        let _guard = preference_store_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut latest_store = load_preference_store(vault_root)?;
        let outcome = apply_findings_to_store(&mut latest_store, &snapshot.template_id, findings);
        enforce_capacity_limits(&mut latest_store);
        save_preference_store(vault_root, &latest_store)?;
        outcome
    };

    snapshot.last_learned_hash = Some(final_hash);
    let _ = save_draft_snapshot(vault_root, &snapshot);

    Ok(outcome)
}

fn build_diff_learning_messages(
    snapshot: &DraftSnapshot,
    final_doc: &str,
    existing_items: &[LearnedPreference],
) -> Vec<ChatMessage> {
    let existing_desc = if existing_items.is_empty() {
        "（当前尚无已记录的习惯条目）".to_string()
    } else {
        existing_items
            .iter()
            .map(|p| {
                let cat = match p.category {
                    PreferenceCategory::Structure => "structure",
                    PreferenceCategory::Tone => "tone",
                    PreferenceCategory::Terminology => "terminology",
                };
                match (&p.wrong_term, &p.correct_term) {
                    (Some(w), Some(c)) => format!(
                        "- id={} | category={} | scope={} | {} -> {} | rule={}",
                        p.id, cat, p.scope, w, c, p.rule
                    ),
                    _ => format!(
                        "- id={} | category={} | scope={} | rule={}",
                        p.id, cat, p.scope, p.rule
                    ),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    // 截断超长文档，控制在合理 Token 预算内
    let truncate_chars = |s: &str, max_chars: usize| -> String {
        if s.chars().count() <= max_chars {
            s.to_string()
        } else {
            let head: String = s.chars().take(max_chars).collect();
            format!("{}\n…（后略）", head)
        }
    };

    let system = concat!(
        "你是一位极其克制、严谨的文档写作习惯分析专家。你的任务是对比同一份文档的「AI 初稿」与「用户定稿（导出为 Word 发给客户前的最终版本）」，只提炼**跨文档可复用**的个人偏好规律。\n\n",
        "【严格禁止学习的内容（必须全部忽略）】\n",
        "1. 严禁提取任何具体会议/文档的新增业务事实、观点补充、报价数字、排期日期或录音里原本没有的内容；\n",
        "2. 严禁提取具体参会人名单（例如把「待补充」改成「王总、李经理」属于单次填表，绝不是写作习惯）；\n",
        "3. 严禁提取偶发删改某条具体结论或个别错别字；\n",
        "4. 如果用户只是在改具体业务内容、补充细节而没有体现出清晰的格式/文风/固定专有名词纠偏习惯，请果断返回空数组 `{\"findings\": []}`，宁缺毋滥！\n\n",
        "【仅允许提取的 3 类可复用偏好（每次最多 3 条）】\n",
        "- `structure`（结构/版式习惯）：如「行动项改用 Markdown 表格（事项/负责人/截止时间）」、「删除待决风险章节」、「在会议概览增加固定字段（如会议地点）」；\n",
        "- `tone`（措辞/称呼习惯）：如「将 [我]/[对方] 改写为『我方/客户方』」、「整体措辞更精简克制，每条要点控制在 1~2 句」；\n",
        "- `terminology`（固定专有名词/术语纠偏）：用户把明显的语音识别错词或非标准写法改成了固定的产品名、公司名、技术术语或行业专词（必须同时给出 `wrong_term` 与 `correct_term`，且 `correct_term` 长度 2~24 字符）。\n\n",
        "【复用已有条目规则】\n",
        "如果本次观察到的习惯与下方「已有条目列表」中的某条语义等价，必须在 `matched_id` 填入该条目的 `id`（不要造重复近义条目）。\n\n",
        "请严格只输出一个 JSON 对象，不要输出任何额外说明或代码块标记：\n",
        "{\"findings\": [{\"matched_id\": null, \"category\": \"structure|tone|terminology\", \"scope\": \"global|<template_id>\", \"rule\": \"一句话清晰规则\", \"wrong_term\": null, \"correct_term\": null}]}"
    );

    let user = format!(
        concat!(
            "当前模板：{tpl_name} (template_id={tpl_id})\n",
            "本次文风：{style}\n\n",
            "=== 已有习惯与术语列表 ===\n",
            "{existing}\n\n",
            "=== AI 初稿 ===\n",
            "{draft}\n\n",
            "=== 用户导出终稿 ===\n",
            "{final_doc}\n\n",
            "请严格过滤具体业务事实，仅输出高置信度的跨文档复用偏好 JSON："
        ),
        tpl_name = snapshot.template_name,
        tpl_id = snapshot.template_id,
        style = snapshot.style_name,
        existing = existing_desc,
        draft = truncate_chars(&snapshot.draft_markdown, 6000),
        final_doc = truncate_chars(final_doc, 6000),
    );

    vec![ChatMessage::system(system), ChatMessage::user(user)]
}

fn parse_diff_findings(raw: &str) -> Vec<DiffFinding> {
    let trimmed = raw.trim();
    // 兼容模型偶发输出 ```json ... ``` 或前导思考文本，提取首个最外层 JSON 对象
    let json_slice = extract_json_slice(trimmed).unwrap_or(trimmed);
    let parsed: DiffExtractionPayload = match serde_json::from_str(json_slice) {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    parsed.findings.into_iter().take(3).collect()
}

fn extract_json_slice(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end >= start {
        Some(&raw[start..=end])
    } else {
        None
    }
}

fn normalize_rule_key(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '。' | '.' | '，' | ',' | '；' | ';' | '：' | ':'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn parse_category(raw: &str) -> Option<PreferenceCategory> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "structure" => Some(PreferenceCategory::Structure),
        "tone" => Some(PreferenceCategory::Tone),
        "terminology" => Some(PreferenceCategory::Terminology),
        _ => None,
    }
}

fn apply_findings_to_store(
    store: &mut PreferenceStore,
    template_id: &str,
    findings: Vec<DiffFinding>,
) -> LearningOutcome {
    let now = Local::now().to_rfc3339();
    let mut outcome = LearningOutcome {
        analyzed: true,
        ..Default::default()
    };

    for f in findings {
        let Some(category) = parse_category(&f.category) else {
            continue;
        };
        let rule_clean = f.rule.trim().to_string();
        let wrong_clean = f
            .wrong_term
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 32)
            .map(ToOwned::to_owned);
        let correct_clean = f
            .correct_term
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() >= 2 && s.chars().count() <= 32)
            .map(ToOwned::to_owned);

        if category == PreferenceCategory::Terminology {
            let Some(ref correct) = correct_clean else {
                continue;
            };
            if wrong_clean
                .as_deref()
                .map(|w| w.eq_ignore_ascii_case(correct))
                .unwrap_or(false)
            {
                continue;
            }
        } else if rule_clean.chars().count() < 4 || rule_clean.chars().count() > 140 {
            continue;
        }

        let scope = {
            let s = f.scope.trim();
            if category == PreferenceCategory::Terminology || s.is_empty() || s.eq_ignore_ascii_case("global") {
                "global".to_string()
            } else if s == template_id {
                template_id.to_string()
            } else {
                "global".to_string()
            }
        };

        let effective_rule = if !rule_clean.is_empty() {
            rule_clean
        } else if let (Some(w), Some(c)) = (&wrong_clean, &correct_clean) {
            format!("将「{}」统一写作「{}」", w, c)
        } else if let Some(c) = &correct_clean {
            format!("专有名词统一写作「{}」", c)
        } else {
            continue;
        };

        let matched_id_clean = f
            .matched_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let rule_key = normalize_rule_key(&effective_rule);

        // 1. 查找已有条目（优先 matched_id 且同类别校验，其次术语 exact match，其次归一化规则文本一致）
        let existing_idx = store.items.iter().position(|item| {
            if let Some(mid) = matched_id_clean {
                if item.id == mid && item.category == category {
                    return true;
                }
            }
            if item.category == PreferenceCategory::Terminology
                && category == PreferenceCategory::Terminology
            {
                let same_correct = item
                    .correct_term
                    .as_deref()
                    .zip(correct_clean.as_deref())
                    .map(|(a, b)| a.eq_ignore_ascii_case(b))
                    .unwrap_or(false);
                let same_wrong = match (&item.wrong_term, &wrong_clean) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    (None, None) => true,
                    _ => false,
                };
                if same_correct && same_wrong {
                    return true;
                }
            }
            item.category == category
                && item.scope == scope
                && normalize_rule_key(&item.rule) == rule_key
        });

        if let Some(idx) = existing_idx {
            let item = &mut store.items[idx];
            let was_active = item.status == PreferenceStatus::Active;
            item.hits = item.hits.saturating_add(1);
            item.updated_at = now.clone();
            outcome.updated_hits += 1;

            if !was_active && item.hits >= AUTO_PROMOTE_MIN_HITS {
                item.status = PreferenceStatus::Active;
                outcome.promoted_to_active += 1;
            }
            if item.status == PreferenceStatus::Active
                && item.category == PreferenceCategory::Terminology
                && !item.synced_to_hotwords
            {
                if let Some(term) = item.correct_term.clone() {
                    item.synced_to_hotwords = true;
                    outcome.newly_synced_hotwords.push(term);
                }
            }
        } else {
            // 首次观察 → 策略 B：先进入观察中 Candidate，不立即影响下次生成
            store.items.push(LearnedPreference {
                id: generate_pref_id(),
                category,
                scope,
                rule: effective_rule,
                wrong_term: wrong_clean,
                correct_term: correct_clean,
                hits: 1,
                status: PreferenceStatus::Candidate,
                synced_to_hotwords: false,
                created_at: now.clone(),
                updated_at: now.clone(),
            });
            outcome.added_candidates += 1;
        }
    }

    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn strategy_b_promotes_on_second_hit_and_syncs_terminology_hotword() {
        let dir = tempdir().unwrap();
        let mut store = PreferenceStore::default();

        // 第 1 次观察：进入 Candidate，不生效，不写入 Prompt，不同步热词
        let out1 = apply_findings_to_store(
            &mut store,
            "meeting-standard",
            vec![
                DiffFinding {
                    matched_id: None,
                    category: "tone".into(),
                    scope: "global".into(),
                    rule: "将 [我]/[对方] 改写为「我方/客户方」".into(),
                    wrong_term: None,
                    correct_term: None,
                },
                DiffFinding {
                    matched_id: None,
                    category: "terminology".into(),
                    scope: "global".into(),
                    rule: "将「莫特」统一写作「Mote」".into(),
                    wrong_term: Some("莫特".into()),
                    correct_term: Some("Mote".into()),
                },
            ],
        );
        assert_eq!(out1.added_candidates, 2);
        assert_eq!(out1.promoted_to_active, 0);
        assert!(out1.newly_synced_hotwords.is_empty());

        save_preference_store(dir.path(), &store).unwrap();
        assert!(build_learned_preferences_prompt(dir.path(), "meeting-standard").is_none());

        // 第 2 次观察（通过 matched_id 与术语匹配）：hits=2 自动晋升 Active 并返回热词
        let tone_id = store.items[0].id.clone();
        let out2 = apply_findings_to_store(
            &mut store,
            "meeting-standard",
            vec![
                DiffFinding {
                    matched_id: Some(tone_id),
                    category: "tone".into(),
                    scope: "global".into(),
                    rule: "将 [我]/[对方] 改写为「我方/客户方」".into(),
                    wrong_term: None,
                    correct_term: None,
                },
                DiffFinding {
                    matched_id: None,
                    category: "terminology".into(),
                    scope: "global".into(),
                    rule: "专有名词写作 Mote".into(),
                    wrong_term: Some("莫特".into()),
                    correct_term: Some("Mote".into()),
                },
            ],
        );
        assert_eq!(out2.updated_hits, 2);
        assert_eq!(out2.promoted_to_active, 2);
        assert_eq!(out2.newly_synced_hotwords, vec!["Mote".to_string()]);

        save_preference_store(dir.path(), &store).unwrap();
        let prompt = build_learned_preferences_prompt(dir.path(), "meeting-standard").unwrap();
        assert!(prompt.contains("我方/客户方"));
        assert!(prompt.contains("「莫特」→「Mote」"));

        // 第 3 次命中已同步的热词：不再重复触发热词同步
        let out3 = apply_findings_to_store(
            &mut store,
            "meeting-standard",
            vec![DiffFinding {
                matched_id: None,
                category: "terminology".into(),
                scope: "global".into(),
                rule: "Mote".into(),
                wrong_term: Some("莫特".into()),
                correct_term: Some("Mote".into()),
            }],
        );
        assert_eq!(out3.promoted_to_active, 0);
        assert!(out3.newly_synced_hotwords.is_empty());
    }

    #[test]
    fn manual_confirm_activates_candidate_and_returns_hotword() {
        let dir = tempdir().unwrap();
        let mut store = PreferenceStore::default();
        apply_findings_to_store(
            &mut store,
            "tech-review",
            vec![DiffFinding {
                matched_id: None,
                category: "terminology".into(),
                scope: "global".into(),
                rule: "将「星火网关」统一写作「StarGate」".into(),
                wrong_term: Some("星火网关".into()),
                correct_term: Some("StarGate".into()),
            }],
        );
        save_preference_store(dir.path(), &store).unwrap();
        let id = store.items[0].id.clone();

        let (items, hotword) = confirm_learned_preference(dir.path(), &id).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].status, PreferenceStatus::Active);
        assert_eq!(hotword.as_deref(), Some("StarGate"));

        let after_del = delete_learned_preference(dir.path(), &id).unwrap();
        assert!(after_del.is_empty());
    }

    #[test]
    fn extract_comparable_document_isolates_summary_block_and_detects_edits() {
        let draft = "## 会议概览\n- **参与人**：待补充\n## 行动项\n- [ ] [我] 提交方案";
        let full_note = format!(
            "{}\n## 会议概览\n- **参与人**：待补充\n## 行动项\n- [ ] 我方提交方案\n{}\n\n用户原来的手写草稿，不应该被当成差异",
            SUMMARY_START_MARKER, SUMMARY_END_MARKER
        );
        let comparable = extract_comparable_document(&full_note);
        assert!(!comparable.contains("用户原来的手写草稿"));
        assert!(has_meaningful_edit(draft, &comparable));
        assert!(!has_meaningful_edit(draft, draft));
        assert!(!has_meaningful_edit("abc", "abc   \n"));
    }

    #[test]
    fn corrupt_preferences_file_is_backed_up_before_falling_back() {
        let dir = tempdir().unwrap();
        let pref_path = preferences_file(dir.path());
        fs::create_dir_all(pref_path.parent().unwrap()).unwrap();
        fs::write(&pref_path, "{broken json!!!").unwrap();

        let items = list_learned_preferences(dir.path()).unwrap();
        assert!(items.is_empty());

        let backups: Vec<_> = fs::read_dir(pref_path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("preferences.corrupt.") && name.ends_with(".json"))
            .collect();
        assert_eq!(backups.len(), 1, "expected corrupt backup file, found {:?}", backups);
    }

    #[test]
    fn concurrent_learn_reloads_latest_store_without_losing_user_changes() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::thread;

        let dir = tempdir().unwrap();
        let note_id = "note-concurrent";
        save_draft_snapshot(
            dir.path(),
            &DraftSnapshot {
                note_id: note_id.into(),
                template_id: "meeting-standard".into(),
                template_name: "标准会议纪要".into(),
                style_id: "balanced".into(),
                style_name: "平衡清晰".into(),
                draft_markdown: "## 纪要\n- [我] 讨论莫特架构".into(),
                generated_at: Local::now().to_rfc3339(),
                last_learned_hash: None,
            },
        )
        .unwrap();

        // 启动一个本地 mock LLM 服务，在返回响应前等待主线程模拟用户在磁盘并发写入新偏好
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_seen_tx, req_seen_rx) = mpsc::channel::<()>();
        let (allow_reply_tx, allow_reply_rx) = mpsc::channel::<()>();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut req = Vec::with_capacity(4096);
            let mut buf = [0u8; 4096];
            let mut expected_total: Option<usize> = None;
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        req.extend_from_slice(&buf[..n]);
                        if expected_total.is_none() {
                            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                let header_end = pos + 4;
                                let header_str = String::from_utf8_lossy(&req[..header_end]);
                                let content_len = header_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        if k.eq_ignore_ascii_case("content-length") {
                                            v.trim().parse::<usize>().ok()
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(header_end + content_len);
                            }
                        }
                        if let Some(total) = expected_total {
                            if req.len() >= total {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            req_seen_tx.send(()).unwrap();
            allow_reply_rx.recv().unwrap();

            let body = r#"{"choices":[{"message":{"content":"{\"findings\":[{\"matched_id\":null,\"category\":\"tone\",\"scope\":\"global\",\"rule\":\"使用精简要点\",\"wrong_term\":null,\"correct_term\":null}]}"}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            let _ = stream.flush();
        });

        let vault_path = dir.path().to_path_buf();
        let learner = thread::spawn(move || {
            let client = LlmClient::new(
                format!("http://{}", addr),
                Some("test-key".into()),
                "mock-model",
            );
            learn_from_exported_document(
                &vault_path,
                &client,
                note_id,
                "## 纪要\n- 我方深入讨论了 Mote 架构细节与落地节奏",
            )
        });

        // 等待学习线程已经发出 LLM 请求（此时应当不持有锁）
        req_seen_rx.recv().unwrap();

        // 在 LLM 进行期间，并发写入一条用户新偏好并手动确认
        {
            let _guard = preference_store_lock().lock().unwrap();
            let mut store = load_preference_store(dir.path()).unwrap();
            apply_findings_to_store(
                &mut store,
                "meeting-standard",
                vec![DiffFinding {
                    matched_id: None,
                    category: "terminology".into(),
                    scope: "global".into(),
                    rule: "统一写法 StarGate".into(),
                    wrong_term: Some("星火网关".into()),
                    correct_term: Some("StarGate".into()),
                }],
            );
            save_preference_store(dir.path(), &store).unwrap();
        }
        let mid_items = list_learned_preferences(dir.path()).unwrap();
        assert_eq!(mid_items.len(), 1);
        let concurrent_id = mid_items[0].id.clone();
        confirm_learned_preference(dir.path(), &concurrent_id).unwrap();

        // 放行 mock LLM 响应
        allow_reply_tx.send(()).unwrap();
        let outcome = learner.join().unwrap().unwrap();
        server.join().unwrap();

        assert_eq!(outcome.added_candidates, 1);
        let final_items = list_learned_preferences(dir.path()).unwrap();
        assert_eq!(final_items.len(), 2, "concurrently confirmed item must not be overwritten");
        assert!(final_items
            .iter()
            .any(|p| p.id == concurrent_id && p.status == PreferenceStatus::Active));
        assert!(final_items.iter().any(|p| p.rule == "使用精简要点"));
    }

    #[test]
    fn purge_draft_snapshot_prunes_and_matched_id_checks_category() {
        let dir = tempdir().unwrap();

        // 1. 保存并清理指定草稿快照
        save_draft_snapshot(
            dir.path(),
            &DraftSnapshot {
                note_id: "note-purge-me".into(),
                template_id: "meeting-standard".into(),
                template_name: "标准会议纪要".into(),
                style_id: "balanced".into(),
                style_name: "平衡清晰".into(),
                draft_markdown: "初稿".into(),
                generated_at: Local::now().to_rfc3339(),
                last_learned_hash: None,
            },
        )
        .unwrap();
        assert!(load_draft_snapshot(dir.path(), "note-purge-me").unwrap().is_some());
        purge_draft_snapshot(dir.path(), "note-purge-me");
        assert!(load_draft_snapshot(dir.path(), "note-purge-me").unwrap().is_none());

        // 2. 超过 200 份草稿自动裁剪至 <= 200 份
        let drafts = drafts_dir(dir.path());
        fs::create_dir_all(&drafts).unwrap();
        for i in 0..205 {
            fs::write(drafts.join(format!("old-{:03}.json", i)), "{}").unwrap();
        }
        save_draft_snapshot(
            dir.path(),
            &DraftSnapshot {
                note_id: "newest-draft".into(),
                template_id: "meeting-standard".into(),
                template_name: "标准会议纪要".into(),
                style_id: "balanced".into(),
                style_name: "平衡清晰".into(),
                draft_markdown: "最新".into(),
                generated_at: Local::now().to_rfc3339(),
                last_learned_hash: None,
            },
        )
        .unwrap();
        let remaining = fs::read_dir(&drafts)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
            .count();
        assert_eq!(remaining, MAX_DRAFT_SNAPSHOTS);

        // 3. matched_id 跨 category 绝不误匹配
        let mut store = PreferenceStore::default();
        apply_findings_to_store(
            &mut store,
            "meeting-standard",
            vec![DiffFinding {
                matched_id: None,
                category: "tone".into(),
                scope: "global".into(),
                rule: "措辞更简洁克制".into(),
                wrong_term: None,
                correct_term: None,
            }],
        );
        let tone_id = store.items[0].id.clone();
        let out = apply_findings_to_store(
            &mut store,
            "meeting-standard",
            vec![DiffFinding {
                matched_id: Some(tone_id.clone()),
                category: "structure".into(),
                scope: "global".into(),
                rule: "行动项改用三列表格".into(),
                wrong_term: None,
                correct_term: None,
            }],
        );
        assert_eq!(out.updated_hits, 0);
        assert_eq!(out.added_candidates, 1);
        assert_eq!(store.items.len(), 2);
        assert_eq!(store.items.iter().find(|p| p.id == tone_id).unwrap().hits, 1);
    }
}
