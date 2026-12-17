use std::path::PathBuf;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleSource {
    User,
    Auto,
}

impl Default for TitleSource {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingMeta {
    /// 录音唯一标识：rec-YYYYMMDD-HHMMSS-xxxx
    pub id: String,
    pub created_at: DateTime<Local>,
    pub duration_secs: u64,
    /// 相对于 Vault 根目录的音频文件路径，如 `.mote/recordings/<note_id>/<rec_id>.m4a`
    pub audio_rel_path: String,
    /// 相对于 Vault 根目录的逐字稿文件路径，如 `.mote/recordings/<note_id>/<rec_id>.transcript.md`
    pub transcript_rel_path: String,
    /// true 表示麦克风 + 系统音频双轨分离录制
    pub dual_track: bool,
    /// 最近一次整理会议纪要时使用的模板 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioTrack {
    /// 麦克风轨（本人发言）
    Me,
    /// 系统音频轨（对方/会议发言）
    Other,
    /// 单轨混合兜底
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub track: AudioTrack,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteMeta {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub title_source: TitleSource,
    pub created_at: DateTime<Local>,
    pub updated_at: DateTime<Local>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<DateTime<Local>>,
    #[serde(default = "default_version")]
    pub version: u64,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub topics_locked: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub has_image: bool,
    #[serde(default)]
    pub has_code: bool,
    #[serde(default)]
    pub has_todo: bool,
    #[serde(default)]
    pub has_link: bool,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recordings: Vec<RecordingMeta>,
}

fn default_version() -> u64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub meta: NoteMeta,
    pub body: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteSummary {
    pub id: String,
    pub title: String,
    pub title_source: TitleSource,
    pub summary: String,
    pub created_at: DateTime<Local>,
    pub updated_at: DateTime<Local>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<DateTime<Local>>,
    pub version: u64,
    pub topics: Vec<String>,
    pub topics_locked: bool,
    pub tags: Vec<String>,
    pub has_image: bool,
    pub has_code: bool,
    pub has_todo: bool,
    pub has_link: bool,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default)]
    pub recording_count: usize,
}

impl From<&NoteMeta> for NoteSummary {
    fn from(m: &NoteMeta) -> Self {
        Self {
            id: m.id.clone(),
            title: m.title.clone(),
            title_source: m.title_source,
            summary: m.summary.clone(),
            created_at: m.created_at,
            updated_at: m.updated_at,
            deleted_at: m.deleted_at,
            version: m.version,
            topics: m.topics.clone(),
            topics_locked: m.topics_locked,
            tags: m.tags.clone(),
            has_image: m.has_image,
            has_code: m.has_code,
            has_todo: m.has_todo,
            has_link: m.has_link,
            has_audio: m.has_audio,
            recording_count: m.recordings.len(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateNoteInput {
    pub body: String,
    pub title: Option<String>,
    pub topics: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub summary: Option<String>,
    /// 在指定命名无限流中新建时可一步锁定归属主题，避免二次写入
    #[serde(default)]
    pub lock_topics: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OrganizeNoteInput {
    pub title: Option<String>,
    pub topics: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub summary: Option<String>,
    /// 当用户手动改主题时传 Some(true)，系统会自动记录纠偏样本
    pub lock_topics: Option<bool>,
    /// 仅人类显式操作可强制覆写已锁定的 topics；AI/Agent 调用必须保持 false
    #[serde(default)]
    pub force_override_locked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamCard {
    pub note: NoteSummary,
    pub body: String,
    /// 最近活跃时间（仅存于 SQLite 索引层，绝不污染 Markdown 文件）
    pub last_touched_at: DateTime<Local>,
    pub touch_count: u64,
    /// 纸张氧化阶梯：0=鲜活(<3天), 1=微温(3~14天), 2=沉淀(14~60天), 3=氧化(>=60天)
    pub patina_level: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamQuery {
    pub topic: Option<String>,
    pub tag: Option<String>,
    pub query: Option<String>,
    pub has_image: Option<bool>,
    pub has_code: Option<bool>,
    pub has_todo: Option<bool>,
    pub has_link: Option<bool>,
    #[serde(default)]
    pub uncategorized_only: bool,
    #[serde(default)]
    pub in_trash: bool,
    /// 向下翻页游标：只返回 created_at 早于该游标的卡片（保证按创建时间锚定）
    pub before_created_at: Option<DateTime<Local>>,
    pub before_id: Option<String>,
    /// 向上翻页游标：返回 created_at 晚于该游标的紧邻卡片（仍按时间倒序返回）
    #[serde(default)]
    pub after_created_at: Option<DateTime<Local>>,
    #[serde(default)]
    pub after_id: Option<String>,
    /// 锚点月份跳转（YYYY-MM）：直接定位至该月月末并向下取 limit 条
    #[serde(default)]
    pub anchor_month: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamPage {
    pub items: Vec<StreamCard>,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor_created_at: Option<DateTime<Local>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor_id: Option<String>,
    #[serde(default)]
    pub has_newer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_cursor_created_at: Option<DateTime<Local>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_cursor_id: Option<String>,
    pub total_matched: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineMonth {
    /// YYYY-MM
    pub month: String,
    pub count: usize,
    pub latest_created_at: DateTime<Local>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Keyword,
    Semantic,
    Hybrid,
}

impl Default for SearchMode {
    fn default() -> Self {
        Self::Hybrid
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    pub topic: Option<String>,
    pub tag: Option<String>,
    #[serde(default)]
    pub uncategorized_only: bool,
    pub has_image: Option<bool>,
    pub has_code: Option<bool>,
    pub has_todo: Option<bool>,
    pub has_link: Option<bool>,
    pub since: Option<DateTime<Local>>,
    pub until: Option<DateTime<Local>>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    #[serde(default)]
    pub mode: SearchMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    Keyword,
    Semantic,
    Hybrid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub note: NoteSummary,
    pub snippet: String,
    pub match_line: Option<usize>,
    pub score: f64,
    pub match_kind: MatchKind,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListNotesFilter {
    pub topic: Option<String>,
    pub tag: Option<String>,
    pub uncategorized_only: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedNote {
    pub note: NoteSummary,
    pub similarity: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedNotesResult {
    pub items: Vec<RelatedNote>,
    pub total: usize,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicInfo {
    pub name: String,
    pub note_count: usize,
    pub last_updated: Option<DateTime<Local>>,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicCorrection {
    pub note_id: String,
    pub sample_text: String,
    pub topics: Vec<String>,
    pub recorded_at: DateTime<Local>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaxonomyStore {
    /// 主题的关键词规则映射：topic -> keywords
    #[serde(default)]
    pub topic_keywords: std::collections::BTreeMap<String, Vec<String>>,
    /// 用户人工纠偏样本（用于持续学习）
    #[serde(default)]
    pub corrections: Vec<TopicCorrection>,
    /// 近义主题合并规则：alias -> canonical_topic
    #[serde(default)]
    pub aliases: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaxonomyOverview {
    pub active_topics: Vec<TopicInfo>,
    pub archived_topics: Vec<TopicInfo>,
    pub top_tags: Vec<(String, usize)>,
    pub total_notes: usize,
    pub uncategorized_count: usize,
    pub correction_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReclusterMapping {
    pub from: Vec<String>,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReclusterReport {
    pub scanned_notes: usize,
    pub updated_notes: usize,
    pub skipped_locked_notes: usize,
    pub merged_aliases: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReclusterProgress {
    pub stage: String,
    pub scanned: usize,
    pub updated: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportReport {
    pub imported: usize,
    pub skipped: usize,
    pub created_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcReport {
    pub removed_files: Vec<PathBuf>,
    pub removed_dirs: Vec<PathBuf>,
    pub freed_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskCitation {
    pub index: usize,
    pub note_id: String,
    pub title: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskNotesResponse {
    pub answer: String,
    pub used_llm: bool,
    pub citations: Vec<AskCitation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedAttachment {
    pub relative_path: String,
    pub absolute_path: PathBuf,
}
