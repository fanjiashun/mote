use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::GlobalConfig;
use crate::embedder::{l2_normalize, Embedder, LocalLexicalEmbedder};
use crate::error::{MoteError, Result};
use crate::model::{Note, SearchHit, TaxonomyOverview, TopicCorrection};
use crate::organize::{is_placeholder_topic, strip_non_semantic_markup, truncate_chars};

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

    /// 结合现有活跃主题与用户历史纠偏样本，为笔记生成标题、一句话摘要、1~2 个主题和 2~5 个标签
    pub fn organize_note(
        &self,
        note: &Note,
        taxonomy: &TaxonomyOverview,
        corrections: &[TopicCorrection],
    ) -> Result<AiOrganizeSuggestion> {
        self.organize_note_with_streams(note, taxonomy, corrections, &[])
    }

    /// 结合现有活跃主题、用户新建的空瀑布流与历史纠偏样本，为笔记生成标题、摘要、主题与检索关键词
    pub fn organize_note_with_streams(
        &self,
        note: &Note,
        taxonomy: &TaxonomyOverview,
        corrections: &[TopicCorrection],
        pinned_streams: &[String],
    ) -> Result<AiOrganizeSuggestion> {
        let mut seen_active = BTreeSet::new();
        let mut active_topics: Vec<String> = Vec::new();
        // 先纳入用户手动创建的瀑布流（含空流）
        for s in pinned_streams {
            let clean = s.trim();
            if !clean.is_empty() && !is_placeholder_topic(clean) && seen_active.insert(clean.to_string()) {
                let count = taxonomy
                    .active_topics
                    .iter()
                    .find(|t| t.name == clean)
                    .map(|t| t.note_count)
                    .unwrap_or(0);
                active_topics.push(format!("{}({})", clean, count));
            }
        }
        for t in taxonomy.active_topics.iter().take(24) {
            let clean = t.name.trim();
            if !clean.is_empty() && !is_placeholder_topic(clean) && seen_active.insert(clean.to_string()) {
                active_topics.push(format!("{}({})", clean, t.note_count));
            }
        }

        let archived_topics: Vec<String> = taxonomy
            .archived_topics
            .iter()
            .filter(|t| !is_placeholder_topic(&t.name))
            .take(12)
            .map(|t| t.name.clone())
            .collect();

        let correction_examples: Vec<String> = corrections
            .iter()
            .rev()
            .filter(|c| c.topics.iter().any(|t| !is_placeholder_topic(t)))
            .take(10)
            .map(|c| {
                format!(
                    "- 样本「{}」 => 主题 {:?}",
                    truncate_chars(&c.sample_text, 80),
                    c.topics
                )
            })
            .collect();

        let system_prompt = concat!(
            "你是极简本地笔记应用 Mote 的归类助手。请严格输出单个合法 JSON 对象，不要包含多余解释。\n",
            "JSON 字段要求：\n",
            "- title: 精炼自然的中文或中英标题（不超过 24 字）\n",
            "- summary: 直接概括核心信息的一句话摘要（不超过 80 字，禁止使用“用户认为/这篇笔记记录了”等第三人称机器腔）\n",
            "- topics: 1~2 个简短清晰的高层瀑布流主题（2~6 字）。仅当笔记语义与已有瀑布流确实高度贴合时才复用已有主题；若明显属于新领域（如影视、旅行、读书、技术、日常等），请果断新建准确主题。严禁强行归入无关主题，严禁输出“无标题/未分类/其他/默认”等占位词\n",
            "- tags: 2~5 个精炼关键词标签数组（不带 # 号）"
        );

        let body_excerpt = truncate_chars(&note.body, 2800);
        let user_prompt = format!(
            "当前已有瀑布流（含空流）：{}\n历史归档主题：{}\n用户历史纠偏样本：\n{}\n\n待整理笔记：\n原标题：{}\n现有主题：{:?}\n现有标签：{:?}\n正文：\n{}\n\n请只返回 JSON：",
            if active_topics.is_empty() {
                "暂无".to_string()
            } else {
                active_topics.join("、")
            },
            if archived_topics.is_empty() {
                "暂无".to_string()
            } else {
                archived_topics.join("、")
            },
            if correction_examples.is_empty() {
                "暂无".to_string()
            } else {
                correction_examples.join("\n")
            },
            note.meta.title,
            note.meta.topics,
            note.meta.tags,
            body_excerpt
        );

        let content = self.chat_completion(system_prompt, &user_prompt, 0.2)?;
        parse_organize_suggestion(&content)
    }

    /// 单次批量为多个语义聚类簇生成简短清晰的高层瀑布流主题名（2~6 字）。
    /// 返回与 `clusters` 等长的列表；若某个簇的返回值为无效占位词则对应位置为 `None`，便于调用方单簇降级。
    pub fn name_clusters_batch(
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
            .take(32)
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
            "任务：根据每个语义聚类簇的代表笔记标题与摘要，为每个簇起 1 个简短、自然的高层瀑布流主题名（2~6 个字，例如：会议纪要、AI项目、技术、影视、日常、读书笔记）。\n",
            "硬性规则：\n",
            "1. 若某个簇的语义与“已有瀑布流”中的某个主题高度一致，优先直接复用已有名称；否则起一个清晰准确的新主题名。\n",
            "2. 严禁输出“词1 · 词2”机械关键词拼接格式。\n",
            "3. 严禁输出纯数字、时间戳、日期、版本号或“无标题/未分类/其他/默认/自动聚类主题”等占位词。\n",
            "4. JSON 格式固定为：{\"names\": [\"簇0主题\", \"簇1主题\", ...]}，数组长度必须严格等于输入簇数量，按索引一一对应。"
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

    /// 基于检索出的 Top N 笔记（Hit 摘要上下文）生成带 `[1][2]` 引用角标的精炼中文综述
    pub fn ask_notes(&self, question: &str, hits: &[SearchHit]) -> Result<String> {
        let sources: Vec<(&SearchHit, &str)> = hits
            .iter()
            .map(|h| {
                let text = if !h.snippet.trim().is_empty() {
                    h.snippet.as_str()
                } else {
                    h.note.summary.as_str()
                };
                (h, text)
            })
            .collect();
        self.ask_notes_with_bodies(question, &sources)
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

fn parse_organize_suggestion(raw: &str) -> Result<AiOrganizeSuggestion> {
    let json_slice = extract_json_object(raw).ok_or_else(|| {
        MoteError::Llm(format!(
            "LLM did not return a JSON object: {}",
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

    let mut clean_topics = Vec::new();
    let mut seen_topics = BTreeSet::new();
    for t in suggestion.topics {
        let trimmed = t.trim().trim_start_matches('#').trim();
        if !trimmed.is_empty()
            && !is_placeholder_topic(trimmed)
            && seen_topics.insert(trimmed.to_string())
        {
            clean_topics.push(trimmed.to_string());
        }
        if clean_topics.len() >= 2 {
            break;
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

/// 字符串感知的平衡花括号 JSON 对象提取器：
/// 正确跳过思考链或前后解释文本中的零散 `{foo}`，提取第一个可被 `serde_json` 解析为合法 JSON 对象的切片。
fn extract_json_object(raw: &str) -> Option<&str> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut first_balanced: Option<&str> = None;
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
            if first_balanced.is_none() {
                first_balanced = Some(candidate);
            }
            if serde_json::from_str::<Value>(candidate).is_ok() {
                return Some(candidate);
            }
            i = start + 1;
        } else {
            i = start + 1;
        }
    }

    first_balanced
}

fn sanitize_cluster_topic_name(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches('#')
        .trim_matches(|c| matches!(c, '"' | '\'' | '「' | '」' | '《' | '》'))
        .trim();
    if trimmed.is_empty() || trimmed == "自动聚类主题" || is_placeholder_topic(trimmed) {
        return None;
    }
    Some(truncate_chars(trimmed, 16))
}

fn parse_cluster_names_response(raw: &str, expected_len: usize) -> Result<Vec<Option<String>>> {
    let json_slice = extract_json_object(raw).ok_or_else(|| {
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

    use crate::model::{MatchKind, NoteMeta, NoteSummary, TitleSource, TopicInfo};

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
                    "content": "```json\n{\"title\":\"Redis 缓存架构笔记\",\"summary\":\"记录缓存穿透与过期策略设计。\",\"topics\":[\"系统架构\",\"缓存优化\",\"多余主题\"],\"tags\":[\"#Redis\",\"缓存\",\"架构\",\"高并发\",\"过期\",\"多余标签\"]}\n```"
                }
            }]
        });
        let content = extract_chat_content(&openai_chat).unwrap();
        let suggestion = parse_organize_suggestion(&content).unwrap();
        assert_eq!(suggestion.title.as_deref(), Some("Redis 缓存架构笔记"));
        assert_eq!(suggestion.topics, vec!["系统架构", "缓存优化"]);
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
                    "content": "```json\n{\"title\":\"Redis 缓存架构笔记\",\"summary\":\"记录缓存穿透与过期策略设计。\",\"topics\":[\"系统架构\",\"缓存优化\",\"多余主题\"],\"tags\":[\"#Redis\",\"缓存\",\"架构\"]}\n```"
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
        let taxonomy = TaxonomyOverview {
            active_topics: vec![TopicInfo {
                name: "系统架构".into(),
                note_count: 5,
                last_updated: Some(now),
                active: true,
            }],
            archived_topics: vec![],
            top_tags: vec![],
            total_notes: 5,
            uncategorized_count: 0,
            correction_count: 0,
        };

        let suggestion = client.organize_note(&note, &taxonomy, &[]).unwrap();
        assert_eq!(suggestion.title.as_deref(), Some("Redis 缓存架构笔记"));
        assert_eq!(suggestion.topics, vec!["系统架构", "缓存优化"]);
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
        };

        let answer = client.ask_notes("Mote 怎么实现搜索？", &[hit]).unwrap();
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
}
