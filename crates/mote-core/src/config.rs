use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MoteError, Result};
use crate::storage::write_atomic_private;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl Default for ThemeMode {
    fn default() -> Self {
        Self::System
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalConfig {
    pub vault_path: PathBuf,
    #[serde(default = "default_trash_retention_days")]
    pub trash_retention_days: u32,
    #[serde(default = "default_embedding_preset")]
    pub embedding_preset: EmbeddingPreset,
    #[serde(default)]
    pub hf_endpoint: Option<String>,
    #[serde(default = "default_active_topic_days")]
    pub active_topic_days: u32,
    /// 外观主题：system | light | dark
    #[serde(default)]
    pub theme: ThemeMode,
    /// 全局速记快捷键（避开 ⌘⇧N，默认 Alt+Space）
    #[serde(default = "default_quick_capture_shortcut")]
    pub quick_capture_shortcut: String,
    /// 可选全局瞬查快捷键
    #[serde(default)]
    pub quick_search_shortcut: Option<String>,
    /// 自动归类总开关（默认开启本地规则+原型）
    #[serde(default = "default_auto_organize_enabled")]
    pub auto_organize_enabled: bool,
    /// 允许 AI 一键体检调整用户手动设置的分类（默认关闭：手动分类永不自动改动）
    #[serde(default)]
    pub audit_allow_modify_manual: bool,
    /// 一键体检时将导入来源的分类视同手动完全保护（默认关闭：导入标签默认保留，仅明显矛盾时出建议且默认不勾选）
    #[serde(default)]
    pub audit_treat_imported_as_manual: bool,
    /// 允许 AI 自动新建瀑布流（默认开启）
    #[serde(default = "default_auto_create_stream_enabled")]
    pub auto_create_stream_enabled: bool,
    /// 一键体检时允许拆分历史大杂烩流并聚出新流（默认开启）
    #[serde(default = "default_audit_split_mixed_streams")]
    pub audit_split_mixed_streams: bool,
    /// 极短随手记 / 零散生活杂记的默认去向："quick_notes"（归入「随手记」，默认） | "uncategorized"（留白在「全部」）
    #[serde(default = "default_short_note_fallback_mode")]
    pub short_note_fallback_mode: String,
    /// 高级：用户自由填写的额外分类偏好指令（追加至 AI 分类提示词）
    #[serde(default)]
    pub custom_classification_prompt: String,
    /// 可选 OpenAI 兼容 / Ollama LLM 接口地址
    #[serde(default)]
    pub llm_base_url: Option<String>,
    /// 可选 LLM API Key（本地 Ollama 可留空）
    #[serde(default)]
    pub llm_api_key: Option<String>,
    /// 可选 LLM 模型名（如 gpt-4o-mini / qwen2.5:7b）
    #[serde(default)]
    pub llm_model: Option<String>,
    /// 可选远端/本地 HTTP Embedding 接口地址
    #[serde(default)]
    pub embedding_base_url: Option<String>,
    /// 可选 Embedding API Key
    #[serde(default)]
    pub embedding_api_key: Option<String>,
    /// 可选 Embedding 模型名
    #[serde(default)]
    pub embedding_api_model: Option<String>,
    /// 用户固定/创建的顶部命名无限流列表（流 = 主题切片，底层仍为扁平 Markdown）
    #[serde(default)]
    pub pinned_streams: Vec<String>,
    /// 侧边栏瀑布流默认展示上限（默认 8；用户手动固定的流可越权显示，容器始终受最大高度约束）
    #[serde(default = "default_sidebar_stream_limit")]
    pub sidebar_stream_limit: u32,
    /// 本地离线语音识别（ASR）模型预设
    #[serde(default)]
    pub asr_preset: AsrPreset,
    /// 本地离线语音识别语言（"auto" | "zh" | "en" | "yue" | "ja" | "ko"）
    #[serde(default = "default_asr_language")]
    pub asr_language: String,
    /// 可选第三方 OpenAI 兼容云端 ASR 接口地址（如 https://api.openai.com/v1）
    #[serde(default)]
    pub asr_api_base_url: Option<String>,
    /// 可选第三方云端 ASR API Key
    #[serde(default)]
    pub asr_api_key: Option<String>,
    /// 可选第三方云端 ASR 模型名（如 gpt-4o-transcribe / whisper-large-v3-turbo）
    #[serde(default)]
    pub asr_api_model: Option<String>,
    /// 可选 ASR 热词 / 专业术语提示词（同时支持云端 API prompt 与本地高精度 Fun-ASR-Nano 热词注入）
    #[serde(default)]
    pub asr_api_prompt: Option<String>,
    /// 文档生成默认模板 ID
    #[serde(default = "default_recording_template")]
    pub recording_default_template: String,
    /// 文档生成默认输出文风 ID（支持内置 balanced/formal/conversational/professional 或自定义 style-* ID）
    #[serde(default = "default_writing_style")]
    pub document_writing_style: String,
    /// 启动时自动静默检查软件更新（默认开启）
    #[serde(default = "default_auto_check_updates")]
    pub auto_check_updates: bool,
    /// 用户主动忽略提醒的更新版本号（如 "0.2.0"）
    #[serde(default)]
    pub ignored_update_version: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "kebab-case")]
pub enum WritingStyle {
    /// 平衡清晰（默认）：自然书面语，适合多数常规同步与通用文档
    #[default]
    Balanced,
    /// 正式商务：措辞严谨克制、完整书面句式，适合直接发给客户或汇报
    Formal,
    /// 自然口语：保留沟通节奏与亲和力、减少公文腔，适合内部交流与个人思路整理
    Conversational,
    /// 专业严谨：强保留专有名词、技术参数、量化指标与严谨因果，适合技术/方案文档
    Professional,
}

impl WritingStyle {
    pub fn from_opt_str(raw: Option<&str>) -> Option<Self> {
        let s = raw?.trim().to_ascii_lowercase();
        match s.as_str() {
            "balanced" => Some(Self::Balanced),
            "formal" => Some(Self::Formal),
            "conversational" | "casual" => Some(Self::Conversational),
            "professional" | "technical" => Some(Self::Professional),
            _ => None,
        }
    }

    pub fn display_name_zh(self) -> &'static str {
        match self {
            Self::Balanced => "平衡清晰",
            Self::Formal => "正式商务",
            Self::Conversational => "自然口语",
            Self::Professional => "专业严谨",
        }
    }

    pub fn prompt_directive(self) -> &'static str {
        match self {
            Self::Balanced => {
                "【输出文风：平衡清晰】采用自然、干净、条理清晰的书面中文，客观简洁，既不生硬官僚也不过度口语化。"
            }
            Self::Formal => {
                "【输出文风：正式商务】采用严谨、克制、得体的正式商务书面语，主谓结构完整，避免口语词、情绪化表达或随意缩写，确保可直接通过邮件发给客户或作为正式汇报文档。"
            }
            Self::Conversational => {
                "【输出文风：自然口语】采用轻松、真诚、贴近真人沟通的自然表达，保留说话人的核心语气、生动比喻与交流温度，避免生硬的套话和公文腔，同时去除无意义的口水词和重复。"
            }
            Self::Professional => {
                "【输出文风：专业严谨】采用高度专业、精确的行业/技术书面语，严格保留专有名词、英文缩写、数据指标、边界条件与因果推演，表述精确无歧义，杜绝笼统概括。"
            }
        }
    }
}

const MAX_HOTWORDS_COUNT: usize = 80;
const MAX_HOTWORDS_TOTAL_CHARS: usize = 600;

/// 将新确认的专有名词术语安全合并进现有 ASR 热词提示词（大小写不敏感去重，最多保留 80 条且总字符数 ≤ 600）
pub fn merge_hotwords(existing: Option<&str>, new_terms: &[String]) -> Option<String> {
    let mut ordered: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for raw in existing
        .unwrap_or_default()
        .split([',', '，', ';', '；', '\n', '、'])
    {
        let term = raw.trim();
        if term.is_empty() {
            continue;
        }
        if seen.insert(term.to_ascii_lowercase()) {
            ordered.push(term.to_string());
        }
    }

    for raw in new_terms {
        let term = raw.trim();
        if term.is_empty() || term.chars().count() > 40 {
            continue;
        }
        let key = term.to_ascii_lowercase();
        if seen.insert(key) {
            ordered.push(term.to_string());
        }
    }

    let mut bounded: Vec<String> = Vec::new();
    let mut total_chars = 0usize;
    for term in ordered {
        if bounded.len() >= MAX_HOTWORDS_COUNT {
            break;
        }
        let sep_len = if bounded.is_empty() { 0 } else { 2 }; // ", "
        let term_chars = term.chars().count();
        if total_chars + sep_len + term_chars > MAX_HOTWORDS_TOTAL_CHARS {
            if bounded.is_empty() {
                continue;
            }
            break;
        }
        total_chars += sep_len + term_chars;
        bounded.push(term);
    }

    if bounded.is_empty() {
        None
    } else {
        Some(bounded.join(", "))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum AsrPreset {
    /// 默认本地轻量档：Silero VAD v5 + SenseVoice-Small (INT8, ~230MB)
    SenseVoiceSmallInt8,
    /// 本地高精度大模型档：Silero VAD v5 + Fun-ASR-Nano-2512 (INT8, ~960MB)
    #[serde(rename = "fun-asr-nano-2512-int8", alias = "fun-asr-nano2512-int8")]
    FunAsrNano2512Int8,
    /// 第三方 OpenAI 兼容云端 ASR API
    RemoteApi,
    /// 关闭语音转写
    Disabled,
}

impl Default for AsrPreset {
    fn default() -> Self {
        Self::SenseVoiceSmallInt8
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum EmbeddingPreset {
    /// 默认均衡档：EmbeddingGemma-300M (Q4, ~220MB, 2048 context)
    EmbeddingGemma300mQ4,
    /// 极致轻量档：bge-small-zh-v1.5 (INT8, ~25MB, 512 context)
    BgeSmallZhV15Int8,
    /// 长文/代码高精档：Qwen3-Embedding-0.6B (Q4, ~380MB, 32K context)
    Qwen3Embedding06bQ4,
    /// 仅本地词项兜底（无外部模型权重）
    LexicalOnly,
}

fn default_trash_retention_days() -> u32 {
    30
}

fn default_embedding_preset() -> EmbeddingPreset {
    EmbeddingPreset::EmbeddingGemma300mQ4
}

fn default_active_topic_days() -> u32 {
    30
}

fn default_sidebar_stream_limit() -> u32 {
    8
}

fn default_quick_capture_shortcut() -> String {
    "Alt+Space".to_string()
}

fn default_auto_organize_enabled() -> bool {
    true
}

fn default_auto_create_stream_enabled() -> bool {
    true
}

fn default_audit_split_mixed_streams() -> bool {
    true
}

fn default_short_note_fallback_mode() -> String {
    "quick_notes".to_string()
}

fn default_asr_language() -> String {
    "auto".to_string()
}

fn default_recording_template() -> String {
    "meeting-standard".to_string()
}

fn default_writing_style() -> String {
    "balanced".to_string()
}

fn default_auto_check_updates() -> bool {
    true
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            vault_path: default_vault_path(),
            trash_retention_days: default_trash_retention_days(),
            embedding_preset: default_embedding_preset(),
            hf_endpoint: None,
            active_topic_days: default_active_topic_days(),
            theme: ThemeMode::System,
            quick_capture_shortcut: default_quick_capture_shortcut(),
            quick_search_shortcut: None,
            auto_organize_enabled: default_auto_organize_enabled(),
            audit_allow_modify_manual: false,
            audit_treat_imported_as_manual: false,
            auto_create_stream_enabled: default_auto_create_stream_enabled(),
            audit_split_mixed_streams: default_audit_split_mixed_streams(),
            short_note_fallback_mode: default_short_note_fallback_mode(),
            custom_classification_prompt: String::new(),
            llm_base_url: None,
            llm_api_key: None,
            llm_model: None,
            embedding_base_url: None,
            embedding_api_key: None,
            embedding_api_model: None,
            pinned_streams: Vec::new(),
            sidebar_stream_limit: default_sidebar_stream_limit(),
            asr_preset: AsrPreset::default(),
            asr_language: default_asr_language(),
            asr_api_base_url: None,
            asr_api_key: None,
            asr_api_model: None,
            asr_api_prompt: None,
            recording_default_template: default_recording_template(),
            document_writing_style: default_writing_style(),
            auto_check_updates: default_auto_check_updates(),
            ignored_update_version: None,
        }
    }
}

/// ~/.config/mote/config.toml (优先遵循 XDG / dotfiles 友好路径)
pub fn config_file_path() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("mote").join("config.toml");
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("mote")
        .join("config.toml")
}

pub fn models_cache_dir() -> PathBuf {
    config_file_path()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("models")
}

/// 默认使用 ~/Mote，避开 macOS ~/Documents 的系统 TCC 隐私拦截；
/// 用户可在设置中随时指向 ~/Documents/Mote 或 iCloud Drive 目录。
pub fn default_vault_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Mote")
}

impl GlobalConfig {
    pub fn load() -> Result<Self> {
        let path = config_file_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)?;
        let cfg: Self = toml::from_str(&raw)?;
        Ok(cfg)
    }

    pub fn save(&self) -> Result<PathBuf> {
        let path = config_file_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let encoded = toml::to_string_pretty(self)?;
        write_atomic_private(&path, encoded.as_bytes())?;
        Ok(path)
    }

    pub fn has_llm_config(&self) -> bool {
        non_empty_opt(&self.llm_base_url).is_some() && non_empty_opt(&self.llm_model).is_some()
    }

    pub fn has_remote_embedding_config(&self) -> bool {
        non_empty_opt(&self.embedding_base_url).is_some()
            && non_empty_opt(&self.embedding_api_model).is_some()
    }

    /// 是否已配置可用的第三方 OpenAI 兼容云端 ASR API（本地网关允许留空 API Key）
    pub fn has_remote_asr_config(&self) -> bool {
        non_empty_opt(&self.asr_api_base_url).is_some()
            && non_empty_opt(&self.asr_api_model).is_some()
    }

    /// 生成隐藏完整 API Key 的安全展示副本（供 CLI / 日志输出）
    pub fn masked(&self) -> Self {
        let mut copy = self.clone();
        copy.llm_api_key = copy.llm_api_key.as_deref().map(mask_secret);
        copy.embedding_api_key = copy.embedding_api_key.as_deref().map(mask_secret);
        copy.asr_api_key = copy.asr_api_key.as_deref().map(mask_secret);
        copy
    }
}

fn non_empty_opt(val: &Option<String>) -> Option<&str> {
    val.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn mask_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        "***".to_string()
    } else {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{}***{}", head, tail)
    }
}

/// 统一 Vault 路径解析优先级：
/// 1. 显式传入的 CLI `--vault` 参数
/// 2. 环境变量 `MOTE_VAULT`
/// 3. `~/.config/mote/config.toml` 中的 `vault_path`
/// 4. 默认 `~/Mote`
pub fn resolve_vault_path(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(expand_tilde(p));
    }
    if let Ok(env_path) = env::var("MOTE_VAULT") {
        if !env_path.trim().is_empty() {
            return Ok(expand_tilde(Path::new(&env_path)));
        }
    }
    let cfg = GlobalConfig::load().map_err(|e| MoteError::Config(e.to_string()))?;
    Ok(expand_tilde(&cfg.vault_path))
}

pub fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    } else if s == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_config_toml_deserializes_with_defaults() {
        let legacy_toml = r#"
vault_path = "/tmp/my-mote"
trash_retention_days = 14
"#;
        let cfg: GlobalConfig = toml::from_str(legacy_toml).unwrap();
        assert_eq!(cfg.vault_path, PathBuf::from("/tmp/my-mote"));
        assert_eq!(cfg.trash_retention_days, 14);
        assert_eq!(cfg.sidebar_stream_limit, 8);
        assert_eq!(cfg.theme, ThemeMode::System);
        assert_eq!(cfg.quick_capture_shortcut, "Alt+Space");
        assert_eq!(cfg.quick_search_shortcut, None);
        assert!(cfg.auto_organize_enabled);
        assert!(cfg.auto_check_updates);
        assert_eq!(cfg.ignored_update_version, None);
        assert!(!cfg.has_llm_config());
        assert!(!cfg.has_remote_embedding_config());
    }

    #[test]
    fn config_roundtrip_with_ai_and_theme_fields() {
        let mut cfg = GlobalConfig::default();
        cfg.theme = ThemeMode::Dark;
        cfg.quick_capture_shortcut = "CommandOrControl+Shift+M".into();
        cfg.quick_search_shortcut = Some("Alt+K".into());
        cfg.llm_base_url = Some("http://localhost:11434/v1".into());
        cfg.llm_api_key = Some("sk-1234567890abcdef".into());
        cfg.llm_model = Some("qwen2.5:7b".into());

        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: GlobalConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.theme, ThemeMode::Dark);
        assert!(decoded.has_llm_config());
        assert_eq!(
            decoded.masked().llm_api_key.as_deref(),
            Some("sk-1***cdef")
        );
    }

    #[test]
    fn asr_preset_kebab_case_and_remote_config_masking() {
        assert_eq!(
            serde_json::to_string(&AsrPreset::SenseVoiceSmallInt8).unwrap(),
            "\"sense-voice-small-int8\""
        );
        assert_eq!(
            serde_json::to_string(&AsrPreset::FunAsrNano2512Int8).unwrap(),
            "\"fun-asr-nano-2512-int8\""
        );
        assert_eq!(
            serde_json::to_string(&AsrPreset::RemoteApi).unwrap(),
            "\"remote-api\""
        );
        assert_eq!(
            serde_json::to_string(&AsrPreset::Disabled).unwrap(),
            "\"disabled\""
        );

        let mut cfg = GlobalConfig::default();
        assert_eq!(cfg.asr_preset, AsrPreset::SenseVoiceSmallInt8);
        assert!(!cfg.has_remote_asr_config());

        cfg.asr_preset = AsrPreset::FunAsrNano2512Int8;
        cfg.asr_api_base_url = Some("https://api.openai.com/v1".into());
        cfg.asr_api_key = Some("sk-proj-secret123456".into());
        cfg.asr_api_model = Some("gpt-4o-transcribe".into());
        cfg.asr_api_prompt = Some("Mote, Redis, Kubernetes".into());
        assert!(cfg.has_remote_asr_config());

        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: GlobalConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.asr_preset, AsrPreset::FunAsrNano2512Int8);
        assert!(decoded.has_remote_asr_config());
        assert_eq!(
            decoded.asr_api_prompt.as_deref(),
            Some("Mote, Redis, Kubernetes")
        );
        assert_eq!(
            decoded.masked().asr_api_key.as_deref(),
            Some("sk-p***3456")
        );
    }

    #[test]
    fn merge_hotwords_enforces_count_and_total_char_limits() {
        // 1. 超过 80 条短词：严格截断至 80 条
        let short_terms: Vec<String> = (0..120).map(|i| format!("T{:02}", i)).collect();
        let merged = merge_hotwords(None, &short_terms).unwrap();
        let parts: Vec<&str> = merged.split(", ").collect();
        assert_eq!(parts.len(), 80);
        assert!(merged.chars().count() <= 600);

        // 2. 较长术语：严格控制在 600 字符以内
        let long_terms: Vec<String> = (0..60).map(|i| format!("企业级专业术语编号{:02}", i)).collect();
        let merged_long = merge_hotwords(Some("Mote"), &long_terms).unwrap();
        assert!(merged_long.starts_with("Mote"));
        assert!(merged_long.chars().count() <= 600);
        assert!(merged_long.split(", ").count() <= 80);
    }
}
