use std::collections::BTreeMap;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    #[default]
    Note,
    Meeting,
    Todo,
    Idea,
    Reference,
}

impl NoteKind {
    #[inline]
    pub fn is_default(&self) -> bool {
        *self == Self::Note
    }

    #[inline]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Meeting => "meeting",
            Self::Todo => "todo",
            Self::Idea => "idea",
            Self::Reference => "reference",
        }
    }

    #[inline]
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "meeting" => Self::Meeting,
            "todo" => Self::Todo,
            "idea" => Self::Idea,
            "reference" => Self::Reference,
            _ => Self::Note,
        }
    }
}

/// 单个瀑布流标签的来源优先级：Manual（用户手动） > Imported（导入目录） > Ai（AI 自动推断）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TopicSource {
    #[default]
    Ai,
    Imported,
    Manual,
}

impl TopicSource {
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Imported => "imported",
            Self::Ai => "ai",
        }
    }

    #[inline]
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "manual" | "user" => Self::Manual,
            "imported" | "import" => Self::Imported,
            _ => Self::Ai,
        }
    }
}

/// 推算某篇笔记上某个具体瀑布流标签的有效来源：
/// 优先查 `topic_sources` 明细；历史旧文件无明细时，已锁定笔记推断为 `Manual`，否则默认为 `Ai`。
pub fn effective_topic_source(
    topic: &str,
    topic_sources: &BTreeMap<String, TopicSource>,
    topics_locked: bool,
) -> TopicSource {
    if let Some(&src) = topic_sources.get(topic) {
        return src;
    }
    if topics_locked {
        TopicSource::Manual
    } else {
        TopicSource::Ai
    }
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
    /// 按单个瀑布流标签记录的来源（manual / imported / ai），写入 Frontmatter 保证重建索引不丢
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub topic_sources: BTreeMap<String, TopicSource>,
    #[serde(default, skip_serializing_if = "NoteKind::is_default")]
    pub note_kind: NoteKind,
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
    #[serde(default)]
    pub note_kind: NoteKind,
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
            note_kind: m.note_kind,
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
    /// 本次写入流归属的来源标记（None 默认按人类手动操作处理；MCP/外部 AI 整理应显式传 Some(TopicSource::Ai)）
    #[serde(default)]
    pub source: Option<TopicSource>,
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

/// 将单流兼容字段 `topic` 与多流数组 `topics` 合并去重为有序的 AND 交集过滤列表
pub fn collect_required_topics(topic: &Option<String>, topics: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(t) = topic {
        let clean = t.trim();
        if !clean.is_empty() && seen.insert(clean.to_string()) {
            out.push(clean.to_string());
        }
    }
    for t in topics {
        let clean = t.trim();
        if !clean.is_empty() && seen.insert(clean.to_string()) {
            out.push(clean.to_string());
        }
    }
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamQuery {
    pub topic: Option<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    pub tag: Option<String>,
    pub query: Option<String>,
    pub has_image: Option<bool>,
    pub has_code: Option<bool>,
    pub has_todo: Option<bool>,
    pub has_link: Option<bool>,
    #[serde(default)]
    pub note_kind: Option<NoteKind>,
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

impl StreamQuery {
    pub fn required_topics(&self) -> Vec<String> {
        collect_required_topics(&self.topic, &self.topics)
    }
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
    #[serde(default)]
    pub topics: Vec<String>,
    pub tag: Option<String>,
    #[serde(default)]
    pub uncategorized_only: bool,
    pub has_image: Option<bool>,
    pub has_code: Option<bool>,
    pub has_todo: Option<bool>,
    pub has_link: Option<bool>,
    #[serde(default)]
    pub note_kind: Option<NoteKind>,
    pub since: Option<DateTime<Local>>,
    pub until: Option<DateTime<Local>>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    #[serde(default)]
    pub mode: SearchMode,
    /// 为 true 时，指定 `topic`/`topics` 作为相关性线索而非硬门槛：
    /// 先返回精确命中目标流的强线索结果（`soft_matched = false`），再补充未打满目标流的高相关笔记（`soft_matched = true`）
    #[serde(default)]
    pub soft_topics: bool,
}

impl SearchQuery {
    pub fn required_topics(&self) -> Vec<String> {
        collect_required_topics(&self.topic, &self.topics)
    }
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
    #[serde(default)]
    pub soft_matched: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListNotesFilter {
    pub topic: Option<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    pub tag: Option<String>,
    #[serde(default)]
    pub note_kind: Option<NoteKind>,
    pub uncategorized_only: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

impl ListNotesFilter {
    pub fn required_topics(&self) -> Vec<String> {
        collect_required_topics(&self.topic, &self.topics)
    }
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
    /// 该流下是否包含用户手动设置或文件夹导入来源的笔记（用于侧边栏 1 篇即展示保护）
    #[serde(default)]
    pub has_manual_or_imported: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeywordRuleMode {
    Include,
    Exclude,
}

/// 用户自定义的确定性关键词归类规则（不经 AI，优先级仅次于用户手动）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicKeywordRule {
    pub id: String,
    pub keyword: String,
    pub topic: String,
    pub mode: KeywordRuleMode,
}

/// 前端设置页读写分类规则（流说明 + 关键词规则）的统一 DTO
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClassificationRules {
    #[serde(default)]
    pub stream_descriptions: BTreeMap<String, String>,
    #[serde(default)]
    pub keyword_rules: Vec<TopicKeywordRule>,
}

/// 按瀑布流批量标记标签来源的返回结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarkStreamSourceResult {
    pub topic: String,
    pub source: TopicSource,
    pub updated_notes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicCorrection {
    pub note_id: String,
    pub sample_text: String,
    pub topics: Vec<String>,
    /// 用户本次手动移除的错配瀑布流（负样本纠偏线索，向后兼容旧 taxonomy.json）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_topics: Vec<String>,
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
    /// 用户为瀑布流编写的语义说明（"放什么 / 不放什么"），作为 AI 归类与体检的最高语义权威
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stream_descriptions: BTreeMap<String, String>,
    /// 用户自定义的确定性关键词归类/排除规则（不经 AI，直接生效）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyword_rules: Vec<TopicKeywordRule>,
    /// 笔记级负样本（用户点 × 移除过的流，AI 与体检永久不得加回；用户手动重新添加后自动解除）
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub note_rejected_topics: BTreeMap<String, Vec<String>>,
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

/// 老文件分类体检：单条变更的类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditChangeKind {
    /// 纠偏错配主瀑布流（老文件原分类明显不匹配）
    FixMisplaced,
    /// 清除历史多流遗留的冗余流（收口为唯一主瀑布流）
    RemoveNoiseTag,
    /// 为未分类或 1 篇碎片垃圾流笔记归入清晰健康流
    AssignUncategorized,
    /// 同义/格式差异瀑布流合并归一化
    MergeStream,
}

fn default_true() -> bool {
    true
}

/// 瀑布流同义/碎片/旧编号规范化合并建议
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamMergeProposal {
    pub from_topics: Vec<String>,
    pub target_topic: String,
    pub affected_count: usize,
    pub reason: String,
    /// 账单打开时是否默认勾选（旧编号规范化提案默认不勾选）
    #[serde(default = "default_true")]
    pub default_selected: bool,
    /// 提案类别："duplicate" | "compound" | "normalize_prefix"
    #[serde(default)]
    pub proposal_kind: String,
}

/// 老文件分类体检：单篇笔记待确认变更项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteClassificationChange {
    pub note_id: String,
    pub title: String,
    pub snippet: String,
    pub old_topics: Vec<String>,
    pub new_topics: Vec<String>,
    pub change_kind: AuditChangeKind,
    pub reason: String,
    pub confidence: f64,
    /// 账单打开时是否默认勾选（涉及导入来源标签的冲突建议默认不勾选）
    #[serde(default = "default_true")]
    pub default_selected: bool,
    /// 本条建议是否包含库中尚不存在的新建瀑布流
    #[serde(default)]
    pub is_new_stream: bool,
    /// 本条建议中属于新建的瀑布流名称列表（供 UI 展示「新流」徽章）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_stream_names: Vec<String>,
    /// 是否涉及导入来源标签（供 UI 柔和提示）
    #[serde(default)]
    pub touches_imported: bool,
}

/// 老文件分类体检汇总指标
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassificationAuditSummary {
    pub total_notes: usize,
    pub locked_count: usize,
    pub kept_count: usize,
    pub fix_misplaced_count: usize,
    pub remove_noise_count: usize,
    pub assign_uncategorized_count: usize,
    pub merge_streams_count: usize,
    pub used_llm: bool,
    pub model_engine: String,
}

/// 老文件分类体检完整账单（纯只读分析结果，用户确认前零写盘）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassificationAuditReport {
    pub audit_id: String,
    pub generated_at: DateTime<Local>,
    pub summary: ClassificationAuditSummary,
    pub stream_merges: Vec<StreamMergeProposal>,
    pub changes: Vec<NoteClassificationChange>,
}

/// 老文件分类体检实时进度
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassificationAuditProgress {
    pub stage: String,
    pub processed: usize,
    pub total: usize,
    pub message: String,
}

/// 应用体检账单时用户勾选确认的单篇变更
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyAuditNoteChange {
    pub note_id: String,
    pub old_topics: Vec<String>,
    pub new_topics: Vec<String>,
}

/// 应用体检账单的返回结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyAuditResult {
    pub audit_id: String,
    pub updated_notes: usize,
    pub merged_streams: usize,
    pub skipped_changed_notes: usize,
    pub can_undo: bool,
}

/// 一键撤销体检应用的结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoAuditResult {
    pub audit_id: String,
    pub restored_notes: usize,
    pub skipped_modified_notes: usize,
}

/// 批量导入时目录结构到扁平 `topics`（瀑布流）的映射策略（坚决不做嵌套层级）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DirTopicMode {
    /// 不从目录名生成 topics，沿用原有自动归类逻辑
    #[default]
    None,
    /// 单流极简目录映射：取最具体的非泛词子目录名作为唯一主瀑布流，其余上层目录名降级为 `tags`
    AllLevels,
}

/// 批量导入外部 Markdown / Obsidian 目录的可选配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportOptions {
    /// 保留源文件真实创建时间/修改时间（`birthtime` / `mtime`）作为 `created_at` / `updated_at` 与 ID 时间前缀
    pub preserve_timestamps: bool,
    /// 解析并搬运 Obsidian `![[...]]` 与本地相对路径图片/附件到 `assets/<note_id>/`，并改写为标准 Markdown 引用
    pub resolve_obsidian_embeds: bool,
    /// 目录名到扁平 `topics` 瀑布流的映射策略
    pub dir_topic_mode: DirTopicMode,
    /// 跳过隐藏目录与隐藏文件（如 `.obsidian`、`.trash`、`.git`）
    pub skip_hidden: bool,
    /// 排除的子目录名或相对路径前缀
    pub exclude_dirs: Vec<String>,
    /// 仅演练预检，不落盘也不写索引
    pub dry_run: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            preserve_timestamps: true,
            resolve_obsidian_embeds: true,
            dir_topic_mode: DirTopicMode::None,
            skip_hidden: true,
            exclude_dirs: Vec::new(),
            dry_run: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportReport {
    pub imported: usize,
    pub skipped: usize,
    pub created_ids: Vec<String>,
    #[serde(default)]
    pub copied_assets: usize,
    #[serde(default)]
    pub missing_assets: Vec<String>,
    #[serde(default)]
    pub topics_summary: BTreeMap<String, usize>,
    #[serde(default)]
    pub dry_run: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parsed_query: Option<crate::query_parser::ParsedNaturalQuery>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedAttachment {
    pub relative_path: String,
    pub absolute_path: PathBuf,
}

/// 瀑布流全景台：单个瀑布流节点的统计与近 30 天活跃度
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamExplorerNode {
    pub name: String,
    pub note_count: usize,
    pub matched_count: usize,
    pub todo_count: usize,
    pub meeting_count: usize,
    pub last_updated_at: String,
    /// 该流最早笔记创建时间（RFC3339）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen_at: Option<String>,
    /// 长度 6，近 30 天每 5 天一桶（旧→新）
    pub sparkline: Vec<u32>,
    pub pinned: bool,
    pub archived: bool,
}

/// 瀑布流全景台：按月聚合的真实登山海拔走势点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineElevationPoint {
    pub label: String,
    pub start_date: String,
    pub end_date: String,
    pub new_count: usize,
    pub cumulative_count: usize,
}

/// 瀑布流全景台聚合数据（方案 B：星海总览、单星预览、时光回放，已彻底移除双流共现与热门组合）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamExplorerData {
    pub total_notes: usize,
    pub matched_notes: usize,
    pub selected_topics: Vec<String>,
    pub query: String,
    pub streams: Vec<StreamExplorerNode>,
    pub preview_notes: Vec<NoteSummary>,
    #[serde(default)]
    pub related_notes: Vec<NoteSummary>,
    #[serde(default)]
    pub timeline_elevation: Vec<TimelineElevationPoint>,
}
