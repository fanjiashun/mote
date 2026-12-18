use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::GlobalConfig;
use crate::embedder::{l2_normalize, Embedder, LocalLexicalEmbedder};
use crate::error::{MoteError, Result};
use crate::model::{Note, SearchHit, TopicCorrection};
use crate::organize::{
    is_generic_topic_name, is_offline_compound_topic_name, is_placeholder_topic,
    strip_non_semantic_markup, truncate_chars,
};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_LLM_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_HTTP_ATTEMPTS: u32 = 3;
const REMOTE_EMBED_CONCURRENCY: usize = 4;

fn is_retryable_status(code: u16) -> bool {
    matches!(code, 408 | 429 | 500 | 502 | 503 | 504)
}

fn parse_retry_after(resp: &ureq::Response) -> Option<Duration> {
    let secs = resp.header("Retry-After")?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(secs.clamp(1, 5)))
}

fn retry_backoff(attempt: u32, retry_after: Option<Duration>) -> Duration {
    retry_after.unwrap_or_else(|| Duration::from_millis(300 * (1u64 << attempt)))
}

fn format_ureq_error(prefix: &str, endpoint: &str, err: ureq::Error) -> MoteError {
    match err {
        ureq::Error::Status(code, r) => {
            let body = r.into_string().unwrap_or_default();
            MoteError::Llm(format!(
                "{}HTTP {} from {}: {}",
                prefix,
                code,
                endpoint,
                truncate_chars(&body, 240)
            ))
        }
        ureq::Error::Transport(t) => {
            MoteError::Llm(format!("{}request failed ({}): {}", prefix, endpoint, t))
        }
    }
}

fn send_json_with_retry<F>(
    build_req: F,
    payload: &Value,
    endpoint: &str,
    prefix: &str,
) -> Result<ureq::Response>
where
    F: Fn() -> ureq::Request,
{
    for attempt in 0..MAX_HTTP_ATTEMPTS {
        match build_req().send_json(payload.clone()) {
            Ok(resp) => return Ok(resp),
            Err(ureq::Error::Status(code, r))
                if is_retryable_status(code) && attempt + 1 < MAX_HTTP_ATTEMPTS =>
            {
                let delay = retry_backoff(attempt, parse_retry_after(&r));
                thread::sleep(delay);
            }
            Err(ureq::Error::Transport(_)) if attempt + 1 < MAX_HTTP_ATTEMPTS => {
                thread::sleep(retry_backoff(attempt, None));
            }
            Err(e) => return Err(format_ureq_error(prefix, endpoint, e)),
        }
    }
    unreachable!()
}

fn call_get_with_retry<F>(build_req: F, endpoint: &str, prefix: &str) -> Result<ureq::Response>
where
    F: Fn() -> ureq::Request,
{
    for attempt in 0..MAX_HTTP_ATTEMPTS {
        match build_req().call() {
            Ok(resp) => return Ok(resp),
            Err(ureq::Error::Status(code, r))
                if is_retryable_status(code) && attempt + 1 < MAX_HTTP_ATTEMPTS =>
            {
                let delay = retry_backoff(attempt, parse_retry_after(&r));
                thread::sleep(delay);
            }
            Err(ureq::Error::Transport(_)) if attempt + 1 < MAX_HTTP_ATTEMPTS => {
                thread::sleep(retry_backoff(attempt, None));
            }
            Err(e) => return Err(format_ureq_error(prefix, endpoint, e)),
        }
    }
    unreachable!()
}

/// 语义召回后的单个候选瀑布流上下文（含用户流说明与代表标题，消除流名多义性）
#[derive(Debug, Clone)]
pub struct CandidateStreamContext {
    pub name: String,
    pub note_count: usize,
    pub pinned: bool,
    pub sample_titles: Vec<String>,
    /// 用户在设置中为该流编写的语义说明（"放什么 / 不放什么"），作为最高语义权威
    pub description: Option<String>,
}

/// 统一分类判定策略（新笔记归类与老文件体检共享同一份单流规则内核，防止两边漂移）
#[derive(Debug, Clone)]
pub struct ClassificationPromptPolicy {
    pub auto_create_stream_enabled: bool,
    /// "quick_notes"（极短随手记归入「随手记」） | "uncategorized"（留白在「全部」）
    pub short_note_fallback_mode: String,
    pub custom_prompt: String,
}

impl Default for ClassificationPromptPolicy {
    fn default() -> Self {
        Self {
            auto_create_stream_enabled: true,
            short_note_fallback_mode: "quick_notes".to_string(),
            custom_prompt: String::new(),
        }
    }
}

impl ClassificationPromptPolicy {
    pub fn from_config(cfg: &GlobalConfig) -> Self {
        Self {
            auto_create_stream_enabled: cfg.auto_create_stream_enabled,
            short_note_fallback_mode: cfg.short_note_fallback_mode.clone(),
            custom_prompt: cfg.custom_classification_prompt.trim().to_string(),
        }
    }
}

/// 格式化候选流清单（自动注入用户编写的「流说明」作为最高语义约束）
fn format_stream_catalog_lines(streams: &[CandidateStreamContext], limit: usize) -> Vec<String> {
    let mut lines = Vec::with_capacity(streams.len().min(limit));
    for c in streams.iter().take(limit) {
        let clean = c.name.trim();
        if clean.is_empty() || is_placeholder_topic(clean) {
            continue;
        }
        let pin_mark = if c.pinned { "·置顶" } else { "" };
        let mut line = format!("- {}（{}篇{}）", clean, c.note_count, pin_mark);
        if let Some(desc) = c.description.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            line.push_str(&format!("【用户规则：{}】", truncate_chars(desc, 80)));
        }
        if !c.sample_titles.is_empty() {
            let examples: Vec<String> = c
                .sample_titles
                .iter()
                .take(3)
                .map(|t| truncate_chars(t.trim(), 20))
                .collect();
            line.push_str(&format!(" 例：{}", examples.join(" / ")));
        }
        lines.push(line);
    }
    lines
}

/// 新笔记归类与老文件体检共享的单流极简三分支分类核心契约（Single Source of Truth）
fn build_shared_classification_rules(policy: &ClassificationPromptPolicy) -> String {
    let short_rule = if policy.short_note_fallback_mode == "uncategorized" {
        "【情况 C · 极短/无明确主题随手记】：内容极短、测试性或纯生活碎片，返回空数组 []（留白在「全部」）。"
    } else {
        "【情况 C · 极短/无明确主题随手记】：内容极短、测试性（如随手测试一句话）或纯生活碎片，统一归入「随手记」，不要强造冷门分类。"
    };
    let create_rule = if policy.auto_create_stream_enabled {
        concat!(
            "【情况 B · 明确独立主题新建 1 个流】：若已有流均不匹配，按以下优先级决定唯一主瀑布流（2~6 字干净短名，无数字编号、无「·」拼接符，不与已有流同义重复）：\n",
            "  - 若内容属于明确的长期项目、特定客户或专门领域，直接用该具体对象/领域名新建 1 个流；\n",
            "  - 若属于常见通用记录形态且库中尚无同义已有流，优先复用以下通用标准流名（避免同义分裂，绝不预造冷门孤岛流）：\n",
            "    · 读书/课程/语言/技能知识沉淀 →「学习笔记」\n",
            "    · 创意点子/产品构想/零散灵感 →「灵感想法」\n",
            "    · 软件折腾/配置技巧/效率或AI工具 →「工具效率」\n",
            "    · 阶段总结/复盘反思/深度感悟 →「复盘思考」\n",
            "    · 泛例会/跨团队评审/无单一项目的会议 →「会议纪要」\n",
            "    · 极短记录/生活碎片/测试随手记 →「随手记」\n",
            "  - 注意：若「已有健康瀑布流清单」中已存在用户自己的同义流（如用户已建「AI工具」「读书笔记」），务必按情况 A 直接复用已有流，绝不重复新建。"
        )
    } else {
        "【新建流已关闭】：用户已关闭自动新建瀑布流，请严格只从「已有健康瀑布流清单」中选择最匹配的那 1 个；若均不匹配则按情况 C 处理，绝不新建流名。"
    };

    let mut rules = format!(
        "核心归类判定内核（严格遵循「一篇文章只属于一个瀑布流」单流极简原则，每篇最多输出 1 个最核心主瀑布流，严禁多流叠加）：\n\
        1. 【流名与用户规则忠实】：严格依据流名本身的真实语义及【用户规则】判断，绝不把无关内容硬塞进不匹配的大流。\n\
        2. 【情况 A · 直接匹配已有流】：若内容与某个已有瀑布流高度契合，直接原样复写最匹配的 1 个已有流名（不要改写大小写/空格）。\n\
        3. {create_rule}\n\
        4. 【会议录音专项规则】：若笔记含会议录音/逐字稿或属于会议记录——若明确围绕某个特定客户或具体项目展开，优先直接归入该项目/客户流；若是泛泛的内部例会、跨团队评审、头脑风暴或无单一具体项目归属的会议，统一归入「会议纪要」，不被逐字稿里的局部闲聊带偏。\n\
        5. {short_rule}\n\
        6. 【禁止项】：每篇最多 1 个流（多维检索交给 tags）；严禁造对象+领域拼接名；除用户明确置顶或受保护原流外，严禁输出「项目」「记录」「工作」「笔记」「文档」「资料」「汇总」「整理」「未分类」「其他」等空泛容器词；严禁输出该笔记的「禁止流」列表中的流名。"
    );

    if !policy.custom_prompt.is_empty() {
        rules.push_str("\n7. 【用户补充自定义偏好】：");
        rules.push_str(&truncate_chars(&policy.custom_prompt, 300));
    }
    rules
}

/// 老文件分类体检：待 LLM 复核的单篇疑似错配或未分类样本
#[derive(Debug, Clone)]
pub struct AuditLlmReviewItem {
    pub note_id: String,
    pub title: String,
    pub excerpt: String,
    pub current_topics: Vec<String>,
    pub diagnostic: String,
    pub suggested_candidates: Vec<String>,
    /// 本篇受保护的标签（用户手动/关键词强规则命中），LLM 绝不可移除
    pub protected_topics: Vec<String>,
    /// 本篇禁止归入的标签（用户曾点 × 移出的负样本或关键词排除规则）
    pub forbidden_topics: Vec<String>,
}

/// 老文件分类体检：LLM 返回的单篇复核裁决
#[derive(Debug, Clone)]
pub struct AuditLlmDecision {
    pub note_id: String,
    pub keep_original: bool,
    pub topics: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AiOrganizeSuggestion {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConnectionTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub model: String,
    pub endpoint: String,
    pub message: String,
}

/// 通用对话消息结构（用于多轮对话、会议纪要模板与流式补全）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamProtocol {
    OpenAi,
    Anthropic,
    Ollama,
}

/// 同步、轻量、无 async runtime 冲突的 OpenAI 兼容 / Ollama LLM 客户端
#[derive(Debug, Clone)]
pub struct LlmClient {
    base_url: String,
    api_key: Option<String>,
    model: String,
    agent: ureq::Agent,
}

impl LlmClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
    ) -> Self {
        // 统一复用连接池与 TLS 会话，超时按单次 Request 精确覆写
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(DEFAULT_CONNECT_TIMEOUT)
            .build();
        Self {
            base_url: base_url.into().trim().trim_end_matches('/').to_string(),
            api_key: api_key
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty()),
            model: model.into().trim().to_string(),
            agent,
        }
    }

    pub fn from_config(cfg: &GlobalConfig) -> Option<Self> {
        let base_url = cfg.llm_base_url.as_deref()?.trim();
        let model = cfg.llm_model.as_deref()?.trim();
        if base_url.is_empty() || model.is_empty() {
            return None;
        }
        Some(Self::new(base_url, cfg.llm_api_key.clone(), model))
    }

    pub fn chat_endpoint(&self) -> String {
        resolve_chat_endpoint(&self.base_url)
    }

    pub fn models_endpoint(&self) -> String {
        resolve_models_endpoint(&self.base_url)
    }

    fn is_ollama_native_chat(&self) -> bool {
        let ep = self.chat_endpoint();
        ep.ends_with("/api/chat")
    }

    fn is_anthropic_messages(&self) -> bool {
        is_anthropic_url(&self.base_url)
    }

    fn stream_protocol(&self) -> StreamProtocol {
        if self.is_anthropic_messages() {
            StreamProtocol::Anthropic
        } else if self.is_ollama_native_chat() {
            StreamProtocol::Ollama
        } else {
            StreamProtocol::OpenAi
        }
    }

    /// 流式对话补全（支持 OpenAI SSE、Anthropic SSE 与 Ollama NDJSON；若网关不支持 stream 返回非流式 JSON，自动回退）
    ///
    /// - `timeout_secs`：读取超时秒数，建议长会议纪要使用 `180` 秒；
    /// - `on_delta`：每收到一段增量文本即触发回调，用于实时推流；
    /// - 返回值：本次补全生成的完整文本。
    pub fn stream_chat_completion(
        &self,
        messages: &[ChatMessage],
        timeout_secs: u64,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String> {
        self.stream_chat_completion_with_options(messages, 0.3, None, timeout_secs, on_delta)
    }

    /// 带温度与最大 token 选项的流式对话补全
    pub fn stream_chat_completion_with_options(
        &self,
        messages: &[ChatMessage],
        temperature: f32,
        max_tokens: Option<u32>,
        timeout_secs: u64,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String> {
        if messages.is_empty() {
            return Err(MoteError::Llm("messages cannot be empty".to_string()));
        }

        let endpoint = self.chat_endpoint();
        let protocol = self.stream_protocol();
        let payload = build_chat_payload(
            &self.model,
            protocol,
            messages,
            temperature,
            max_tokens,
            true,
        );

        let timeout = Duration::from_secs(timeout_secs.max(1));
        let deadline = Instant::now() + timeout;

        let resp = send_json_with_retry(
            || {
                let mut req = self
                    .agent
                    .post(&endpoint)
                    .timeout(timeout)
                    .set("Content-Type", "application/json");
                match protocol {
                    StreamProtocol::Anthropic => {
                        req = req
                            .set("Accept", "text/event-stream, application/json")
                            .set("anthropic-version", "2023-06-01");
                        if let Some(ref key) = self.api_key {
                            req = req.set("x-api-key", key);
                        }
                    }
                    StreamProtocol::Ollama => {
                        req = req.set("Accept", "application/x-ndjson, application/json");
                        if let Some(ref key) = self.api_key {
                            req = req.set("Authorization", &format!("Bearer {}", key));
                        }
                    }
                    StreamProtocol::OpenAi => {
                        req = req.set("Accept", "text/event-stream, application/json");
                        if let Some(ref key) = self.api_key {
                            req = req.set("Authorization", &format!("Bearer {}", key));
                        }
                    }
                }
                req
            },
            &payload,
            &endpoint,
            "",
        )?;

        let content_type = resp.content_type().to_lowercase();
        let reader = BufReader::new(resp.into_reader());
        read_stream_or_fallback_with_limits(
            reader,
            &content_type,
            protocol,
            Some(deadline),
            MAX_LLM_RESPONSE_BYTES,
            on_delta,
        )
    }

    /// 非流式多消息对话补全（支持自定义长超时，适用于后台 Map 分段提炼等场景）
    pub fn chat_messages(
        &self,
        messages: &[ChatMessage],
        temperature: f32,
        timeout_secs: u64,
    ) -> Result<String> {
        if messages.is_empty() {
            return Err(MoteError::Llm("messages cannot be empty".to_string()));
        }
        let endpoint = self.chat_endpoint();
        let protocol = self.stream_protocol();
        let payload = build_chat_payload(&self.model, protocol, messages, temperature, None, false);
        let timeout = Duration::from_secs(timeout_secs.max(1));

        let resp = send_json_with_retry(
            || {
                let mut req = self
                    .agent
                    .post(&endpoint)
                    .timeout(timeout)
                    .set("Content-Type", "application/json");
                if protocol == StreamProtocol::Anthropic {
                    req = req.set("anthropic-version", "2023-06-01");
                    if let Some(ref key) = self.api_key {
                        req = req.set("x-api-key", key);
                    }
                } else if let Some(ref key) = self.api_key {
                    req = req.set("Authorization", &format!("Bearer {}", key));
                }
                req
            },
            &payload,
            &endpoint,
            "",
        )?;

        let value: Value = resp
            .into_json()
            .map_err(|e| MoteError::Llm(format!("invalid JSON response: {}", e)))?;

        extract_chat_content(&value).ok_or_else(|| {
            MoteError::Llm(format!(
                "missing assistant message content in response: {}",
                truncate_chars(&value.to_string(), 240)
            ))
        })
    }

    /// 轻量连通性测试：验证 URL、API Key 与模型 ID 是否真实可用，并返回延迟（ms）
    pub fn test_connection(&self) -> Result<LlmConnectionTestResult> {
        let endpoint = self.chat_endpoint();
        let started = Instant::now();
        let reply = self.chat_completion_with_timeout(
            Duration::from_secs(15),
            "You are a concise health-check responder.",
            "Reply with OK.",
            0.0,
            Some(16),
        )?;
        let latency_ms = started.elapsed().as_millis() as u64;
        Ok(LlmConnectionTestResult {
            ok: true,
            latency_ms,
            model: self.model.clone(),
            endpoint,
            message: if reply.trim().is_empty() {
                "连接成功".to_string()
            } else {
                format!("连接成功 · {}ms", latency_ms)
            },
        })
    }

    /// 从 OpenAI 兼容 `/models`、Anthropic `/v1/models` 或 Ollama `/api/tags` 拉取可用模型 ID 列表
    pub fn list_models(&self) -> Result<Vec<String>> {
        let endpoint = self.models_endpoint();
        let timeout = Duration::from_secs(12);
        let resp = call_get_with_retry(
            || {
                let mut req = self
                    .agent
                    .get(&endpoint)
                    .timeout(timeout)
                    .set("Accept", "application/json");
                if self.is_anthropic_messages() {
                    req = req.set("anthropic-version", "2023-06-01");
                    if let Some(ref key) = self.api_key {
                        req = req.set("x-api-key", key);
                    }
                } else if let Some(ref key) = self.api_key {
                    req = req.set("Authorization", &format!("Bearer {}", key));
                }
                req
            },
            &endpoint,
            "",
        )?;

        let value: Value = resp
            .into_json()
            .map_err(|e| MoteError::Llm(format!("invalid JSON response: {}", e)))?;

        Ok(extract_model_ids(&value))
    }

    /// 统一单流三分支精准归类（Stage 2）：
    /// - 接收经本地 Embedding 语义召回的相关候选流（附用户流说明与代表标题）与最相似历史正/负纠偏样本；
    /// - 拼接录音逐字稿，且不传入粗糙本地预猜消除锚定偏置；
    /// - 共享 `build_shared_classification_rules` 单流三分支契约（匹配已有 / 明确主题新建 / 极短随手记或留白）。
    #[allow(clippy::too_many_arguments)]
    pub fn organize_note_with_recalled_context(
        &self,
        note: &Note,
        transcript_text: &str,
        candidate_streams: &[CandidateStreamContext],
        relevant_corrections: &[TopicCorrection],
        pinned_streams: &[String],
        policy: &ClassificationPromptPolicy,
        forbidden_topics: &[String],
    ) -> Result<AiOrganizeSuggestion> {
        let mut allowed_override: HashSet<String> = HashSet::new();
        for s in pinned_streams {
            let clean = s.trim().trim_start_matches('#').trim();
            if !clean.is_empty() {
                allowed_override.insert(clean.to_string());
            }
        }
        for c in candidate_streams {
            let clean = c.name.trim();
            if !clean.is_empty() && !is_placeholder_topic(clean) {
                if c.pinned {
                    allowed_override.insert(clean.to_string());
                }
            }
        }
        if policy.short_note_fallback_mode != "uncategorized" {
            allowed_override.insert("随手记".to_string());
        }

        let stream_lines = format_stream_catalog_lines(candidate_streams, 36);

        let correction_examples: Vec<String> = relevant_corrections
            .iter()
            .filter(|c| {
                c.topics.iter().any(|t| !is_placeholder_topic(t)) || !c.removed_topics.is_empty()
            })
            .take(6)
            .map(|c| {
                if c.removed_topics.is_empty() {
                    format!(
                        "- 「{}」 => 归入 {:?}",
                        truncate_chars(&c.sample_text, 72),
                        c.topics
                    )
                } else {
                    format!(
                        "- 「{}」 => 归入 {:?}（用户曾移出：{:?}）",
                        truncate_chars(&c.sample_text, 72),
                        c.topics,
                        c.removed_topics
                    )
                }
            })
            .collect();

        let shared_rules = build_shared_classification_rules(policy);
        let system_prompt = format!(
            "你是极简本地笔记应用 Mote 的精准归类助手。请严格输出单个合法 JSON 对象，不要包含任何多余解释。\n\
            JSON 字段要求：\n\
            - title: 精炼自然的中文或中英标题（不超过 24 字）\n\
            - summary: 直接概括核心信息的一句话摘要（不超过 80 字，禁止“用户认为/这篇笔记记录了”等机器腔）\n\
            - topics: 0 或 1 个最核心的主瀑布流数组（单流原则，绝不返回多个流）\n\
            - tags: 2~5 个精炼高召回检索关键词数组（不带 # 号，用于多维度搜索找回）\n\n\
            {shared_rules}"
        );

        let body_excerpt = truncate_chars(&note.body, 2600);
        let transcript_block = if transcript_text.trim().is_empty() {
            String::new()
        } else {
            format!(
                "\n录音逐字稿节选：\n{}\n",
                truncate_chars(transcript_text.trim(), 1400)
            )
        };
        let title_hint = if is_placeholder_topic(&note.meta.title) {
            "（尚未命名）"
        } else {
            note.meta.title.as_str()
        };
        let forbidden_block = if forbidden_topics.is_empty() {
            String::new()
        } else {
            format!("\n禁止流（用户已明确移出或排除，绝不可选）：{:?}", forbidden_topics)
        };
        let user_prompt = format!(
            "已有健康瀑布流清单（已按相关性召回）：\n{}\n\n最相似的历史人工纠偏参考：\n{}\n\n待整理笔记：\n标题：{}\n现有标签：{:?}{}\n正文：\n{}{}\n请只返回 JSON：",
            if stream_lines.is_empty() {
                "暂无已有瀑布流".to_string()
            } else {
                stream_lines.join("\n")
            },
            if correction_examples.is_empty() {
                "暂无".to_string()
            } else {
                correction_examples.join("\n")
            },
            title_hint,
            note.meta.tags,
            forbidden_block,
            body_excerpt,
            transcript_block
        );

        let content = self.chat_completion(&system_prompt, &user_prompt, 0.15)?;
        let mut suggestion = parse_organize_suggestion_with_allowed(&content, &allowed_override)?;
        if !forbidden_topics.is_empty() {
            let forb: HashSet<&str> = forbidden_topics.iter().map(String::as_str).collect();
            suggestion.topics.retain(|t| !forb.contains(t.as_str()));
        }
        if !policy.auto_create_stream_enabled {
            let existing: HashSet<&str> = candidate_streams
                .iter()
                .map(|c| c.name.as_str())
                .chain(pinned_streams.iter().map(String::as_str))
                .collect();
            suggestion.topics.retain(|t| {
                existing.contains(t.as_str())
                    || (policy.short_note_fallback_mode != "uncategorized" && t == "随手记")
            });
        }
        suggestion.topics.truncate(1);
        Ok(suggestion)
    }

    /// 老文件分类体检批量复核（每批最多 12 篇，与新笔记共享同一单流三分支判定内核）：
    /// - 严格保护手动标签与项目流，并在返回前硬拦截 `forbidden_topics` 与 `·` 拼接名；
    /// - 忠实流名语义与用户流说明；
    /// - 任意单批失败记录日志，若全部批次均失败显式返回 `Err`，绝不静默吞错。
    pub fn review_audit_candidates_batch(
        &self,
        items: &[AuditLlmReviewItem],
        healthy_streams: &[CandidateStreamContext],
        pinned_streams: &[String],
        policy: &ClassificationPromptPolicy,
    ) -> Result<Vec<AuditLlmDecision>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut allowed_override: HashSet<String> = HashSet::new();
        for s in pinned_streams {
            let clean = s.trim().trim_start_matches('#').trim();
            if !clean.is_empty() {
                allowed_override.insert(clean.to_string());
            }
        }
        for h in healthy_streams {
            let clean = h.name.trim();
            if !clean.is_empty() {
                allowed_override.insert(clean.to_string());
            }
        }
        for item in items {
            for cur in item.current_topics.iter().chain(item.protected_topics.iter()) {
                let clean = cur.trim().trim_start_matches('#').trim();
                if !clean.is_empty()
                    && !is_placeholder_topic(clean)
                    && !is_offline_compound_topic_name(clean)
                    && !is_generic_topic_name(clean)
                {
                    allowed_override.insert(clean.to_string());
                }
            }
        }
        if policy.short_note_fallback_mode != "uncategorized" {
            allowed_override.insert("随手记".to_string());
        }

        let stream_catalog = format_stream_catalog_lines(healthy_streams, 40);
        let shared_rules = build_shared_classification_rules(policy);

        let mut all_decisions: Vec<AuditLlmDecision> = Vec::with_capacity(items.len());
        const BATCH_SIZE: usize = 12;

        let system_prompt = format!(
            "你是极简本地笔记应用 Mote 的分类体检专家。请严格输出单个合法 JSON 对象，不要包含多余解释。\n\
            {shared_rules}\n\n\
            体检专属准则：\n\
            - 【对的不动】：若当前单流分类已准确合理，直接输出 action=\"keep\"，不瞎改。\n\
            - 【受保护标签不可删】：若笔记列出「受保护标签」（用户手动设置或强规则命中），请保持该主标签不动（action=\"keep\"）。\n\
            - 【单流收口】：每篇笔记严格只归属 1 个最核心主瀑布流；若历史笔记遗留了多个冗余流，只保留最准确的那 1 个。\n\
            - 【批量同主题统一命名】：若同一批里有几篇同属某明确新类别（如同一客户项目、通用会议纪要、某类工具实践），请使用一致、干净的 2~6 字流名，不要起同义分裂名。\n\
            - 【待归类留白】：若某篇确实不属于已有流、且不确定是否值得单独建流（需要交给后续全库聚团再判断），可输出 action=\"update\" 且 topics=[]。\n\
            - 输出固定 JSON 格式：{{\"decisions\": [{{\"id\": \"笔记ID\", \"action\": \"keep\"|\"update\", \"topics\": [\"主瀑布流名\"], \"reason\": \"15字以内简明中文理由\"}}]}}，每篇 topics 最多 1 个，必须覆盖输入中的每一篇笔记。"
        );

        let existing_set: HashSet<&str> = healthy_streams
            .iter()
            .map(|h| h.name.as_str())
            .chain(pinned_streams.iter().map(String::as_str))
            .collect();
        let forbidden_by_id: HashMap<&str, HashSet<&str>> = items
            .iter()
            .filter(|it| !it.forbidden_topics.is_empty())
            .map(|it| {
                (
                    it.note_id.as_str(),
                    it.forbidden_topics.iter().map(String::as_str).collect(),
                )
            })
            .collect();

        let mut any_batch_ok = false;
        let mut last_err: Option<MoteError> = None;

        for chunk in items.chunks(BATCH_SIZE) {
            let mut note_blocks = Vec::with_capacity(chunk.len());
            for item in chunk {
                let cands = if item.suggested_candidates.is_empty() {
                    "无特别推荐".to_string()
                } else {
                    item.suggested_candidates.join("、")
                };
                let prot = if item.protected_topics.is_empty() {
                    String::new()
                } else {
                    format!("\n  受保护标签(必须保留): {:?}", item.protected_topics)
                };
                let forb = if item.forbidden_topics.is_empty() {
                    String::new()
                } else {
                    format!("\n  禁止流(绝不可选): {:?}", item.forbidden_topics)
                };
                note_blocks.push(format!(
                    "- id: {}\n  标题: {}\n  当前分类: {:?}{}{}\n  体检疑点: {}\n  近邻候选流: {}\n  内容节选: {}",
                    item.note_id,
                    truncate_chars(&item.title, 40),
                    item.current_topics,
                    prot,
                    forb,
                    item.diagnostic,
                    cands,
                    truncate_chars(&item.excerpt, 320)
                ));
            }

            let user_prompt = format!(
                "当前已有健康瀑布流清单：\n{}\n\n待复核笔记（共 {} 篇）：\n{}\n\n请只返回 JSON：",
                if stream_catalog.is_empty() {
                    "暂无".to_string()
                } else {
                    stream_catalog.join("\n")
                },
                chunk.len(),
                note_blocks.join("\n\n")
            );

            match self.chat_completion(&system_prompt, &user_prompt, 0.1) {
                Ok(content) => match parse_audit_decisions_response(&content, &allowed_override) {
                    Ok(mut parsed) => {
                        any_batch_ok = true;
                        for dec in &mut parsed {
                            if let Some(forb_set) = forbidden_by_id.get(dec.note_id.as_str()) {
                                dec.topics.retain(|t| !forb_set.contains(t.as_str()));
                            }
                            if !policy.auto_create_stream_enabled {
                                dec.topics.retain(|t| {
                                    existing_set.contains(t.as_str())
                                        || (policy.short_note_fallback_mode != "uncategorized"
                                            && t == "随手记")
                                });
                            }
                            dec.topics.truncate(1);
                        }
                        all_decisions.extend(parsed);
                    }
                    Err(err) => {
                        eprintln!(
                            "[mote] LLM audit review batch ({} notes) parse failed: {}",
                            chunk.len(),
                            err
                        );
                        last_err = Some(err);
                    }
                },
                Err(err) => {
                    eprintln!(
                        "[mote] LLM audit review batch ({} notes) failed: {}",
                        chunk.len(),
                        err
                    );
                    last_err = Some(err);
                }
            }
        }

        if any_batch_ok {
            Ok(all_decisions)
        } else {
            Err(last_err.unwrap_or_else(|| {
                MoteError::Llm("LLM audit review failed for all batches".to_string())
            }))
        }
    }

    /// 体检阶段 5：为「待归类池」中自然聚出的高纯度候选团（每个团 ≥ 2 篇）一次性审慎命名。
    /// 允许模型对凑数杂烩团返回 `null`（驳回建流、继续留白），同时优先复用已有健康流名防止重复造流。
    pub fn name_emerging_clusters_batch(
        &self,
        clusters: &[Vec<String>],
        existing_streams: &[CandidateStreamContext],
        policy: &ClassificationPromptPolicy,
    ) -> Result<Vec<Option<String>>> {
        if clusters.is_empty() || !policy.auto_create_stream_enabled {
            return Ok(vec![None; clusters.len()]);
        }
        let stream_lines = format_stream_catalog_lines(existing_streams, 40);
        let mut cluster_blocks = Vec::with_capacity(clusters.len());
        for (i, samples) in clusters.iter().enumerate() {
            let joined: Vec<String> = samples
                .iter()
                .take(6)
                .map(|s| format!("  - {}", truncate_chars(s.trim(), 90)))
                .collect();
            cluster_blocks.push(format!("[候选团 {}]（共 {} 篇）\n{}", i + 1, samples.len(), joined.join("\n")));
        }

        let custom_block = if policy.custom_prompt.is_empty() {
            String::new()
        } else {
            format!("\n用户额外偏好：{}", truncate_chars(&policy.custom_prompt, 240))
        };

        let system_prompt = format!(
            "你是极简笔记应用 Mote 的新瀑布流命名专家。请严格输出单个合法 JSON 对象：{{\"names\": [\"流名或null\", ...]}}。\n\
            规则：\n\
            1. 输入的每个候选团都是从待归类笔记中按向量聚出的 ≥2 篇笔记；\n\
            2. 如果某个团主题清晰一致（如多篇同一客户/具体项目，或常见通用形态），请给出 2~6 字干净简洁的中文或中英流名（无序号、无「·」拼接符）；若与已有健康流语义高度重合，请直接原样复用已有流名；通用记录形态优先统一使用「学习笔记」「灵感想法」「工具效率」「复盘思考」「会议纪要」「随手记」以避免同义分裂；\n\
            3. 如果某个团其实只是勉强凑近的无关杂文，或全都是无意义测试随手记，请严格返回 null（不要硬凑流名）；\n\
            4. 数组长度必须严格等于候选团数量 {}，一一对应。{}",
            clusters.len(),
            custom_block
        );

        let user_prompt = format!(
            "已有健康瀑布流：\n{}\n\n待命名的候选新流团（共 {} 个）：\n{}\n\n请只返回 JSON：",
            if stream_lines.is_empty() {
                "暂无".to_string()
            } else {
                stream_lines.join("\n")
            },
            clusters.len(),
            cluster_blocks.join("\n\n")
        );

        let content = self.chat_completion(&system_prompt, &user_prompt, 0.1)?;
        parse_cluster_names_response(&content, clusters.len())
    }

    /// 分批为多个语义聚类簇生成简短清晰的高层瀑布流主题名（2~6 字）。
    /// 自动按每批最多 12 个簇分批调用，单批失败不影响其余批次，彻底消除单次 45s 超时雪崩。
    pub fn name_clusters_batch(
        &self,
        clusters: &[Vec<String>],
        existing_streams: &[String],
    ) -> Result<Vec<Option<String>>> {
        if clusters.is_empty() {
            return Ok(Vec::new());
        }

        const CHUNK_SIZE: usize = 12;
        if clusters.len() <= CHUNK_SIZE {
            return self.name_clusters_single_batch(clusters, existing_streams);
        }

        let mut all_names: Vec<Option<String>> = vec![None; clusters.len()];
        let mut rolling_existing: Vec<String> = existing_streams.to_vec();
        let mut any_ok = false;
        let mut last_err: Option<MoteError> = None;

        for (chunk_idx, chunk) in clusters.chunks(CHUNK_SIZE).enumerate() {
            let base = chunk_idx * CHUNK_SIZE;
            match self.name_clusters_single_batch(chunk, &rolling_existing) {
                Ok(batch_names) => {
                    any_ok = true;
                    for (offset, opt_name) in batch_names.into_iter().enumerate() {
                        if let Some(ref name) = opt_name {
                            if !rolling_existing.iter().any(|s| s == name) {
                                rolling_existing.push(name.clone());
                            }
                        }
                        if base + offset < all_names.len() {
                            all_names[base + offset] = opt_name;
                        }
                    }
                }
                Err(err) => {
                    eprintln!(
                        "[mote] LLM cluster naming chunk {} failed: {}",
                        chunk_idx, err
                    );
                    last_err = Some(err);
                }
            }
        }

        if any_ok {
            Ok(all_names)
        } else {
            Err(last_err.unwrap_or_else(|| MoteError::Llm("cluster naming failed".into())))
        }
    }

    fn name_clusters_single_batch(
        &self,
        clusters: &[Vec<String>],
        existing_streams: &[String],
    ) -> Result<Vec<Option<String>>> {
        if clusters.is_empty() {
            return Ok(Vec::new());
        }

        let mut seen_existing = BTreeSet::new();
        let clean_existing: Vec<String> = existing_streams
            .iter()
            .map(|s| s.trim().trim_start_matches('#').trim())
            .filter(|s| !s.is_empty() && !is_placeholder_topic(s))
            .filter(|s| seen_existing.insert((*s).to_string()))
            .take(64)
            .map(ToString::to_string)
            .collect();

        let mut cluster_blocks = Vec::with_capacity(clusters.len());
        for (idx, samples) in clusters.iter().enumerate() {
            let mut lines = Vec::new();
            lines.push(format!("[簇 {}]", idx));
            for sample in samples.iter().take(6) {
                let cleaned = strip_non_semantic_markup(sample);
                let excerpt = truncate_chars(cleaned.trim(), 100);
                if !excerpt.is_empty() {
                    lines.push(format!("- {}", excerpt));
                }
            }
            cluster_blocks.push(lines.join("\n"));
        }

        let system_prompt = concat!(
            "你是极简本地笔记应用 Mote 的瀑布流主题命名助手。请严格输出单个合法 JSON 对象，不要包含任何多余解释。\n",
            "任务：统筹审视所有语义聚类簇的代表笔记标题与摘要，为每个簇起 1 个简短、自然、语义互斥的高层话题名（2~6 个字，例如：产品需求、系统架构、客户交付、AI工程、读书笔记、财务理财、影视、日常）。\n",
            "硬性规则：\n",
            "1. 全局互斥、禁止近义拆簇：若多个簇本质属于同一高层话题（例如只是不同阶段或侧面），必须给它们输出**完全相同**的主题名以便系统自动合并；严禁同时输出近义词或包含关系词（例如同时出现「项目」与「实施项目」、「产品」与「产品需求」、「技术」与「技术架构」）。\n",
            "2. 拒绝空泛的容器/归属/形态泛词：不要起「项目」「实施项目」「工作」「记录」「笔记」「文档」「资料」「汇总」等空泛名称，应提炼反映内容领域的具体高层话题名。\n",
            "3. 若某个簇的语义与「已有瀑布流」中的某个主题高度一致，优先直接复用已有名称；否则起一个清晰准确的新主题名。\n",
            "4. 严禁输出「词1 · 词2」机械关键词拼接格式。\n",
            "5. 严禁输出纯数字、时间戳、日期、版本号或「无标题/未分类/其他/默认/自动聚类主题」等占位词。\n",
            "6. JSON 格式固定为：{\"names\": [\"簇0主题\", \"簇1主题\", ...]}，数组长度必须严格等于输入簇数量，按索引一一对应。"
        );

        let user_prompt = format!(
            "已有瀑布流：{}\n\n待命名聚类簇（共 {} 个）：\n{}\n\n请只返回 JSON：",
            if clean_existing.is_empty() {
                "暂无".to_string()
            } else {
                clean_existing.join("、")
            },
            clusters.len(),
            cluster_blocks.join("\n\n")
        );

        let content = self.chat_completion(system_prompt, &user_prompt, 0.2)?;
        parse_cluster_names_response(&content, clusters.len())
    }

    /// 基于检索出的 Top N 笔记及其正文节选生成带 `[1][2]` 引用角标的精炼中文综述
    pub fn ask_notes_with_bodies(
        &self,
        question: &str,
        sources: &[(&SearchHit, &str)],
    ) -> Result<String> {
        let mut context_blocks = Vec::with_capacity(sources.len());
        for (idx, (hit, body)) in sources.iter().enumerate() {
            let num = idx + 1;
            let topics = if hit.note.topics.is_empty() {
                "未归类".to_string()
            } else {
                hit.note.topics.join("、")
            };
            let excerpt = truncate_chars(body.trim(), 1200);
            context_blocks.push(format!(
                "[{}] 标题：{}\n主题：{}\n更新时间：{}\n内容：\n{}",
                num,
                hit.note.title,
                topics,
                hit.note.updated_at.format("%Y-%m-%d %H:%M"),
                excerpt
            ));
        }

        let system_prompt = concat!(
            "你是个人知识库助手 Mote。请严格依据提供的参考笔记用精炼、自然的中文回答用户问题。\n",
            "规则：\n",
            "1. 每个关键事实或观点后用 [1]、[2] 标注对应的笔记引用编号；\n",
            "2. 只依据提供的笔记作答，禁止编造笔记中不存在的事实；若笔记信息不足，请坦诚指出缺口；\n",
            "3. 结构清晰、直击要点，避免冗长客套话。"
        );

        let user_prompt = format!(
            "用户问题：{}\n\n参考笔记：\n{}\n\n请基于以上笔记给出带 [1][2] 引用的中文回答：",
            question.trim(),
            context_blocks.join("\n\n---\n\n")
        );

        self.chat_completion(system_prompt, &user_prompt, 0.3)
    }

    fn chat_completion(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f32,
    ) -> Result<String> {
        self.chat_completion_with_timeout(
            DEFAULT_READ_TIMEOUT,
            system_prompt,
            user_prompt,
            temperature,
            None,
        )
    }

    fn chat_completion_with_timeout(
        &self,
        timeout: Duration,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f32,
        max_tokens: Option<u32>,
    ) -> Result<String> {
        let endpoint = self.chat_endpoint();
        let is_anthropic = self.is_anthropic_messages();

        let payload = if is_anthropic {
            json!({
                "model": self.model,
                "max_tokens": max_tokens.unwrap_or(4096),
                "temperature": temperature,
                "system": system_prompt,
                "messages": [
                    { "role": "user", "content": user_prompt }
                ]
            })
        } else if self.is_ollama_native_chat() {
            let mut options = json!({ "temperature": temperature });
            if let Some(mt) = max_tokens {
                options["num_predict"] = json!(mt);
            }
            json!({
                "model": self.model,
                "stream": false,
                "options": options,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt }
                ]
            })
        } else {
            let mut body = json!({
                "model": self.model,
                "temperature": temperature,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt }
                ]
            });
            if let Some(mt) = max_tokens {
                body["max_tokens"] = json!(mt);
            }
            body
        };

        let resp = send_json_with_retry(
            || {
                let mut req = self
                    .agent
                    .post(&endpoint)
                    .timeout(timeout)
                    .set("Content-Type", "application/json");
                if is_anthropic {
                    req = req.set("anthropic-version", "2023-06-01");
                    if let Some(ref key) = self.api_key {
                        req = req.set("x-api-key", key);
                    }
                } else if let Some(ref key) = self.api_key {
                    req = req.set("Authorization", &format!("Bearer {}", key));
                }
                req
            },
            &payload,
            &endpoint,
            "",
        )?;

        let value: Value = resp
            .into_json()
            .map_err(|e| MoteError::Llm(format!("invalid JSON response: {}", e)))?;

        extract_chat_content(&value).ok_or_else(|| {
            MoteError::Llm(format!(
                "missing assistant message content in response: {}",
                truncate_chars(&value.to_string(), 240)
            ))
        })
    }
}

enum BatchEmbedError {
    UnsupportedBatch,
    Other(MoteError),
}

/// 远端 HTTP Embedding 客户端：支持 OpenAI `/v1/embeddings` 与 Ollama `/api/embed`、`/api/embeddings`
#[derive(Debug)]
pub struct RemoteHttpEmbedder {
    base_url: String,
    api_key: Option<String>,
    model: String,
    model_id: String,
    dims: AtomicUsize,
    agent: ureq::Agent,
    fallback: LocalLexicalEmbedder,
}

impl RemoteHttpEmbedder {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        initial_dims: usize,
    ) -> Self {
        let model_str = model.into().trim().to_string();
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(DEFAULT_CONNECT_TIMEOUT)
            .build();
        Self {
            base_url: base_url.into().trim().trim_end_matches('/').to_string(),
            api_key: api_key
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty()),
            model_id: format!("remote:{}", model_str),
            model: model_str,
            dims: AtomicUsize::new(initial_dims.max(32)),
            agent,
            fallback: LocalLexicalEmbedder::new(initial_dims.max(32)),
        }
    }

    pub fn from_config(cfg: &GlobalConfig) -> Option<Self> {
        let base_url = cfg.embedding_base_url.as_deref()?.trim();
        let model = cfg.embedding_api_model.as_deref()?.trim();
        if base_url.is_empty() || model.is_empty() {
            return None;
        }
        Some(Self::new(base_url, cfg.embedding_api_key.clone(), model, 512))
    }

    pub fn embedding_endpoint(&self) -> String {
        resolve_embedding_endpoint(&self.base_url)
    }

    /// 显式执行远端向量请求（网络或解析错误时返回 Err，便于健康检查与单元测试）
    pub fn embed_remote(&self, text: &str) -> Result<Vec<f32>> {
        let endpoint = self.embedding_endpoint();
        let input = truncate_chars(text.trim(), 6000);
        let payload = if endpoint.ends_with("/api/embeddings") {
            json!({
                "model": self.model,
                "prompt": input
            })
        } else {
            json!({
                "model": self.model,
                "input": input
            })
        };

        let resp = send_json_with_retry(
            || {
                let mut req = self
                    .agent
                    .post(&endpoint)
                    .timeout(Duration::from_secs(25))
                    .set("Content-Type", "application/json");
                if let Some(ref key) = self.api_key {
                    req = req.set("Authorization", &format!("Bearer {}", key));
                }
                req
            },
            &payload,
            &endpoint,
            "embedding ",
        )?;

        let value: Value = resp
            .into_json()
            .map_err(|e| MoteError::Llm(format!("invalid embedding JSON response: {}", e)))?;

        let mut vec = extract_embedding_vector(&value).ok_or_else(|| {
            MoteError::Llm(format!(
                "missing embedding vector in response: {}",
                truncate_chars(&value.to_string(), 240)
            ))
        })?;

        if vec.is_empty() {
            return Err(MoteError::Llm("empty embedding vector returned".to_string()));
        }

        l2_normalize(&mut vec);
        if !crate::embedder::is_valid_vector(&vec) {
            return Err(MoteError::Llm(
                "invalid or non-finite embedding vector returned".to_string(),
            ));
        }
        self.dims.store(vec.len(), Ordering::Relaxed);
        Ok(vec)
    }

    /// 批量向远端 OpenAI 兼容 `/embeddings` 或 Ollama `/api/embed` 请求向量（按 index 还原顺序并 L2 归一化）
    /// 仅当远端返回 HTTP 400 / 422（明确不支持数组 input）时返回 `BatchEmbedError::UnsupportedBatch`，
    /// 避免在 429 限流或 5xx/超时时放大成 32 倍单条轰炸。
    fn embed_remote_batch(
        &self,
        inputs: &[String],
    ) -> std::result::Result<Vec<Option<Vec<f32>>>, BatchEmbedError> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let endpoint = self.embedding_endpoint();
        if endpoint.ends_with("/api/embeddings") {
            return Err(BatchEmbedError::UnsupportedBatch);
        }

        let payload = json!({
            "model": self.model,
            "input": inputs
        });

        let mut resp_opt = None;
        for attempt in 0..MAX_HTTP_ATTEMPTS {
            let mut req = self
                .agent
                .post(&endpoint)
                .timeout(Duration::from_secs(30))
                .set("Content-Type", "application/json");
            if let Some(ref key) = self.api_key {
                req = req.set("Authorization", &format!("Bearer {}", key));
            }
            match req.send_json(payload.clone()) {
                Ok(resp) => {
                    resp_opt = Some(resp);
                    break;
                }
                Err(ureq::Error::Status(code, _)) if matches!(code, 400 | 422) => {
                    return Err(BatchEmbedError::UnsupportedBatch);
                }
                Err(ureq::Error::Status(code, r))
                    if is_retryable_status(code) && attempt + 1 < MAX_HTTP_ATTEMPTS =>
                {
                    let delay = retry_backoff(attempt, parse_retry_after(&r));
                    thread::sleep(delay);
                }
                Err(ureq::Error::Transport(_)) if attempt + 1 < MAX_HTTP_ATTEMPTS => {
                    thread::sleep(retry_backoff(attempt, None));
                }
                Err(e) => {
                    return Err(BatchEmbedError::Other(format_ureq_error(
                        "batch embedding ",
                        &endpoint,
                        e,
                    )));
                }
            }
        }
        let resp = resp_opt.ok_or_else(|| {
            BatchEmbedError::Other(MoteError::Llm("batch embedding request failed".to_string()))
        })?;

        let value: Value = resp.into_json().map_err(|e| {
            BatchEmbedError::Other(MoteError::Llm(format!(
                "invalid batch embedding JSON response: {}",
                e
            )))
        })?;

        let mut parsed = extract_embedding_vectors_batch(&value, inputs.len()).ok_or_else(|| {
            BatchEmbedError::Other(MoteError::Llm(format!(
                "missing batch embedding vectors in response: {}",
                truncate_chars(&value.to_string(), 240)
            )))
        })?;

        let mut valid_count = 0usize;
        let mut batch_dims = 0usize;
        for slot in parsed.iter_mut() {
            if let Some(vec) = slot.as_mut() {
                if vec.is_empty() {
                    *slot = None;
                    continue;
                }
                if batch_dims == 0 {
                    batch_dims = vec.len();
                } else if vec.len() != batch_dims {
                    *slot = None;
                    continue;
                }
                l2_normalize(vec);
                if crate::embedder::is_valid_vector(vec) {
                    valid_count += 1;
                } else {
                    *slot = None;
                }
            }
        }

        if batch_dims > 0 {
            self.dims.store(batch_dims, Ordering::Relaxed);
        }

        if valid_count == 0 {
            return Err(BatchEmbedError::Other(MoteError::Llm(
                "batch embedding returned zero valid vectors".to_string(),
            )));
        }
        Ok(parsed)
    }
}

impl Embedder for RemoteHttpEmbedder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dims(&self) -> usize {
        self.dims.load(Ordering::Relaxed)
    }

    fn is_dense_semantic(&self) -> bool {
        true
    }

    fn is_remote(&self) -> bool {
        true
    }

    fn embed_document(&self, text: &str) -> Vec<f32> {
        match self.embed_remote(text) {
            Ok(v) => v,
            Err(_) => {
                // 仅用于非持久化调用的兜底；索引落盘走 try_embed_document 绝不污染语义向量表
                let fallback_dims = self.dims.load(Ordering::Relaxed);
                if fallback_dims == self.fallback.dims() {
                    self.fallback.embed_document(text)
                } else {
                    LocalLexicalEmbedder::new(fallback_dims).embed_document(text)
                }
            }
        }
    }

    fn try_embed_document(&self, text: &str) -> Option<Vec<f32>> {
        if text.trim().is_empty() {
            return None;
        }
        self.embed_remote(text)
            .ok()
            .filter(|v| crate::embedder::is_valid_vector(v))
    }

    fn try_embed_query(&self, query: &str) -> Option<Vec<f32>> {
        self.try_embed_document(query)
    }

    fn try_embed_documents_batch(&self, texts: &[String]) -> Vec<Option<Vec<f32>>> {
        if texts.is_empty() {
            return Vec::new();
        }
        let mut results: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
        let endpoint = self.embedding_endpoint();

        // 旧版 Ollama /api/embeddings 不支持数组 input，逐条调用
        if endpoint.ends_with("/api/embeddings") {
            for (idx, text) in texts.iter().enumerate() {
                if !text.trim().is_empty() {
                    results[idx] = self.try_embed_document(text);
                }
            }
            return results;
        }

        let valid: Vec<(usize, String)> = texts
            .iter()
            .enumerate()
            .filter_map(|(idx, t)| {
                let trimmed = t.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some((idx, truncate_chars(trimmed, 6000)))
                }
            })
            .collect();

        if valid.is_empty() {
            return results;
        }

        const REMOTE_BATCH_LIMIT: usize = 32;
        let chunks: Vec<&[(usize, String)]> = valid.chunks(REMOTE_BATCH_LIMIT).collect();

        let process_chunk = |chunk: &[(usize, String)]| -> Vec<(usize, Option<Vec<f32>>)> {
            let batch_inputs: Vec<String> = chunk.iter().map(|(_, s)| s.clone()).collect();
            match self.embed_remote_batch(&batch_inputs) {
                Ok(batch_vecs) => chunk
                    .iter()
                    .zip(batch_vecs.into_iter())
                    .map(|((orig_idx, _), vec_opt)| (*orig_idx, vec_opt))
                    .collect(),
                Err(BatchEmbedError::UnsupportedBatch) => {
                    // 仅当远端明确返回 400/422 不支持数组 input 时，优雅降级逐条调用
                    chunk
                        .iter()
                        .map(|(orig_idx, _)| (*orig_idx, self.try_embed_document(&texts[*orig_idx])))
                        .collect()
                }
                Err(BatchEmbedError::Other(err)) => {
                    // 429 限流或 5xx/超时已在批请求内完成退避重试，不再放大成 32 次单条请求轰炸远端
                    eprintln!("[mote-core] remote batch embedding failed: {}", err);
                    chunk.iter().map(|(orig_idx, _)| (*orig_idx, None)).collect()
                }
            }
        };

        if chunks.len() <= 1 {
            if let Some(chunk) = chunks.first() {
                for (orig_idx, vec_opt) in process_chunk(chunk) {
                    results[orig_idx] = vec_opt;
                }
            }
            return results;
        }

        let worker_count = chunks.len().min(REMOTE_EMBED_CONCURRENCY);
        let next_chunk = AtomicUsize::new(0);
        let chunk_outputs: Vec<std::sync::Mutex<Vec<(usize, Option<Vec<f32>>)>>> = (0..chunks.len())
            .map(|_| std::sync::Mutex::new(Vec::new()))
            .collect();

        thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(|| loop {
                    let c_idx = next_chunk.fetch_add(1, Ordering::Relaxed);
                    if c_idx >= chunks.len() {
                        break;
                    }
                    let out = process_chunk(chunks[c_idx]);
                    if let Ok(mut slot) = chunk_outputs[c_idx].lock() {
                        *slot = out;
                    }
                });
            }
        });

        for slot in chunk_outputs {
            if let Ok(pairs) = slot.into_inner() {
                for (orig_idx, vec_opt) in pairs {
                    results[orig_idx] = vec_opt;
                }
            }
        }

        results
    }
}

fn is_anthropic_url(base_url: &str) -> bool {
    let lower = base_url.trim().trim_end_matches('/').to_lowercase();
    lower.contains("api.anthropic.com") || lower.ends_with("/messages")
}

pub fn resolve_chat_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if is_anthropic_url(trimmed) {
        if trimmed.ends_with("/messages") {
            return trimmed.to_string();
        }
        if ends_with_api_version(trimmed) {
            return format!("{}/messages", trimmed);
        }
        return format!("{}/v1/messages", trimmed);
    }
    if trimmed.ends_with("/chat/completions") || trimmed.ends_with("/api/chat") {
        trimmed.to_string()
    } else if trimmed.ends_with("/api") {
        format!("{}/chat", trimmed)
    } else if ends_with_api_version(trimmed) {
        format!("{}/chat/completions", trimmed)
    } else {
        format!("{}/v1/chat/completions", trimmed)
    }
}

pub fn resolve_models_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/chat/completions") {
        return format!("{}/models", prefix);
    }
    if let Some(prefix) = trimmed.strip_suffix("/messages") {
        return format!("{}/models", prefix);
    }
    if trimmed.ends_with("/api/chat") {
        return trimmed.replacen("/api/chat", "/api/tags", 1);
    }
    if trimmed.ends_with("/api") {
        return format!("{}/tags", trimmed);
    }
    if trimmed.ends_with("/models") || trimmed.ends_with("/tags") {
        return trimmed.to_string();
    }
    if ends_with_api_version(trimmed) {
        format!("{}/models", trimmed)
    } else {
        format!("{}/v1/models", trimmed)
    }
}

pub fn resolve_embedding_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/embeddings") || trimmed.ends_with("/api/embed") {
        trimmed.to_string()
    } else if trimmed.ends_with("/api") {
        format!("{}/embed", trimmed)
    } else if ends_with_api_version(trimmed) {
        format!("{}/embeddings", trimmed)
    } else {
        format!("{}/v1/embeddings", trimmed)
    }
}

fn ends_with_api_version(url: &str) -> bool {
    url.ends_with("/v1")
        || url.ends_with("/v1beta")
        || url.ends_with("/v1beta/openai")
        || url.ends_with("/openai")
        || url.ends_with("/v2")
        || url.ends_with("/v3")
        || url.ends_with("/v4")
        || url.ends_with("/compatible-mode/v1")
}

fn extract_model_ids(value: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    // OpenAI / Anthropic / SiliconFlow / OpenRouter: { data: [{ id: "..." }] }
    if let Some(arr) = value.get("data").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                let clean = id.trim();
                if !clean.is_empty() && seen.insert(clean.to_string()) {
                    ids.push(clean.to_string());
                }
            }
        }
    }
    // Ollama /api/tags: { models: [{ name: "..." }] }
    if let Some(arr) = value.get("models").and_then(|v| v.as_array()) {
        for item in arr {
            let candidate = item
                .get("name")
                .or_else(|| item.get("id"))
                .and_then(|v| v.as_str());
            if let Some(id) = candidate {
                let clean = id.trim();
                if !clean.is_empty() && seen.insert(clean.to_string()) {
                    ids.push(clean.to_string());
                }
            }
        }
    }
    ids
}

fn extract_chat_content(value: &Value) -> Option<String> {
    extract_chat_content_raw(value).map(|s| s.trim().to_string())
}

/// 提取完整非流式响应正文（保留原始内容，用于流式回退与普通补全共用）
fn extract_chat_content_raw(value: &Value) -> Option<String> {
    // OpenAI 兼容格式: choices[0].message.content
    if let Some(content) = value
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
    {
        return Some(content.to_string());
    }
    // Anthropic Messages 原生格式: content: [{ type: "text", text: "..." }]
    if let Some(arr) = value.get("content").and_then(|v| v.as_array()) {
        let texts: Vec<&str> = arr
            .iter()
            .filter_map(|block| {
                if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                    block.get("text").and_then(|t| t.as_str())
                } else {
                    None
                }
            })
            .collect();
        if !texts.is_empty() {
            return Some(texts.join("\n"));
        }
    }
    // Ollama /api/chat 原生格式: message.content
    if let Some(content) = value.pointer("/message/content").and_then(|v| v.as_str()) {
        return Some(content.to_string());
    }
    // Ollama /api/generate 兜底
    if let Some(content) = value.get("response").and_then(|v| v.as_str()) {
        return Some(content.to_string());
    }
    None
}

fn build_chat_payload(
    model: &str,
    protocol: StreamProtocol,
    messages: &[ChatMessage],
    temperature: f32,
    max_tokens: Option<u32>,
    stream: bool,
) -> Value {
    match protocol {
        StreamProtocol::Anthropic => {
            let mut system_parts = Vec::new();
            let mut convo = Vec::new();
            for msg in messages {
                if msg.role.eq_ignore_ascii_case("system") {
                    if !msg.content.trim().is_empty() {
                        system_parts.push(msg.content.as_str());
                    }
                } else {
                    convo.push(json!({
                        "role": msg.role,
                        "content": msg.content
                    }));
                }
            }
            if convo.is_empty() {
                convo.push(json!({
                    "role": "user",
                    "content": system_parts.join("\n\n")
                }));
                system_parts.clear();
            }
            let mut body = json!({
                "model": model,
                "max_tokens": max_tokens.unwrap_or(4096),
                "temperature": temperature,
                "stream": stream,
                "messages": convo
            });
            if !system_parts.is_empty() {
                body["system"] = json!(system_parts.join("\n\n"));
            }
            body
        }
        StreamProtocol::Ollama => {
            let mut options = json!({ "temperature": temperature });
            if let Some(mt) = max_tokens {
                options["num_predict"] = json!(mt);
            }
            let msgs: Vec<Value> = messages
                .iter()
                .map(|m| json!({ "role": m.role, "content": m.content }))
                .collect();
            json!({
                "model": model,
                "stream": stream,
                "options": options,
                "messages": msgs
            })
        }
        StreamProtocol::OpenAi => {
            let msgs: Vec<Value> = messages
                .iter()
                .map(|m| json!({ "role": m.role, "content": m.content }))
                .collect();
            let mut body = json!({
                "model": model,
                "temperature": temperature,
                "stream": stream,
                "messages": msgs
            });
            if let Some(mt) = max_tokens {
                body["max_tokens"] = json!(mt);
            }
            body
        }
    }
}

/// 从单条流式事件 JSON 中提取文本增量（严格保留前导/尾随空格与换行）
fn extract_stream_delta<'a>(value: &'a Value, sse_event: Option<&str>) -> Option<&'a str> {
    // 1. OpenAI SSE: choices[0].delta.content
    if let Some(delta) = value
        .pointer("/choices/0/delta/content")
        .and_then(|v| v.as_str())
    {
        return Some(delta);
    }

    // 2. Anthropic SSE: type == "content_block_delta" (或 event: content_block_delta) -> delta.text
    let is_anthropic_delta =
        value.get("type").and_then(|v| v.as_str()) == Some("content_block_delta")
            || sse_event == Some("content_block_delta");
    if is_anthropic_delta {
        if let Some(text) = value.pointer("/delta/text").and_then(|v| v.as_str()) {
            return Some(text);
        }
    }

    // 3. Ollama NDJSON: message.content 或 response
    if let Some(content) = value.pointer("/message/content").and_then(|v| v.as_str()) {
        return Some(content);
    }
    if let Some(resp) = value.get("response").and_then(|v| v.as_str()) {
        return Some(resp);
    }

    None
}

fn extract_stream_error(value: &Value) -> Option<String> {
    if value.get("type").and_then(|v| v.as_str()) == Some("error") {
        let msg = value
            .pointer("/error/message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| truncate_chars(&value.to_string(), 240));
        return Some(msg);
    }
    if let Some(err) = value.get("error") {
        if !err.is_null() {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .or_else(|| err.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| truncate_chars(&err.to_string(), 240));
            return Some(msg);
        }
    }
    None
}

/// 统一读取流式响应并在网关返回非流式 JSON 时自动回退
#[cfg_attr(not(test), allow(dead_code))]
fn read_stream_or_fallback<R: BufRead>(
    reader: R,
    content_type: &str,
    protocol: StreamProtocol,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    read_stream_or_fallback_with_limits(
        reader,
        content_type,
        protocol,
        None,
        MAX_LLM_RESPONSE_BYTES,
        on_delta,
    )
}

fn read_stream_or_fallback_with_limits<R: BufRead>(
    reader: R,
    content_type: &str,
    protocol: StreamProtocol,
    deadline: Option<Instant>,
    max_bytes: usize,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let ct = content_type.to_lowercase();
    let looks_like_non_stream_json = ct.contains("application/json")
        && !ct.contains("ndjson")
        && !ct.contains("event-stream")
        && protocol != StreamProtocol::Ollama;

    if looks_like_non_stream_json {
        let mut raw = String::new();
        reader
            .take((max_bytes as u64).saturating_add(1))
            .read_to_string(&mut raw)
            .map_err(|e| MoteError::Llm(format!("failed reading LLM response: {}", e)))?;
        if raw.len() > max_bytes {
            return Err(MoteError::Llm(format!(
                "LLM response exceeded max size limit ({} bytes)",
                max_bytes
            )));
        }
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(err_msg) = extract_stream_error(&val) {
                return Err(MoteError::Llm(err_msg));
            }
            if let Some(content) = extract_chat_content_raw(&val) {
                if !content.is_empty() {
                    on_delta(&content);
                }
                return Ok(content);
            }
        }
        // 部分不规范中转网关标注 application/json 但实际发送 SSE / NDJSON，继续交给流式解析器兜底
        return parse_stream_lines_with_limits(
            std::io::Cursor::new(raw.into_bytes()),
            protocol,
            deadline,
            max_bytes,
            on_delta,
        );
    }

    parse_stream_lines_with_limits(reader, protocol, deadline, max_bytes, on_delta)
}

fn parse_stream_lines_with_limits<R: BufRead>(
    mut reader: R,
    protocol: StreamProtocol,
    deadline: Option<Instant>,
    max_bytes: usize,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let mut full_text = String::new();
    let mut received_any_delta = false;
    let mut saw_stream_framing = false;
    let mut current_event: Option<String> = None;
    let mut non_stream_buf = String::new();
    let mut line_buf = String::new();
    let mut total_bytes_read = 0usize;

    loop {
        if let Some(dl) = deadline {
            if Instant::now() >= dl {
                return Err(MoteError::Llm(
                    "LLM streaming response exceeded total timeout".to_string(),
                ));
            }
        }
        line_buf.clear();
        let n = reader
            .read_line(&mut line_buf)
            .map_err(|e| MoteError::Llm(format!("stream read error: {}", e)))?;
        if n == 0 {
            break;
        }
        total_bytes_read = total_bytes_read.saturating_add(n);
        if total_bytes_read > max_bytes {
            return Err(MoteError::Llm(format!(
                "LLM streaming response exceeded max size limit ({} bytes)",
                max_bytes
            )));
        }

        let line = line_buf.trim_end_matches(&['\r', '\n'][..]);
        let trimmed = line.trim();

        // SSE 事件分隔空行
        if trimmed.is_empty() {
            current_event = None;
            continue;
        }

        // SSE 注释与元字段
        if trimmed.starts_with(':') || trimmed.starts_with("id:") || trimmed.starts_with("retry:") {
            saw_stream_framing = true;
            continue;
        }

        if let Some(ev) = trimmed.strip_prefix("event:") {
            saw_stream_framing = true;
            current_event = Some(ev.trim().to_string());
            continue;
        }

        if let Some(after_data) = line.strip_prefix("data:") {
            saw_stream_framing = true;
            let payload = after_data.strip_prefix(' ').unwrap_or(after_data);
            let payload_trimmed = payload.trim();
            if payload_trimmed.is_empty() {
                continue;
            }
            if payload_trimmed == "[DONE]" {
                break;
            }
            if let Ok(val) = serde_json::from_str::<Value>(payload_trimmed) {
                if let Some(err_msg) = extract_stream_error(&val) {
                    return Err(MoteError::Llm(err_msg));
                }
                if let Some(delta) = extract_stream_delta(&val, current_event.as_deref()) {
                    if !delta.is_empty() {
                        received_any_delta = true;
                        full_text.push_str(delta);
                        on_delta(delta);
                    }
                } else if !received_any_delta {
                    // 某些代理会在单条 SSE data 中直接返回完整 message.content
                    if let Some(content) = extract_chat_content_raw(&val) {
                        if !content.is_empty() {
                            received_any_delta = true;
                            full_text.push_str(&content);
                            on_delta(&content);
                        }
                    }
                }
                if val.get("type").and_then(|v| v.as_str()) == Some("message_stop") {
                    break;
                }
            }
            continue;
        }

        // 非 SSE 帧行：仅当未在累积多行 JSON 时，才尝试作为单行 NDJSON 或单行非流式 JSON 解析
        if non_stream_buf.is_empty() && trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(err_msg) = extract_stream_error(&val) {
                    return Err(MoteError::Llm(err_msg));
                }
                if protocol == StreamProtocol::Ollama {
                    saw_stream_framing = true;
                    if let Some(delta) = extract_stream_delta(&val, None) {
                        if !delta.is_empty() {
                            received_any_delta = true;
                            full_text.push_str(delta);
                            on_delta(delta);
                        }
                    }
                    if val.get("done").and_then(|v| v.as_bool()) == Some(true) {
                        break;
                    }
                    continue;
                }

                // 非 Ollama：优先按流式 chunk 提取，其次按非流式完整响应回退
                if let Some(delta) = extract_stream_delta(&val, None) {
                    saw_stream_framing = true;
                    if !delta.is_empty() {
                        received_any_delta = true;
                        full_text.push_str(delta);
                        on_delta(delta);
                    }
                    continue;
                }
                if !received_any_delta {
                    if let Some(content) = extract_chat_content_raw(&val) {
                        if !content.is_empty() {
                            received_any_delta = true;
                            full_text.push_str(&content);
                            on_delta(&content);
                        }
                        break;
                    }
                }
                continue;
            }
        }

        // 累积潜在的多行 pretty-printed 非流式 JSON
        if !saw_stream_framing && !received_any_delta {
            non_stream_buf.push_str(line);
            non_stream_buf.push('\n');
        }
    }

    // 兜底：处理多行 pretty-printed 非流式 JSON 响应
    if !received_any_delta && !non_stream_buf.trim().is_empty() {
        if let Ok(val) = serde_json::from_str::<Value>(non_stream_buf.trim()) {
            if let Some(err_msg) = extract_stream_error(&val) {
                return Err(MoteError::Llm(err_msg));
            }
            if let Some(content) = extract_chat_content_raw(&val) {
                if !content.is_empty() {
                    received_any_delta = true;
                    full_text.push_str(&content);
                    on_delta(&content);
                }
            }
        }
    }

    if !received_any_delta && full_text.is_empty() {
        return Err(MoteError::Llm(
            "empty streaming response from LLM".to_string(),
        ));
    }

    Ok(full_text)
}

fn extract_embedding_vector(value: &Value) -> Option<Vec<f32>> {
    // OpenAI /v1/embeddings: { data: [{ embedding: [...] }] }
    if let Some(arr) = value
        .pointer("/data/0/embedding")
        .and_then(|v| v.as_array())
    {
        return parse_f32_array(arr);
    }
    // Ollama /api/embed: { embeddings: [[...]] }
    if let Some(arr) = value.pointer("/embeddings/0").and_then(|v| v.as_array()) {
        return parse_f32_array(arr);
    }
    // Ollama /api/embeddings: { embedding: [...] }
    if let Some(arr) = value.get("embedding").and_then(|v| v.as_array()) {
        return parse_f32_array(arr);
    }
    None
}

fn extract_embedding_vectors_batch(value: &Value, expected: usize) -> Option<Vec<Option<Vec<f32>>>> {
    let mut out: Vec<Option<Vec<f32>>> = vec![None; expected];

    // OpenAI /v1/embeddings: { data: [{ index: 0, embedding: [...] }, ...] }
    if let Some(data) = value.get("data").and_then(|v| v.as_array()) {
        let mut any = false;
        for (pos, item) in data.iter().enumerate() {
            let idx = item
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(pos);
            if idx < expected {
                if let Some(arr) = item.get("embedding").and_then(|v| v.as_array()) {
                    if let Some(vec) = parse_f32_array(arr) {
                        out[idx] = Some(vec);
                        any = true;
                    }
                }
            }
        }
        return if any { Some(out) } else { None };
    }

    // Ollama /api/embed: { embeddings: [[...], [...]] }
    if let Some(embs) = value.get("embeddings").and_then(|v| v.as_array()) {
        let mut any = false;
        for (idx, item) in embs.iter().enumerate().take(expected) {
            if let Some(arr) = item.as_array() {
                if let Some(vec) = parse_f32_array(arr) {
                    out[idx] = Some(vec);
                    any = true;
                }
            }
        }
        return if any { Some(out) } else { None };
    }

    None
}

fn parse_f32_array(arr: &[Value]) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        let num = v.as_f64()?;
        let f = num as f32;
        if !f.is_finite() {
            return None;
        }
        out.push(f);
    }
    Some(out)
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_organize_suggestion(raw: &str) -> Result<AiOrganizeSuggestion> {
    parse_organize_suggestion_with_allowed(raw, &HashSet::new())
}

fn parse_organize_suggestion_with_allowed(
    raw: &str,
    allowed_streams: &HashSet<String>,
) -> Result<AiOrganizeSuggestion> {
    let cleaned = strip_think_blocks(raw);
    let json_slice = extract_json_object_matching(&cleaned, |val| {
        val.as_object().is_some_and(|obj| {
            obj.contains_key("title")
                || obj.contains_key("summary")
                || obj.contains_key("topics")
                || obj.contains_key("tags")
        })
    })
    .ok_or_else(|| {
        MoteError::Llm(format!(
            "LLM did not return a valid organize JSON object: {}",
            truncate_chars(raw, 200)
        ))
    })?;
    let mut suggestion: AiOrganizeSuggestion = serde_json::from_str(json_slice)
        .map_err(|e| MoteError::Llm(format!("failed to parse organize JSON: {}", e)))?;

    suggestion.title = suggestion
        .title
        .map(|s| truncate_chars(s.trim(), 48))
        .filter(|s| !s.is_empty());
    suggestion.summary = suggestion
        .summary
        .map(|s| truncate_chars(s.trim(), 120))
        .filter(|s| !s.is_empty());

    // 先完整清洗并拦截占位词、泛词与含 `·` 拼接名，再由调用方完成禁止流/新建权限过滤并截断为单流 1 个
    let mut clean_topics = Vec::new();
    let mut seen_topics = BTreeSet::new();
    for t in suggestion.topics {
        let trimmed = t.trim().trim_start_matches('#').trim();
        let is_allowed = allowed_streams.contains(trimmed);
        if !trimmed.is_empty()
            && !is_placeholder_topic(trimmed)
            && (is_allowed
                || (!is_generic_topic_name(trimmed) && !is_offline_compound_topic_name(trimmed)))
            && seen_topics.insert(trimmed.to_string())
        {
            clean_topics.push(trimmed.to_string());
        }
    }
    suggestion.topics = clean_topics;

    let mut clean_tags = Vec::new();
    let mut seen_tags = BTreeSet::new();
    for t in suggestion.tags {
        let trimmed = t.trim().trim_start_matches('#').trim();
        if !trimmed.is_empty() && seen_tags.insert(trimmed.to_string()) {
            clean_tags.push(trimmed.to_string());
        }
        if clean_tags.len() >= 5 {
            break;
        }
    }
    suggestion.tags = clean_tags;

    Ok(suggestion)
}

#[derive(Debug, Deserialize)]
struct RawAuditDecisionItem {
    id: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    topics: Vec<String>,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Deserialize)]
struct RawAuditDecisionsEnvelope {
    #[serde(default)]
    decisions: Vec<RawAuditDecisionItem>,
}

fn parse_audit_decisions_response(
    raw: &str,
    allowed_streams: &HashSet<String>,
) -> Result<Vec<AuditLlmDecision>> {
    let cleaned = strip_think_blocks(raw);
    let json_slice = extract_json_object_matching(&cleaned, |val| {
        val.get("decisions").and_then(|v| v.as_array()).is_some()
    })
    .ok_or_else(|| {
        MoteError::Llm(format!(
            "LLM audit review did not return a JSON object with `decisions`: {}",
            truncate_chars(raw, 200)
        ))
    })?;
    let envelope: RawAuditDecisionsEnvelope = serde_json::from_str(json_slice)
        .map_err(|e| MoteError::Llm(format!("failed to parse audit decisions JSON: {}", e)))?;

    let mut out = Vec::with_capacity(envelope.decisions.len());
    for item in envelope.decisions {
        let id = item.id.trim().to_string();
        if id.is_empty() {
            continue;
        }
        let action_lc = item.action.trim().to_lowercase();
        let keep_original = action_lc == "keep" || action_lc == "stay";
        let mut clean_topics = Vec::new();
        let mut seen = BTreeSet::new();
        for t in item.topics {
            let trimmed = t.trim().trim_start_matches('#').trim();
            let is_allowed = allowed_streams.contains(trimmed);
            if !trimmed.is_empty()
                && !is_placeholder_topic(trimmed)
                && (is_allowed
                    || (!is_generic_topic_name(trimmed)
                        && !is_offline_compound_topic_name(trimmed)))
                && seen.insert(trimmed.to_string())
            {
                clean_topics.push(trimmed.to_string());
            }
        }
        out.push(AuditLlmDecision {
            note_id: id,
            keep_original,
            topics: clean_topics,
            reason: truncate_chars(item.reason.trim(), 48),
        });
    }
    Ok(out)
}

/// 剥离推理模型（DeepSeek-R1 / QwQ 等）输出中的 `<think>...</think>` 思考链，
/// 避免思考过程中出现的示例 JSON 对象误截正文最终 JSON 结果。
fn strip_think_blocks(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let lower = raw.to_ascii_lowercase();
    let mut cursor = 0usize;
    while cursor < raw.len() {
        if let Some(rel_start) = lower[cursor..].find("<think>") {
            let abs_start = cursor + rel_start;
            out.push_str(&raw[cursor..abs_start]);
            let after_open = abs_start + "<think>".len();
            if let Some(rel_end) = lower[after_open..].find("</think>") {
                cursor = after_open + rel_end + "</think>".len();
            } else {
                // 未闭合的 <think> 块：忽略至末尾（若前面为空则后续回退原串）
                break;
            }
        } else {
            out.push_str(&raw[cursor..]);
            break;
        }
    }
    if out.trim().is_empty() {
        raw.to_string()
    } else {
        out
    }
}

/// 字符串感知 + Schema 感知的平衡花括号 JSON 对象提取器：
/// 跳过思考链与前后解释文本中的零散 `{foo}` 或无关示例 `{}`，优先返回满足目标 schema `predicate` 的合法 JSON 对象。
fn extract_json_object_matching<F>(raw: &str, predicate: F) -> Option<&str>
where
    F: Fn(&Value) -> bool,
{
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut first_valid: Option<&str> = None;
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }

        let start = i;
        let mut depth = 0usize;
        let mut in_string = false;
        let mut escaped = false;
        let mut j = i;
        let mut found_end = None;

        while j < len {
            let b = bytes[j];
            if in_string {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_string = false;
                }
            } else {
                match b {
                    b'"' => in_string = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            found_end = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }

        if let Some(end) = found_end {
            let candidate = &raw[start..=end];
            if let Ok(val) = serde_json::from_str::<Value>(candidate) {
                if predicate(&val) {
                    return Some(candidate);
                }
                if first_valid.is_none() {
                    first_valid = Some(candidate);
                }
                i = end + 1;
            } else {
                i = start + 1;
            }
        } else {
            i = start + 1;
        }
    }

    first_valid
}

fn sanitize_cluster_topic_name(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches('#')
        .trim_matches(|c| matches!(c, '"' | '\'' | '「' | '」' | '《' | '》'))
        .trim();
    if trimmed.is_empty()
        || trimmed == "自动聚类主题"
        || is_placeholder_topic(trimmed)
        || is_offline_compound_topic_name(trimmed)
    {
        return None;
    }
    Some(truncate_chars(trimmed, 16))
}

fn parse_cluster_names_response(raw: &str, expected_len: usize) -> Result<Vec<Option<String>>> {
    let cleaned = strip_think_blocks(raw);
    let json_slice = extract_json_object_matching(&cleaned, |val| {
        val.get("names").and_then(|v| v.as_array()).is_some()
            || val
                .as_object()
                .is_some_and(|m| m.keys().any(|k| k.trim().parse::<usize>().is_ok()))
    })
    .ok_or_else(|| {
        MoteError::Llm(format!(
            "LLM did not return a JSON object for cluster names: {}",
            truncate_chars(raw, 200)
        ))
    })?;
    let parsed: Value = serde_json::from_str(json_slice)
        .map_err(|e| MoteError::Llm(format!("failed to parse cluster names JSON: {}", e)))?;

    let mut out = vec![None; expected_len];
    if let Some(arr) = parsed.get("names").and_then(|v| v.as_array()) {
        for (idx, val) in arr.iter().take(expected_len).enumerate() {
            if let Some(s) = val.as_str() {
                out[idx] = sanitize_cluster_topic_name(s);
            }
        }
        return Ok(out);
    }

    if let Some(obj) = parsed.as_object() {
        let mut matched_any = false;
        for (k, val) in obj {
            if let Ok(idx) = k.trim().parse::<usize>() {
                if idx < expected_len {
                    matched_any = true;
                    if let Some(s) = val.as_str() {
                        out[idx] = sanitize_cluster_topic_name(s);
                    }
                }
            }
        }
        if matched_any {
            return Ok(out);
        }
    }

    Err(MoteError::Llm(format!(
        "cluster names JSON missing `names` array: {}",
        truncate_chars(json_slice, 200)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::thread;

    use chrono::Local;

    use crate::model::{MatchKind, NoteMeta, NoteSummary, TitleSource};

    fn loopback_allowed() -> bool {
        let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
            return false;
        };
        let Ok(addr) = listener.local_addr() else {
            return false;
        };
        TcpStream::connect(addr).is_ok()
    }

    fn spawn_mock_http_server(response_body: String) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_body.len(),
                    response_body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let mut drain = [0u8; 256];
                while let Ok(n) = stream.read(&mut drain) {
                    if n == 0 {
                        break;
                    }
                }
            }
        });
        format!("http://{}", addr)
    }

    #[test]
    fn resolves_openai_and_ollama_endpoints() {
        assert_eq!(
            resolve_chat_endpoint("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_chat_endpoint("http://localhost:11434"),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(
            resolve_chat_endpoint("http://localhost:11434/api"),
            "http://localhost:11434/api/chat"
        );
        assert_eq!(
            resolve_embedding_endpoint("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/embeddings"
        );
        assert_eq!(
            resolve_embedding_endpoint("http://localhost:11434/api"),
            "http://localhost:11434/api/embed"
        );
        // 常见云端预设端点：Gemini / 智谱 / 豆包 / 通义千问 / Anthropic
        assert_eq!(
            resolve_chat_endpoint("https://generativelanguage.googleapis.com/v1beta/openai"),
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
        );
        assert_eq!(
            resolve_chat_endpoint("https://open.bigmodel.cn/api/paas/v4"),
            "https://open.bigmodel.cn/api/paas/v4/chat/completions"
        );
        assert_eq!(
            resolve_chat_endpoint("https://ark.cn-beijing.volces.com/api/v3"),
            "https://ark.cn-beijing.volces.com/api/v3/chat/completions"
        );
        assert_eq!(
            resolve_chat_endpoint("https://dashscope.aliyuncs.com/compatible-mode/v1"),
            "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions"
        );
        assert_eq!(
            resolve_chat_endpoint("https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_models_endpoint("https://api.deepseek.com/v1"),
            "https://api.deepseek.com/v1/models"
        );
        assert_eq!(
            resolve_models_endpoint("http://127.0.0.1:11434/api"),
            "http://127.0.0.1:11434/api/tags"
        );
    }

    #[test]
    fn parses_anthropic_chat_and_model_lists_offline() {
        let anthropic_resp = json!({
            "content": [{ "type": "text", "text": "OK" }]
        });
        assert_eq!(extract_chat_content(&anthropic_resp).as_deref(), Some("OK"));

        let placeholder_filtered = parse_organize_suggestion(
            r#"{"title":"《中国合伙人》观影感受","summary":"电影很不错。","topics":["无标题","影视","image"],"tags":["电影"]}"#,
        )
        .unwrap();
        assert_eq!(placeholder_filtered.topics, vec!["影视"]);

        let openai_models = json!({
            "data": [{ "id": "deepseek-chat" }, { "id": "deepseek-reasoner" }]
        });
        assert_eq!(
            extract_model_ids(&openai_models),
            vec!["deepseek-chat", "deepseek-reasoner"]
        );

        let ollama_tags = json!({
            "models": [{ "name": "qwen2.5:7b" }, { "name": "deepseek-r1:8b" }]
        });
        assert_eq!(
            extract_model_ids(&ollama_tags),
            vec!["qwen2.5:7b", "deepseek-r1:8b"]
        );
    }

    #[test]
    fn parses_openai_ollama_chat_and_embedding_payloads_offline() {
        let openai_chat = json!({
            "choices": [{
                "message": {
                    "content": "```json\n{\"title\":\"Redis 缓存架构笔记\",\"summary\":\"记录缓存穿透与过期策略设计。\",\"topics\":[\"系统架构\",\"缓存优化\",\"性能调优\",\"多余主题\"],\"tags\":[\"#Redis\",\"缓存\",\"架构\",\"高并发\",\"过期\",\"多余标签\"]}\n```"
                }
            }]
        });
        let content = extract_chat_content(&openai_chat).unwrap();
        let suggestion = parse_organize_suggestion(&content).unwrap();
        assert_eq!(suggestion.title.as_deref(), Some("Redis 缓存架构笔记"));
        assert!(suggestion.topics.contains(&"系统架构".to_string()));
        assert_eq!(
            suggestion.tags,
            vec!["Redis", "缓存", "架构", "高并发", "过期"]
        );

        let ollama_chat = json!({
            "message": { "content": "结论来自笔记 [1]。" }
        });
        assert_eq!(
            extract_chat_content(&ollama_chat).as_deref(),
            Some("结论来自笔记 [1]。")
        );

        let openai_emb = json!({ "data": [{ "embedding": [3.0, 4.0] }] });
        assert_eq!(extract_embedding_vector(&openai_emb), Some(vec![3.0, 4.0]));

        let ollama_emb_new = json!({ "embeddings": [[0.0, 3.0, 4.0]] });
        assert_eq!(
            extract_embedding_vector(&ollama_emb_new),
            Some(vec![0.0, 3.0, 4.0])
        );

        let ollama_emb_legacy = json!({ "embedding": [1.0, 2.0] });
        assert_eq!(
            extract_embedding_vector(&ollama_emb_legacy),
            Some(vec![1.0, 2.0])
        );
    }

    #[test]
    fn llm_organize_note_parses_fenced_json_response() {
        if !loopback_allowed() {
            return;
        }
        let mock_resp = json!({
            "choices": [{
                "message": {
                    "content": "```json\n{\"title\":\"Redis 缓存架构笔记\",\"summary\":\"记录缓存穿透与过期策略设计。\",\"topics\":[\"系统架构\",\"缓存优化\",\"高并发\",\"多余主题\"],\"tags\":[\"#Redis\",\"缓存\",\"架构\"]}\n```"
                }
            }]
        })
        .to_string();
        let base_url = spawn_mock_http_server(mock_resp);

        let client =
            LlmClient::new(format!("{}/v1", base_url), Some("test-key".into()), "gpt-4o-mini");
        let now = Local::now();
        let note = Note {
            meta: NoteMeta {
                id: "20261216-120000-abcd".into(),
                title: "未整理".into(),
                title_source: TitleSource::Auto,
                created_at: now,
                updated_at: now,
                deleted_at: None,
                version: 1,
                topics: vec![],
                topics_locked: false,
                topic_sources: std::collections::BTreeMap::new(),
                note_kind: crate::model::NoteKind::Note,
                tags: vec![],
                summary: String::new(),
                has_image: false,
                has_code: false,
                has_todo: false,
                has_link: false,
                has_audio: false,
                recordings: vec![],
            },
            body: "讨论 Redis 缓存穿透与过期策略".into(),
            path: PathBuf::from("/tmp/note.md"),
        };
        let candidates = vec![CandidateStreamContext {
            name: "系统架构".into(),
            note_count: 5,
            pinned: false,
            sample_titles: Vec::new(),
            description: None,
        }];

        let suggestion = client
            .organize_note_with_recalled_context(
                &note,
                "",
                &candidates,
                &[],
                &[],
                &ClassificationPromptPolicy::default(),
                &[],
            )
            .unwrap();
        assert_eq!(suggestion.title.as_deref(), Some("Redis 缓存架构笔记"));
        // 单流极简原则：严格截断为 1 个最核心主瀑布流
        assert_eq!(suggestion.topics, vec!["系统架构"]);
        assert_eq!(suggestion.tags, vec!["Redis", "缓存", "架构"]);
    }

    #[test]
    fn llm_ask_notes_returns_cited_summary() {
        if !loopback_allowed() {
            return;
        }
        let mock_resp = json!({
            "choices": [{
                "message": {
                    "content": "根据记录，Mote 采用 SQLite FTS5 与 jieba 分词实现本地检索 [1]。"
                }
            }]
        })
        .to_string();
        let base_url = spawn_mock_http_server(mock_resp);
        let client = LlmClient::new(base_url, None, "qwen2.5:7b");

        let now = Local::now();
        let hit = SearchHit {
            note: NoteSummary {
                id: "20261216-120000-aaaa".into(),
                title: "搜索架构".into(),
                title_source: TitleSource::User,
                summary: "SQLite FTS5 方案".into(),
                created_at: now,
                updated_at: now,
                deleted_at: None,
                version: 1,
                topics: vec!["架构".into()],
                topics_locked: false,
                note_kind: crate::model::NoteKind::Note,
                tags: vec!["FTS5".into()],
                has_image: false,
                has_code: false,
                has_todo: false,
                has_link: false,
                has_audio: false,
                recording_count: 0,
            },
            snippet: "采用 **SQLite** FTS5 + jieba 分词".into(),
            match_line: Some(1),
            score: 1.0,
            match_kind: MatchKind::Hybrid,
            soft_matched: false,
        };

        let body_text = hit.snippet.clone();
        let answer = client
            .ask_notes_with_bodies("Mote 怎么实现搜索？", &[(&hit, body_text.as_str())])
            .unwrap();
        assert!(answer.contains("[1]"));
        assert!(answer.contains("FTS5"));
    }

    #[test]
    fn remote_embedder_supports_openai_and_ollama_payloads() {
        if !loopback_allowed() {
            // 即使在无网络沙箱下，Embedder::embed_document 也应平滑退回本地词项特征而不 panic
            let offline = RemoteHttpEmbedder::new("http://127.0.0.1:9/v1", None, "demo", 64);
            let vec = offline.embed_document("离线降级向量测试");
            assert_eq!(vec.len(), 64);
            return;
        }
        let openai_resp = json!({
            "data": [{ "embedding": [3.0, 4.0, 0.0, 0.0] }]
        })
        .to_string();
        let openai_url = spawn_mock_http_server(openai_resp);
        let emb = RemoteHttpEmbedder::new(
            format!("{}/v1", openai_url),
            Some("k".into()),
            "text-embedding-3-small",
            4,
        );
        let v = emb.embed_remote("hello world").unwrap();
        assert_eq!(v.len(), 4);
        assert!((v[0] - 0.6).abs() < 1e-5);
        assert!((v[1] - 0.8).abs() < 1e-5);
        assert_eq!(emb.dims(), 4);

        let ollama_resp = json!({
            "embeddings": [[0.0, 3.0, 4.0]]
        })
        .to_string();
        let ollama_url = spawn_mock_http_server(ollama_resp);
        let ollama_emb = RemoteHttpEmbedder::new(format!("{}/api", ollama_url), None, "bge-m3", 3);
        let v2 = ollama_emb.embed_remote("中文检索").unwrap();
        assert_eq!(v2.len(), 3);
        assert!((v2[1] - 0.6).abs() < 1e-5);
        assert!((v2[2] - 0.8).abs() < 1e-5);
    }

    fn spawn_mock_raw_http_server(content_type: &'static str, body: String) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    content_type,
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let mut drain = [0u8; 256];
                while let Ok(n) = stream.read(&mut drain) {
                    if n == 0 {
                        break;
                    }
                }
            }
        });
        format!("http://{}", addr)
    }

    #[test]
    fn parses_openai_sse_stream_preserving_whitespace_and_newlines() {
        let sse = concat!(
            ": keep-alive\n\n",
            "data: {\"id\":\"1\",\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n",
            "data: {\"id\":\"1\",\"choices\":[{\"delta\":{\"content\":\"## 会议概览\\n\"}}]}\n\n",
            "data: {\"id\":\"1\",\"choices\":[{\"delta\":{\"content\":\"- 确认 Redis 方案 [01:20]\"}}]}\n\n",
            "data: {\"id\":\"1\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n"
        );
        let mut chunks = Vec::new();
        let full = read_stream_or_fallback(
            std::io::Cursor::new(sse.as_bytes()),
            "text/event-stream; charset=utf-8",
            StreamProtocol::OpenAi,
            &mut |d| chunks.push(d.to_string()),
        )
        .unwrap();

        assert_eq!(chunks, vec!["## 会议概览\n", "- 确认 Redis 方案 [01:20]"]);
        assert_eq!(full, "## 会议概览\n- 确认 Redis 方案 [01:20]");
    }

    #[test]
    fn parses_anthropic_sse_stream_content_block_deltas() {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"### 核心结论\\n\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"下周三前定稿 [02:15]\"}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let mut chunks = Vec::new();
        let full = read_stream_or_fallback(
            std::io::Cursor::new(sse.as_bytes()),
            "text/event-stream",
            StreamProtocol::Anthropic,
            &mut |d| chunks.push(d.to_string()),
        )
        .unwrap();

        assert_eq!(chunks, vec!["### 核心结论\n", "下周三前定稿 [02:15]"]);
        assert_eq!(full, "### 核心结论\n下周三前定稿 [02:15]");
    }

    #[test]
    fn parses_ollama_ndjson_stream() {
        let ndjson = concat!(
            "{\"model\":\"qwen2.5:7b\",\"message\":{\"role\":\"assistant\",\"content\":\"行动项：\"},\"done\":false}\n",
            "{\"model\":\"qwen2.5:7b\",\"message\":{\"role\":\"assistant\",\"content\":\"[我] 周五前提交 PR [03:40]\"},\"done\":false}\n",
            "{\"model\":\"qwen2.5:7b\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n"
        );
        let mut chunks = Vec::new();
        let full = read_stream_or_fallback(
            std::io::Cursor::new(ndjson.as_bytes()),
            "application/x-ndjson",
            StreamProtocol::Ollama,
            &mut |d| chunks.push(d.to_string()),
        )
        .unwrap();

        assert_eq!(chunks, vec!["行动项：", "[我] 周五前提交 PR [03:40]"]);
        assert_eq!(full, "行动项：[我] 周五前提交 PR [03:40]");
    }

    #[test]
    fn falls_back_to_non_streaming_json_and_handles_mislabeled_content_type() {
        // 1. 网关返回非流式 application/json
        let non_stream_openai = json!({
            "choices": [{
                "message": { "role": "assistant", "content": "## 纪要\n已完成对齐 [00:45]" }
            }]
        })
        .to_string();
        let mut chunks = Vec::new();
        let full = read_stream_or_fallback(
            std::io::Cursor::new(non_stream_openai.as_bytes()),
            "application/json",
            StreamProtocol::OpenAi,
            &mut |d| chunks.push(d.to_string()),
        )
        .unwrap();
        assert_eq!(chunks, vec!["## 纪要\n已完成对齐 [00:45]"]);
        assert_eq!(full, "## 纪要\n已完成对齐 [00:45]");

        // 2. 多行 pretty-printed JSON 且 Content-Type 为 text/plain
        let pretty_anthropic = "{\n  \"content\": [\n    { \"type\": \"text\", \"text\": \"回退正文\" }\n  ]\n}\n";
        let mut chunks2 = Vec::new();
        let full2 = read_stream_or_fallback(
            std::io::Cursor::new(pretty_anthropic.as_bytes()),
            "text/plain",
            StreamProtocol::Anthropic,
            &mut |d| chunks2.push(d.to_string()),
        )
        .unwrap();
        assert_eq!(chunks2, vec!["回退正文"]);
        assert_eq!(full2, "回退正文");

        // 3. 中转网关错标 application/json 但实际发送 SSE
        let mislabeled_sse =
            "data: {\"choices\":[{\"delta\":{\"content\":\"兼容\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"中转\"}}]}\n\ndata: [DONE]\n";
        let mut chunks3 = Vec::new();
        let full3 = read_stream_or_fallback(
            std::io::Cursor::new(mislabeled_sse.as_bytes()),
            "application/json",
            StreamProtocol::OpenAi,
            &mut |d| chunks3.push(d.to_string()),
        )
        .unwrap();
        assert_eq!(chunks3, vec!["兼容", "中转"]);
        assert_eq!(full3, "兼容中转");

        // 4. 流式错误帧应准确报错
        let err_sse = "data: {\"error\":{\"message\":\"rate limit exceeded\"}}\n\n";
        let err = read_stream_or_fallback(
            std::io::Cursor::new(err_sse.as_bytes()),
            "text/event-stream",
            StreamProtocol::OpenAi,
            &mut |_| {},
        );
        assert!(err.is_err());
        assert!(err.unwrap_err().to_string().contains("rate limit exceeded"));
    }

    #[test]
    fn stream_chat_completion_http_end_to_end() {
        if !loopback_allowed() {
            return;
        }
        let sse_body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"第一段\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"第二段\"}}]}\n\n",
            "data: [DONE]\n"
        )
        .to_string();
        let base_url = spawn_mock_raw_http_server("text/event-stream", sse_body);
        let client = LlmClient::new(format!("{}/v1", base_url), Some("sk-test".into()), "gpt-4o");
        let messages = vec![
            ChatMessage::system("你是会议助手"),
            ChatMessage::user("请整理纪要"),
        ];
        let mut received = Vec::new();
        let res = client
            .stream_chat_completion(&messages, 180, &mut |delta| received.push(delta.to_string()))
            .unwrap();
        assert_eq!(received, vec!["第一段", "第二段"]);
        assert_eq!(res, "第一段第二段");

        // 非流式 JSON 回退端到端
        let json_body = json!({
            "choices": [{ "message": { "content": "完整非流式回退结果" } }]
        })
        .to_string();
        let base_url_fb = spawn_mock_raw_http_server("application/json", json_body);
        let client_fb = LlmClient::new(format!("{}/v1", base_url_fb), None, "fallback-model");
        let mut received_fb = Vec::new();
        let res_fb = client_fb
            .stream_chat_completion(&messages, 180, &mut |delta| {
                received_fb.push(delta.to_string())
            })
            .unwrap();
        assert_eq!(received_fb, vec!["完整非流式回退结果"]);
        assert_eq!(res_fb, "完整非流式回退结果");
    }

    #[test]
    fn remote_embedder_batch_reorders_by_index_and_falls_back_on_error() {
        let probe_emb = RemoteHttpEmbedder::new("https://api.openai.com/v1", None, "demo", 4);
        assert!(probe_emb.is_remote());

        // 离线解析测试：OpenAI 乱序 data[].index 还原顺序
        let out_of_order = json!({
            "data": [
                { "index": 2, "embedding": [0.0, 0.0, 5.0] },
                { "index": 0, "embedding": [3.0, 4.0, 0.0] },
                { "index": 1, "embedding": [0.0, 3.0, 4.0] }
            ]
        });
        let parsed = extract_embedding_vectors_batch(&out_of_order, 3).unwrap();
        assert_eq!(parsed[0], Some(vec![3.0, 4.0, 0.0]));
        assert_eq!(parsed[1], Some(vec![0.0, 3.0, 4.0]));
        assert_eq!(parsed[2], Some(vec![0.0, 0.0, 5.0]));

        if !loopback_allowed() {
            return;
        }

        // 1. OpenAI 批量请求乱序返回 + 空文本对齐 + L2 归一化
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let body = json!({
                    "data": [
                        { "index": 1, "embedding": [0.0, 3.0, 4.0] },
                        { "index": 0, "embedding": [3.0, 4.0, 0.0] }
                    ]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let mut drain = [0u8; 256];
                while let Ok(n) = stream.read(&mut drain) {
                    if n == 0 {
                        break;
                    }
                }
            }
        });

        let emb = RemoteHttpEmbedder::new(format!("http://{}/v1", addr), None, "text-emb", 3);
        let batch = emb.try_embed_documents_batch(&[
            "文本 A".to_string(),
            "   ".to_string(),
            "文本 B".to_string(),
        ]);
        server.join().unwrap();

        assert_eq!(batch.len(), 3);
        let v0 = batch[0].as_ref().unwrap();
        assert!((v0[0] - 0.6).abs() < 1e-5 && (v0[1] - 0.8).abs() < 1e-5);
        assert!(batch[1].is_none());
        let v2 = batch[2].as_ref().unwrap();
        assert!((v2[1] - 0.6).abs() < 1e-5 && (v2[2] - 0.8).abs() < 1e-5);

        // 2. 远端不支持数组 input 返回 400 -> 自动降级逐条请求
        let listener_fb = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_fb = listener_fb.local_addr().unwrap();
        let server_fb = thread::spawn(move || {
            for req_i in 0..3 {
                if let Ok((mut stream, _)) = listener_fb.accept() {
                    let mut buf = [0u8; 8192];
                    let _ = stream.read(&mut buf);
                    let resp = if req_i == 0 {
                        let err_body = r#"{"error":"array input unsupported"}"#;
                        format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            err_body.len(),
                            err_body
                        )
                    } else {
                        let ok_body = json!({
                            "data": [{ "embedding": [if req_i == 1 { 1.0 } else { 0.0 }, if req_i == 1 { 0.0 } else { 1.0 }] }]
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            ok_body.len(),
                            ok_body
                        )
                    };
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                    let mut drain = [0u8; 256];
                    while let Ok(n) = stream.read(&mut drain) {
                        if n == 0 {
                            break;
                        }
                    }
                }
            }
        });

        let emb_fb = RemoteHttpEmbedder::new(format!("http://{}/v1", addr_fb), None, "legacy", 2);
        let fb_batch = emb_fb.try_embed_documents_batch(&["一".to_string(), "二".to_string()]);
        server_fb.join().unwrap();
        assert_eq!(fb_batch[0], Some(vec![1.0, 0.0]));
        assert_eq!(fb_batch[1], Some(vec![0.0, 1.0]));
    }

    #[test]
    fn parse_cluster_names_response_filters_placeholders_and_garbage() {
        let raw = r##"```json
{"names": ["#会议纪要", "00 · 02", "无标题", "AI项目"]}
```"##;
        let names = parse_cluster_names_response(raw, 4).unwrap();
        assert_eq!(
            names,
            vec![
                Some("会议纪要".to_string()),
                None,
                None,
                Some("AI项目".to_string())
            ]
        );
    }

    #[test]
    fn extract_json_object_handles_braces_in_preamble_and_postscript() {
        let noisy = concat!(
            "<think>先看下格式要求 {title, summary} 以及占位符 {foo}</think>\n",
            "好的，整理结果如下：\n",
            "{\"title\":\"含花括号 {test} 的标题\",\"summary\":\"核心总结\",\"topics\":[\"技术\"],\"tags\":[\"Rust\"]}\n",
            "注：字段严格符合 {title, summary, topics, tags} 规范。"
        );
        let suggestion = parse_organize_suggestion(noisy).unwrap();
        assert_eq!(suggestion.title.as_deref(), Some("含花括号 {test} 的标题"));
        assert_eq!(suggestion.topics, vec!["技术"]);
        assert_eq!(suggestion.tags, vec!["Rust"]);
    }

    #[test]
    fn parse_f32_array_rejects_f32_overflow_to_inf() {
        let arr = vec![json!(1.0), json!(1e308)];
        assert!(parse_f32_array(&arr).is_none());
    }

    #[test]
    fn stream_enforces_max_response_bytes_limit() {
        let huge = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{}\"}}}}]}}\n\ndata: [DONE]\n",
            "a".repeat(2048)
        );
        let err = read_stream_or_fallback_with_limits(
            std::io::Cursor::new(huge.as_bytes()),
            "text/event-stream",
            StreamProtocol::OpenAi,
            None,
            512,
            &mut |_| {},
        );
        assert!(err.is_err());
        assert!(err.unwrap_err().to_string().contains("max size limit"));
    }

    #[test]
    fn parse_organize_and_audit_strip_think_json_and_reject_compound_and_generic_topics() {
        // 1. <think> 中包含合法示例 JSON 对象，不能误截正文结果
        let with_think_json = concat!(
            "<think>先确认 schema 示例 {\"foo\": \"bar\", \"action\": \"keep\"}，然后推理。</think>\n",
            "```json\n",
            "{\"title\":\"远邦销售流程重构\",\"summary\":\"梳理远邦销售流程\",\"topics\":[\"项目\",\"远邦 · 销售\",\"工作记录\",\"远邦\"],\"tags\":[\"重构\"]}\n",
            "```"
        );
        let suggestion = parse_organize_suggestion(with_think_json).unwrap();
        assert_eq!(suggestion.title.as_deref(), Some("远邦销售流程重构"));
        // 泛词「项目」「工作记录」与拼接名「远邦 · 销售」均被拦截，仅保留干净流名「远邦」
        assert_eq!(suggestion.topics, vec!["远邦"]);

        // 2. audit 响应中 <think> 含无关 JSON 时，必须命中包含 decisions 数组的真实 JSON
        let audit_raw = concat!(
            "<think>示例格式 {\"id\":\"demo\",\"action\":\"keep\"}</think>\n",
            "{\"decisions\":[{\"id\":\"n1\",\"action\":\"update\",\"topics\":[\"A · B\",\"深圳远邦\"],\"reason\":\"归入项目流\"}]}"
        );
        let decisions = parse_audit_decisions_response(audit_raw, &HashSet::new()).unwrap();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].note_id, "n1");
        assert_eq!(decisions[0].topics, vec!["深圳远邦"]);
    }
}
