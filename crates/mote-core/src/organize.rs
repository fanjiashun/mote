use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use chrono::Local;
use regex::Regex;

use crate::embedder::{cosine_similarity, dot_product, l2_normalize};
use crate::error::Result;
use crate::model::{KeywordRuleMode, NoteKind, TaxonomyStore, TopicCorrection, TopicKeywordRule};
use crate::storage::write_atomic;
use crate::tokenizer::tokenize_vec;

#[derive(Debug, Clone)]
pub struct BodyAnalysis {
    pub auto_title: String,
    pub auto_summary: String,
    pub inline_tags: Vec<String>,
    pub has_image: bool,
    pub has_code: bool,
    pub has_todo: bool,
    pub has_link: bool,
}

/// Tier 0 本地即时启发式分析（<5ms，纯离线）：
/// 提取标题、摘要、正文 `#tag` 及特征标记（图片/代码/待办/链接）
pub fn analyze_body(body: &str) -> BodyAnalysis {
    static IMG_RE: OnceLock<Regex> = OnceLock::new();
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    static TODO_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();

    let img_re = IMG_RE.get_or_init(|| Regex::new(r"!\[[^\]]*\]\([^)]+\)").expect("img regex"));
    let link_re = LINK_RE.get_or_init(|| Regex::new(r"https?://[^\s)\]>]+").expect("link regex"));
    let todo_re = TODO_RE.get_or_init(|| Regex::new(r"(?m)^\s*[-*+]\s+\[[ xX]\]\s+").expect("todo regex"));
    let tag_re = TAG_RE.get_or_init(|| {
        Regex::new(r"(?:^|[\s，。；、])#([A-Za-z0-9_\-\u{4e00}-\u{9fff}]{1,24})").expect("tag regex")
    });

    let has_image = img_re.is_match(body);
    let has_code = body.contains("```") || body.contains("~~~");
    let has_todo = todo_re.is_match(body);
    let has_link = link_re.is_match(body);

    // 扫描正文（跳过代码块），提取标题、摘要候选与 #tag
    let mut in_fence = false;
    let mut title_line: Option<String> = None;
    let mut summary_parts: Vec<String> = Vec::new();
    let mut tag_set: BTreeSet<String> = BTreeSet::new();

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        // 剥离行首 Markdown 标题前缀（# ~ ###### + 空白），避免把标题符号误当标签，同时保留标题内嵌 #tag
        let tag_scan_line = strip_heading_prefix_for_tags(raw_line);
        for cap in tag_re.captures_iter(tag_scan_line) {
            let tag = cap[1].trim().to_string();
            if !tag.is_empty() && !tag.chars().all(|c| c.is_ascii_digit()) {
                tag_set.insert(tag);
            }
        }

        if trimmed.is_empty()
            || (trimmed.starts_with("<!--") && trimmed.ends_with("-->"))
            || (img_re.is_match(trimmed) && img_re.replace_all(trimmed, "").trim().is_empty())
        {
            continue;
        }

        let cleaned = strip_markdown_prefix(trimmed);
        if cleaned.is_empty() {
            continue;
        }

        if title_line.is_none() {
            title_line = Some(truncate_chars(&cleaned, 48));
        } else if summary_parts.iter().map(|s| s.chars().count()).sum::<usize>() < 140 {
            summary_parts.push(cleaned);
        }
    }

    let auto_title = title_line.unwrap_or_else(|| {
        if has_image {
            "图片笔记".to_string()
        } else if has_code {
            "代码片段".to_string()
        } else {
            "无标题笔记".to_string()
        }
    });

    let auto_summary = if summary_parts.is_empty() {
        truncate_chars(&auto_title, 120)
    } else {
        truncate_chars(&summary_parts.join(" "), 120)
    };

    BodyAnalysis {
        auto_title,
        auto_summary,
        inline_tags: tag_set.into_iter().collect(),
        has_image,
        has_code,
        has_todo,
        has_link,
    }
}

/// 剥离行首 Markdown 标题前缀（1~6 个 `#` 加空白），保留标题正文中内嵌的 `#tag`
fn strip_heading_prefix_for_tags(line: &str) -> &str {
    let trimmed_start = line.trim_start();
    let hashes = trimmed_start.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed_start[hashes..];
        if let Some(after_ws) = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t')) {
            return after_ws;
        }
    }
    line
}

fn strip_ordered_list_prefix(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 6 || digits + 1 >= bytes.len() {
        return None;
    }
    let delim = bytes[digits];
    if (delim == b'.' || delim == b')') && (bytes[digits + 1] == b' ' || bytes[digits + 1] == b'\t') {
        Some(s[digits + 2..].trim_start())
    } else {
        None
    }
}

fn strip_markdown_prefix(line: &str) -> String {
    let mut s = line.trim();
    // 剥离标题 #、引用 >、无序/有序列表 - / * / + / 1.、待办 [ ] / [x]
    s = s.trim_start_matches('#').trim();
    s = s.trim_start_matches('>').trim();
    if let Some(rest) = s
        .strip_prefix("- [ ] ")
        .or_else(|| s.strip_prefix("- [x] "))
        .or_else(|| s.strip_prefix("- [X] "))
        .or_else(|| s.strip_prefix("* [ ] "))
        .or_else(|| s.strip_prefix("* [x] "))
        .or_else(|| s.strip_prefix("* [X] "))
        .or_else(|| s.strip_prefix("+ [ ] "))
        .or_else(|| s.strip_prefix("+ [x] "))
        .or_else(|| s.strip_prefix("+ [X] "))
        .or_else(|| s.strip_prefix("- "))
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("+ "))
        .or_else(|| strip_ordered_list_prefix(s))
    {
        s = rest.trim();
    }
    let stripped = s.replace("**", "").replace("__", "").replace('`', "");
    strip_audio_timestamps(&stripped)
}

/// 剥离录音/会议纪要中的 `[00:04]` / `[01:23:45]` 时间戳标记
fn strip_audio_timestamps(text: &str) -> String {
    static TS_RE: OnceLock<Regex> = OnceLock::new();
    let ts_re = TS_RE.get_or_init(|| {
        Regex::new(r"`?\[\d{1,2}:\d{2}(?::\d{2})?\]`?").expect("timestamp regex")
    });
    let removed = ts_re.replace_all(text, " ");
    removed.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 清理非语义噪声（HTML 注释、音频时间戳、Markdown 图片/链接、裸 URL），避免污染分词与聚类命名
pub fn strip_non_semantic_markup(text: &str) -> String {
    static COMMENT_RE: OnceLock<Regex> = OnceLock::new();
    static IMG_RE: OnceLock<Regex> = OnceLock::new();
    static MD_LINK_RE: OnceLock<Regex> = OnceLock::new();
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    static DATE_TIME_RE: OnceLock<Regex> = OnceLock::new();

    let comment_re = COMMENT_RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").expect("comment regex"));
    let img_re = IMG_RE.get_or_init(|| Regex::new(r"!\[[^\]]*\]\([^)]+\)").expect("img regex"));
    let md_link_re =
        MD_LINK_RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]\([^)]+\)").expect("md link regex"));
    let url_re = URL_RE.get_or_init(|| Regex::new(r"https?://[^\s)\]>]+").expect("url regex"));
    let date_time_re = DATE_TIME_RE.get_or_init(|| {
        Regex::new(r"\b\d{1,4}[:/.\-]\d{1,2}(?:[:/.\-]\d{1,4})?\b").expect("date time regex")
    });

    let s = comment_re.replace_all(text, " ");
    let s = img_re.replace_all(&s, " ");
    let s = md_link_re.replace_all(&s, "$1");
    let s = url_re.replace_all(&s, " ");
    let s = strip_audio_timestamps(&s);
    let s = date_time_re.replace_all(&s, " ");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[inline]
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}')
}

/// 判断单个分词是否具备主题/标签语义，拦截纯数字、时间戳、版本号、带单位数值与编号碎片
pub fn is_meaningful_topic_token(tok: &str) -> bool {
    let clean = tok.trim();
    let len = clean.chars().count();
    if !(2..=16).contains(&len) {
        return false;
    }

    let mut cjk_chars = 0usize;
    let mut alpha_chars = 0usize;
    let mut digit_chars = 0usize;
    for c in clean.chars() {
        if is_cjk(c) {
            cjk_chars += 1;
        } else if c.is_alphabetic() {
            alpha_chars += 1;
        } else if c.is_numeric() {
            digit_chars += 1;
        }
    }

    if cjk_chars == 0 && alpha_chars == 0 {
        return false;
    }

    if cjk_chars > 0 {
        // 拦截 `2026年`、`12月`、`17日`、`2次`、`第1` 这类“数字 + 单汉字量词”
        if digit_chars > 0 && cjk_chars < 2 && alpha_chars == 0 {
            return false;
        }
        return true;
    }

    // 纯拉丁/数字混合词：至少 2 个字母、不能以数字开头、字母数需多于数字数
    // 放行 `ai`、`redis`、`fts5`、`k8s`、`gpt4o`；拦截 `v0.2`、`30ms`、`100px`、`05df`、`rec-20261217`
    if alpha_chars < 2 {
        return false;
    }
    if clean.starts_with(|c: char| c.is_numeric()) {
        return false;
    }
    alpha_chars > digit_chars
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let truncated: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", truncated.trim_end())
}

pub fn load_taxonomy_store(path: &Path) -> Result<TaxonomyStore> {
    if !path.exists() {
        return Ok(TaxonomyStore::default());
    }
    let raw = fs::read_to_string(path)?;
    let store: TaxonomyStore = serde_json::from_str(&raw)?;
    Ok(store)
}

pub fn save_taxonomy_store(path: &Path, store: &TaxonomyStore) -> Result<()> {
    let json = serde_json::to_string_pretty(store)?;
    write_atomic(path, json.as_bytes())
}

/// 判断是否为系统自动产生的占位词/附件词/纯数字时间符号垃圾词（不应作为自动归类主题或喂给 LLM）
pub fn is_placeholder_topic(name: &str) -> bool {
    let clean = name.trim().trim_start_matches('#').trim();
    if clean.is_empty() {
        return true;
    }
    let lower = clean.to_lowercase();
    if matches!(
        lower.as_str(),
        "无标题"
            | "无标题笔记"
            | "未命名"
            | "未分类"
            | "未整理"
            | "待整理"
            | "其他"
            | "其它"
            | "默认"
            | "图片笔记"
            | "代码片段"
            | "untitled"
            | "uncategorized"
            | "image"
            | "images"
            | "img"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "mp4"
            | "m4a"
            | "wav"
            | "mp3"
            | "pdf"
            | "assets"
            | "paste"
    ) {
        return true;
    }

    // 拦截无有效文字的主题名（如 `00 · 02`、`00.02`、`12/17`、`2026`、`v0.2`、`---`）
    let mut cjk_chars = 0usize;
    let mut alpha_chars = 0usize;
    for c in clean.chars() {
        if is_cjk(c) {
            cjk_chars += 1;
        } else if c.is_alphabetic() {
            alpha_chars += 1;
        }
    }
    if cjk_chars == 0 && alpha_chars < 2 {
        return true;
    }

    // 若是由 `·` 拼接的复合主题，任一非空分段缺少有效文字（如 `会议 · 00`）也判为垃圾主题
    if clean.contains('·') {
        let segments: Vec<&str> = clean.split('·').map(str::trim).filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return true;
        }
        for seg in segments {
            let mut seg_cjk = 0usize;
            let mut seg_alpha = 0usize;
            for c in seg.chars() {
                if is_cjk(c) {
                    seg_cjk += 1;
                } else if c.is_alphabetic() {
                    seg_alpha += 1;
                }
            }
            if seg_cjk == 0 && seg_alpha < 2 {
                return true;
            }
        }
    }

    false
}

/// 沿 `store.aliases` 迭代追踪至最终规范主题名（最多 16 跳防环）
pub fn resolve_topic_alias<'a>(topic: &'a str, store: &'a TaxonomyStore) -> &'a str {
    let mut cur = topic.trim();
    for _ in 0..16 {
        let Some(next) = store.aliases.get(cur) else {
            break;
        };
        let next_clean = next.trim();
        if next_clean.is_empty() || next_clean == cur {
            break;
        }
        cur = next_clean;
    }
    cur
}

/// 规范化主题名（应用多跳别名合并映射，去重并保持顺序）
pub fn normalize_topics(topics: &[String], store: &TaxonomyStore) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for t in topics {
        let canonical = resolve_topic_alias(t, store);
        if canonical.is_empty() {
            continue;
        }
        if seen.insert(canonical.to_string()) {
            out.push(canonical.to_string());
        }
    }
    out
}

/// 确定性形态识别（零 LLM 依赖，<1ms）：
/// 将笔记按形态分为 Meeting / Todo / Reference / Idea / Note。
/// 注意：裸词「复盘」对应「复盘思考」而非会议，仅在明确会议词（如「复盘会」「复盘会议」）或含录音时判为 `Meeting`。
pub fn infer_note_kind(
    title: &str,
    body: &str,
    analysis: &BodyAnalysis,
    has_recordings: bool,
) -> NoteKind {
    // 1. Meeting：存在录音，或标题/正文前部明确包含会议特征词
    if has_recordings {
        return NoteKind::Meeting;
    }

    let title_lower = title.trim().to_lowercase();
    const MEETING_TITLE_KEYWORDS: &[&str] = &[
        "会议纪要",
        "会议记录",
        "纪要",
        "周会",
        "例会",
        "复盘会",
        "复盘会议",
        "项目复盘会",
        "评审会",
        "评审",
        "参会",
        "议程",
        "会议",
        "站会",
        "对齐会",
        "同步会",
        "沟通会",
        "访谈记录",
        "meeting",
        "minutes",
        "standup",
        "retrospective",
    ];
    if MEETING_TITLE_KEYWORDS
        .iter()
        .any(|kw| contains_term_smart(&title_lower, kw))
    {
        return NoteKind::Meeting;
    }

    // 检查正文前部（前 6 条非空行且不超过前 360 字符）
    let mut head_excerpt = String::new();
    let mut head_lines = 0usize;
    let mut in_fence = false;
    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() {
            continue;
        }
        if !head_excerpt.is_empty() {
            head_excerpt.push('\n');
        }
        head_excerpt.push_str(trimmed);
        head_lines += 1;
        if head_lines >= 6 || head_excerpt.chars().count() >= 360 {
            break;
        }
    }
    let head_lower = head_excerpt.to_lowercase();
    const MEETING_BODY_HEAD_KEYWORDS: &[&str] = &[
        "会议纪要",
        "会议记录",
        "纪要：",
        "纪要:",
        "周会",
        "例会",
        "复盘会",
        "复盘会议",
        "项目复盘会",
        "评审会",
        "评审",
        "参会",
        "与会",
        "议程",
        "会议主题",
        "会议时间",
        "会议结论",
        "主持人",
        "meeting notes",
        "meeting minutes",
    ];
    if MEETING_BODY_HEAD_KEYWORDS
        .iter()
        .any(|kw| contains_term_smart(&head_lower, kw))
    {
        return NoteKind::Meeting;
    }

    // 扫描全文结构统计（用于 Todo / Reference / Idea 判定）
    static TODO_LINE_RE: OnceLock<Regex> = OnceLock::new();
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    static MD_LINK_RE: OnceLock<Regex> = OnceLock::new();

    let todo_re =
        TODO_LINE_RE.get_or_init(|| Regex::new(r"^\s*[-*+]\s+\[[ xX]\]\s+").expect("todo regex"));
    let link_re = LINK_RE.get_or_init(|| Regex::new(r"https?://[^\s)\]>]+").expect("link regex"));
    let md_link_re =
        MD_LINK_RE.get_or_init(|| Regex::new(r"\[[^\]]+\]\([^)]+\)").expect("md link regex"));

    let mut total_non_empty_lines = 0usize;
    let mut todo_lines = 0usize;
    let mut code_lines = 0usize;
    let mut quote_lines = 0usize;
    let mut link_lines = 0usize;
    let mut has_sub_heading = false;
    let mut fence = false;

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
            code_lines += 1;
            total_non_empty_lines += 1;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        total_non_empty_lines += 1;
        if fence {
            code_lines += 1;
            continue;
        }
        if trimmed.starts_with("##") {
            has_sub_heading = true;
        }
        if todo_re.is_match(raw_line) {
            todo_lines += 1;
        }
        if trimmed.starts_with('>') {
            quote_lines += 1;
        }
        if link_re.is_match(trimmed) || md_link_re.is_match(trimmed) {
            link_lines += 1;
        }
    }

    // 2. Todo：has_todo 且非空行中待办行占比高（>= 40%），或标题含「待办 / 清单 / TODO」
    const TODO_TITLE_KEYWORDS: &[&str] = &["待办", "清单", "todo", "checklist", "任务清单"];
    let title_has_todo = TODO_TITLE_KEYWORDS
        .iter()
        .any(|kw| contains_term_smart(&title_lower, kw));
    if analysis.has_todo {
        let todo_ratio_high = total_non_empty_lines > 0 && todo_lines * 5 >= total_non_empty_lines * 2;
        if title_has_todo || todo_ratio_high {
            return NoteKind::Todo;
        }
    }

    // 3. Reference：非会议非待办，且以链接 / 代码块 / 引用摘录为主
    let ref_lines = code_lines + quote_lines + link_lines;
    let has_ref_signal = analysis.has_code || analysis.has_link || quote_lines > 0;
    const REF_TITLE_KEYWORDS: &[&str] = &[
        "参考",
        "资料",
        "摘录",
        "收藏",
        "书签",
        "reference",
        "bookmark",
        "snippet",
    ];
    let title_has_ref = REF_TITLE_KEYWORDS
        .iter()
        .any(|kw| contains_term_smart(&title_lower, kw));
    if has_ref_signal
        && ((total_non_empty_lines > 0 && ref_lines * 2 >= total_non_empty_lines) || title_has_ref)
    {
        return NoteKind::Reference;
    }

    // 4. Idea：标题含「想法 / 灵感 / 随想」，或较短（<= 200 非空白字符）且无待办/录音/代码/链接/图片的随手想法
    const IDEA_TITLE_KEYWORDS: &[&str] = &["想法", "灵感", "随想", "脑洞", "idea"];
    if IDEA_TITLE_KEYWORDS
        .iter()
        .any(|kw| contains_term_smart(&title_lower, kw))
    {
        return NoteKind::Idea;
    }

    let body_non_ws_chars = body.chars().filter(|c| !c.is_whitespace()).count();
    if body_non_ws_chars > 0
        && body_non_ws_chars <= 200
        && !analysis.has_todo
        && !analysis.has_code
        && !analysis.has_link
        && !analysis.has_image
        && !has_sub_heading
        && total_non_empty_lines <= 6
    {
        return NoteKind::Idea;
    }

    NoteKind::Note
}

/// 智能词项/流名命中检查：
/// - 纯中文词（>=2 字）直接子串匹配；
/// - 若首字符或尾字符为 ASCII 字母/数字（如 `AI`、`Go`、`UI`、`Java`、`Rust`），
///   严格要求对应一侧为非 ASCII 字母数字边界，彻底杜绝 `AI` 误中 `email`/`detail`、`Go` 误中 `Google`。
pub fn contains_term_smart(haystack_lower: &str, term: &str) -> bool {
    let kw_lower = term.trim().trim_start_matches('#').trim().to_lowercase();
    if kw_lower.is_empty() {
        return false;
    }
    let starts_ascii = kw_lower
        .chars()
        .next()
        .map(|c| c.is_ascii_alphanumeric())
        .unwrap_or(false);
    let ends_ascii = kw_lower
        .chars()
        .last()
        .map(|c| c.is_ascii_alphanumeric())
        .unwrap_or(false);
    if !starts_ascii && !ends_ascii {
        return haystack_lower.contains(&kw_lower);
    }

    let mut search_from = 0usize;
    while let Some(rel) = haystack_lower[search_from..].find(&kw_lower) {
        let start = search_from + rel;
        let end = start + kw_lower.len();
        let left_ok = !starts_ascii
            || haystack_lower[..start]
                .chars()
                .next_back()
                .map(|c| !c.is_ascii_alphanumeric())
                .unwrap_or(true);
        let right_ok = !ends_ascii
            || haystack_lower[end..]
                .chars()
                .next()
                .map(|c| !c.is_ascii_alphanumeric())
                .unwrap_or(true);
        if left_ok && right_ok {
            return true;
        }
        if let Some(ch) = haystack_lower[start..].chars().next() {
            search_from = start + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

/// 升级版纯本地语义归类（单流极简 + 克制流派 + 词边界防误杀 + 正负纠偏样本 + 自适应质心阈值）：
/// - 1. 已沉淀的主题关键词（词边界校验）
/// - 1b. 正文/标题直接提及候选瀑布流名（词边界校验，杜绝 AI 命中 email）
/// - 2. 历史纠偏样本向量原型（正向加权 + 对用户移出的负样本流施加惩罚）
/// - 3. 已有瀑布流黄金质心（支持自适应校准阈值）
/// - 4. 零样本匹配已有/置顶流名（带 Top1-Top2 间隔约束）
/// - 严格遵循「一篇文章只归属 1 个主瀑布流」，最多返回 1 个最贴切的流；无强命中则留白。
#[allow(clippy::too_many_arguments)]
pub fn infer_topics_with_cached_vectors_v2(
    title: &str,
    body: &str,
    _analysis: &BodyAnalysis,
    store: &TaxonomyStore,
    is_dense_semantic: bool,
    topic_infer_threshold: f64,
    centroid_threshold_override: Option<f64>,
    note_vec: Option<&[f32]>,
    correction_vecs: &[(Vec<String>, Vec<String>, Vec<f32>)],
    stream_vecs: &[(String, Vec<f32>)],
    topic_centroids: &HashMap<String, Vec<f32>>,
) -> Vec<String> {
    // 过滤占位自动标题（如“无标题笔记”/“图片笔记”）；若无任何有效标题与正文，直接不归类，
    // 彻底杜绝空笔记或刚建草稿被向量相似度胡乱塞入某个默认瀑布流。
    let effective_title = if is_placeholder_topic(title) {
        ""
    } else {
        title.trim()
    };
    let effective_body = body.trim();
    if effective_title.is_empty() && effective_body.is_empty() {
        return Vec::new();
    }

    let full_text = format!("{}\n{}", effective_title, effective_body);
    let lower_text = full_text.to_lowercase();
    let effective_chars = effective_title
        .chars()
        .chain(effective_body.chars())
        .filter(|c| !c.is_whitespace())
        .count();
    let mut topic_scores: HashMap<String, f64> = HashMap::new();
    let mut negative_penalties: HashMap<String, f64> = HashMap::new();

    // 1. 用户自定义/已沉淀的主题关键词命中（严格词边界）
    for (topic, keywords) in &store.topic_keywords {
        let mut hits = 0usize;
        for kw in keywords {
            let kw_trimmed = kw.trim();
            if kw_trimmed.chars().count() >= 2 && contains_term_smart(&lower_text, kw_trimmed) {
                hits += 1;
            }
        }
        if hits > 0 {
            *topic_scores.entry(topic.clone()).or_insert(0.0) +=
                0.45 + 0.18 * (hits as f64).min(3.0);
        }
    }

    // 1b. 正文或标题直接提及候选瀑布流名（严格词边界，彻底杜绝 AI 命中 email / Go 命中 Google）
    let mut direct_matched_streams: BTreeSet<String> = BTreeSet::new();
    for (stream, _) in stream_vecs {
        let name = stream.trim();
        if name.chars().count() >= 2 && contains_term_smart(&lower_text, name) {
            let entry = topic_scores.entry(name.to_string()).or_insert(0.0);
            *entry = entry.max(0.82);
            direct_matched_streams.insert(name.to_string());
        }
    }

    // 2~4. 基于已缓存向量的纯内存语义匹配（零重复 Embedding 推理）
    if effective_chars >= 6 {
        if let Some(q_vec) = note_vec.filter(|v| !v.is_empty()) {
            // 2. 用户历史纠偏样本向量原型相似度（正样本增强 + 负样本惩罚）
            for (pos_topics, neg_topics, sample_vec) in correction_vecs {
                if sample_vec.len() != q_vec.len() {
                    continue;
                }
                let sim = cosine_similarity(q_vec, sample_vec);
                if sim >= topic_infer_threshold {
                    for t in pos_topics {
                        let entry = topic_scores.entry(t.clone()).or_insert(0.0);
                        *entry = entry.max(sim * 1.25);
                    }
                    for nt in neg_topics {
                        let pen = negative_penalties.entry(nt.clone()).or_insert(0.0);
                        *pen = pen.max(sim * 0.45);
                    }
                }
            }

            // 3. 已有瀑布流内笔记的黄金语义质心匹配（优先采用自适应校准阈值）
            let centroid_threshold = centroid_threshold_override
                .unwrap_or(if is_dense_semantic { 0.52 } else { 0.20 });
            for (topic, centroid) in topic_centroids {
                if is_placeholder_topic(topic) || centroid.len() != q_vec.len() {
                    continue;
                }
                let sim = cosine_similarity(q_vec, centroid);
                if sim >= centroid_threshold {
                    let entry = topic_scores.entry(topic.clone()).or_insert(0.0);
                    *entry = entry.max(sim * 1.15);
                }
            }

            // 4. 零样本语义匹配用户已创建/固定的瀑布流名称（即使流里暂时还是空的）
            let mut zero_shot_scored: Vec<(String, f64)> = Vec::new();
            let zero_shot_floor = centroid_threshold_override
                .map(|c| (c - 0.06).max(if is_dense_semantic { 0.44 } else { 0.16 }))
                .unwrap_or(if is_dense_semantic { 0.46 } else { 0.18 });
            for (stream, stream_vec) in stream_vecs {
                let name = stream.trim();
                if name.is_empty()
                    || direct_matched_streams.contains(name)
                    || stream_vec.len() != q_vec.len()
                {
                    continue;
                }
                let sim = cosine_similarity(q_vec, stream_vec);
                if sim >= zero_shot_floor {
                    zero_shot_scored.push((name.to_string(), sim));
                }
            }
            zero_shot_scored.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(&b.0))
            });
            if let Some((best_name, best_sim)) = zero_shot_scored.first() {
                // 零样本流名要求明确高过底线，或领先第二名有清晰间隔
                let second_sim = zero_shot_scored.get(1).map(|x| x.1).unwrap_or(0.0);
                let has_clear_lead = *best_sim >= zero_shot_floor + 0.06 || (*best_sim - second_sim) >= 0.04;
                if has_clear_lead {
                    let entry = topic_scores.entry(best_name.clone()).or_insert(0.0);
                    *entry = entry.max(*best_sim * 1.05);
                }
            }
        }
    }

    // 应用负样本纠偏惩罚（避免反复塞进用户刚移出的错流）
    for (neg_topic, penalty) in negative_penalties {
        if let Some(score) = topic_scores.get_mut(&neg_topic) {
            *score = (*score - penalty).max(0.0);
        }
    }

    let final_floor = if is_dense_semantic { 0.46 } else { 0.18 };
    let mut ranked: Vec<(String, f64)> = topic_scores
        .into_iter()
        .filter(|(_, score)| *score >= final_floor)
        .collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    // 单流极简原则：最多归入 1 个最高分主瀑布流
    let mut raw_topics = Vec::new();
    if let Some((first, _)) = ranked.first() {
        raw_topics.push(first.clone());
    }
    let mut normalized = normalize_topics(&raw_topics, store);
    normalized.truncate(1);
    normalized
}

/// 当用户手动修改并锁定某篇笔记的主题时，记录为纠偏学习样本并沉淀关键词（兼容旧签名）
pub fn record_user_correction(
    store: &mut TaxonomyStore,
    note_id: &str,
    title: &str,
    body: &str,
    topics: &[String],
) {
    record_user_correction_with_removed(store, note_id, title, body, topics, &[]);
}

/// 当用户手动调整笔记归属时，同时沉淀正样本流、被移出的负样本流，以及高质量 `topic_keywords`
pub fn record_user_correction_with_removed(
    store: &mut TaxonomyStore,
    note_id: &str,
    title: &str,
    body: &str,
    topics: &[String],
    removed_topics: &[String],
) {
    let canonical: Vec<String> = normalize_topics(topics, store)
        .into_iter()
        .filter(|t| !is_placeholder_topic(t))
        .collect();
    let canonical_set: HashSet<&str> = canonical.iter().map(String::as_str).collect();
    let removed_clean: Vec<String> = normalize_topics(removed_topics, store)
        .into_iter()
        .filter(|t| !is_placeholder_topic(t) && !canonical_set.contains(t.as_str()))
        .collect();

    if canonical.is_empty() && removed_clean.is_empty() {
        return;
    }
    let clean_body = body.trim();
    if clean_body.is_empty() && is_placeholder_topic(title) {
        return;
    }

    // 提炼本篇高区分度词项，自动沉淀进 `topic_keywords` 并从被移除流中剔除冲突词
    let extracted_kws = extract_distinctive_keywords_for_correction(title, clean_body, 3);
    if !extracted_kws.is_empty() {
        for neg_topic in &removed_clean {
            if let Some(existing) = store.topic_keywords.get_mut(neg_topic) {
                existing.retain(|kw| {
                    !extracted_kws
                        .iter()
                        .any(|ek| ek.eq_ignore_ascii_case(kw))
                });
                if existing.is_empty() {
                    store.topic_keywords.remove(neg_topic);
                }
            }
        }
        // 仅当目标流唯一且明确时向其沉淀关键词，避免多流笔记把跨领域词污染到无关流
        if canonical.len() == 1 {
            let target = &canonical[0];
            let entry = store.topic_keywords.entry(target.clone()).or_default();
            for kw in &extracted_kws {
                if kw.eq_ignore_ascii_case(target) {
                    continue;
                }
                if !entry.iter().any(|e| e.eq_ignore_ascii_case(kw)) {
                    entry.push(kw.clone());
                }
            }
            if entry.len() > 16 {
                let excess = entry.len() - 16;
                entry.drain(0..excess);
            }
        }
    }

    // 移除同一笔记的旧纠偏记录，避免重复堆叠
    store.corrections.retain(|c| c.note_id != note_id);
    let sample_text = truncate_chars(&format!("{} {}", title, clean_body), 300);
    store.corrections.push(TopicCorrection {
        note_id: note_id.to_string(),
        sample_text,
        topics: canonical,
        removed_topics: removed_clean,
        recorded_at: Local::now(),
    });

    // 控制纠偏样本上限为最近 200 条
    if store.corrections.len() > 200 {
        let excess = store.corrections.len() - 200;
        store.corrections.drain(0..excess);
    }
}

/// 从纠偏样本的标题与正文提炼高区分度关键词（过滤停用词、泛词、占位词与短数字）
fn extract_distinctive_keywords_for_correction(title: &str, body: &str, max_k: usize) -> Vec<String> {
    let stopwords: HashSet<&str> = [
        "的", "了", "和", "是", "在", "有", "我", "也", "就", "都", "要", "会", "这", "那", "不",
        "与", "及", "对", "将", "把", "为", "被", "从", "到", "中", "上", "下", "等", "一个",
        "需要", "进行", "可以", "通过", "使用", "支持", "实现", "问题", "方案", "记录", "笔记",
        "总结", "关于", "目前", "现在", "今天", "明天", "昨天", "大家", "一下", "一些", "如果",
        "因为", "所以", "但是", "然后", "或者", "以及", "已经", "还是", "没有", "不是", "这个",
        "那个", "什么", "怎么", "如何", "我们", "你们", "他们", "自己", "内容", "主要", "相关",
        "the", "and", "for", "with", "that", "this", "from", "are", "was", "were", "have", "has",
        "will", "can", "not", "but", "into", "about", "todo", "note", "http", "https", "www",
    ]
    .into_iter()
    .collect();

    let clean_title = if is_placeholder_topic(title) { "" } else { title };
    let clean_body = strip_non_semantic_markup(body);
    let mut scores: HashMap<String, usize> = HashMap::new();

    for (weight, text) in [(3usize, clean_title), (1usize, clean_body.as_str())] {
        for tok in tokenize_vec(text, false) {
            let t = tok.trim();
            let char_len = t.chars().count();
            if char_len < 2 || char_len > 16 {
                continue;
            }
            if !is_meaningful_topic_token(t) {
                continue;
            }
            if t.is_ascii() && char_len < 3 {
                continue;
            }
            let lower = t.to_lowercase();
            if stopwords.contains(lower.as_str())
                || is_placeholder_topic(t)
                || is_generic_topic_name(t)
            {
                continue;
            }
            *scores.entry(t.to_string()).or_insert(0) += weight;
        }
    }

    let mut ranked: Vec<(String, usize)> = scores.into_iter().filter(|(_, s)| *s >= 2).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().take(max_k).map(|(k, _)| k).collect()
}

/// 高性能扁平向量聚类结果（零文本拷贝，仅返回成员索引、代表样本索引与归一化质心）
#[derive(Debug, Clone)]
pub struct VectorCluster {
    pub member_indices: Vec<usize>,
    /// 距离最终质心 `dot_product` 最高的最多 15 个样本索引（供低 I/O 命名使用）
    pub representative_indices: Vec<usize>,
    /// 该簇的 L2 归一化质心向量（供后置语义去重与合并使用）
    pub centroid: Vec<f32>,
}

/// 已有稳定瀑布流的前置种子质心（供半监督重洗锚定已有健康流边界）
#[derive(Debug, Clone)]
pub struct SeedCentroid {
    /// L2 归一化后的质心向量（长度必须等于 dims）
    pub centroid: Vec<f32>,
    /// 该稳定流的历史成员权重（用于初始化惯性，防少量噪声拉偏）
    pub weight: f64,
    /// 是否属于用户显式锚定流（置顶流 / 锁定流）；两个受保护质心绝不互相吞并
    pub protected: bool,
}

const MAX_CLUSTER_REPRESENTATIVES: usize = 15;
const MINI_BATCH_KMEANS_SWITCH_COUNT: usize = 800;

/// 根据单篇入簇相似度阈值推导簇质心合并阈值：
/// 质心经过簇内平均后噪声更低，同一大主题被拆成的子簇质心相似度明显高于单篇阈值，
/// 因此高于该阈值的两个质心应视为冗余拆簇并凝聚合并。
pub(crate) fn centroid_merge_threshold(similarity_threshold: f64) -> f64 {
    if similarity_threshold >= 0.45 {
        (similarity_threshold + 0.16).clamp(0.74, 0.86)
    } else {
        (similarity_threshold * 2.2).clamp(0.42, 0.72)
    }
}

/// 基于连续扁平 L2 归一化向量矩阵的快速离线聚类（无先验种子，保持向后兼容）。
pub fn auto_cluster_vectors(
    vectors: &[f32],
    dims: usize,
    count: usize,
    similarity_threshold: f64,
    target_min_k: usize,
    target_max_k: usize,
) -> Vec<VectorCluster> {
    auto_cluster_vectors_with_seeds(
        vectors,
        dims,
        count,
        similarity_threshold,
        target_min_k,
        target_max_k,
        &[],
    )
}

/// 支持已有稳定流先验种子质心的快速半监督聚类：
/// - `vectors` 按行连续存储，第 `i` 个向量为 `&vectors[i * dims..(i + 1) * dims]`；
/// - `seeds` 为已去重的健康稳定流/置顶流质心，赋予每个稳定流专属初始化座位，避免重洗无端打散或混编；
/// - `count <= 800`：种子预热贪心球面聚类 + 受保护质心凝聚去重；超 `target_max_k` 时二次球面 K-Means 收敛；
/// - `count > 800`：先验种子 + 最远点补齐初始化 + 球面 Mini-Batch K-Means + 受保护质心凝聚去重。
pub fn auto_cluster_vectors_with_seeds(
    vectors: &[f32],
    dims: usize,
    count: usize,
    similarity_threshold: f64,
    target_min_k: usize,
    target_max_k: usize,
    seeds: &[SeedCentroid],
) -> Vec<VectorCluster> {
    if dims == 0 || count < 2 || vectors.len() < count.saturating_mul(dims) {
        return Vec::new();
    }

    let max_k = target_max_k.max(1);
    let min_k = target_min_k.min(max_k).max(1);

    let mut valid_indices: Vec<usize> = Vec::with_capacity(count);
    for i in 0..count {
        let v = vec_slice(vectors, dims, i);
        if dot_product(v, v) > 1e-10 {
            valid_indices.push(i);
        }
    }
    if valid_indices.len() < 2 {
        return Vec::new();
    }

    let mut clean_seeds: Vec<SeedCentroid> = Vec::with_capacity(seeds.len().min(max_k));
    for s in seeds.iter().take(max_k) {
        if s.centroid.len() != dims {
            continue;
        }
        let mut c = s.centroid.clone();
        if dot_product(&c, &c) <= 1e-10 {
            continue;
        }
        l2_normalize(&mut c);
        clean_seeds.push(SeedCentroid {
            centroid: c,
            weight: s.weight.max(1.0),
            protected: s.protected,
        });
    }

    if count <= MINI_BATCH_KMEANS_SWITCH_COUNT {
        cluster_small_greedy_with_cap(
            vectors,
            dims,
            &valid_indices,
            similarity_threshold,
            min_k,
            max_k,
            &clean_seeds,
        )
    } else {
        cluster_large_spherical_minibatch_kmeans(
            vectors,
            dims,
            count,
            &valid_indices,
            similarity_threshold,
            min_k,
            max_k,
            &clean_seeds,
        )
    }
}

#[inline]
fn vec_slice(vectors: &[f32], dims: usize, idx: usize) -> &[f32] {
    let start = idx * dims;
    &vectors[start..start + dims]
}

fn build_vector_clusters_from_assignments(
    vectors: &[f32],
    dims: usize,
    mut members_per_cluster: Vec<Vec<usize>>,
) -> Vec<VectorCluster> {
    let mut clusters = Vec::with_capacity(members_per_cluster.len());
    let mut centroid = vec![0.0f32; dims];

    for members in members_per_cluster.drain(..) {
        if members.len() < 2 {
            continue;
        }
        centroid.fill(0.0);
        for &idx in &members {
            let v = vec_slice(vectors, dims, idx);
            for (c, &x) in centroid.iter_mut().zip(v.iter()) {
                *c += x;
            }
        }
        l2_normalize(&mut centroid);

        let representative_indices = select_top_representatives(vectors, dims, &members, &centroid);
        clusters.push(VectorCluster {
            member_indices: members,
            representative_indices,
            centroid: centroid.clone(),
        });
    }

    clusters.sort_by(|a, b| {
        b.member_indices
            .len()
            .cmp(&a.member_indices.len())
            .then_with(|| a.member_indices.first().cmp(&b.member_indices.first()))
    });
    clusters
}

fn select_top_representatives(
    vectors: &[f32],
    dims: usize,
    members: &[usize],
    centroid: &[f32],
) -> Vec<usize> {
    let mut scored: Vec<(usize, f64)> = members
        .iter()
        .map(|&idx| (idx, dot_product(vec_slice(vectors, dims, idx), centroid)))
        .collect();
    let cmp_desc = |a: &(usize, f64), b: &(usize, f64)| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    };

    if scored.len() > MAX_CLUSTER_REPRESENTATIVES {
        scored.select_nth_unstable_by(MAX_CLUSTER_REPRESENTATIVES - 1, cmp_desc);
        scored.truncate(MAX_CLUSTER_REPRESENTATIVES);
    }
    scored.sort_by(cmp_desc);
    scored.into_iter().map(|(idx, _)| idx).collect()
}

fn cluster_small_greedy_with_cap(
    vectors: &[f32],
    dims: usize,
    valid_indices: &[usize],
    similarity_threshold: f64,
    min_k: usize,
    max_k: usize,
    seeds: &[SeedCentroid],
) -> Vec<VectorCluster> {
    let mut cluster_sums: Vec<f32> = Vec::with_capacity(seeds.len() * dims);
    let mut cluster_centroids: Vec<f32> = Vec::with_capacity(seeds.len() * dims);
    let mut cluster_members: Vec<Vec<usize>> = Vec::with_capacity(seeds.len());
    let mut cluster_protected: Vec<bool> = Vec::with_capacity(seeds.len());

    // 先用已有稳定流种子质心按历史权重预热簇中心，消除扫描顺序与首条噪声对健康老流的拉偏
    for seed in seeds {
        let w = (seed.weight.clamp(1.0, 12.0)) as f32;
        for &x in &seed.centroid {
            cluster_sums.push(x * w);
        }
        cluster_centroids.extend_from_slice(&seed.centroid);
        cluster_members.push(Vec::new());
        cluster_protected.push(seed.protected);
    }

    // 若样本量较大且贪心簇数过度爆炸（最坏 O(N^2) 退化），提前切入球面 Mini-Batch K-Means
    let greedy_cluster_cap = max_k.saturating_mul(6).max(128);
    let mut hit_greedy_cap = false;

    for &idx in valid_indices {
        let v = vec_slice(vectors, dims, idx);
        let num_clusters = cluster_members.len();
        let mut best_cluster: Option<(usize, f64)> = None;

        for c_idx in 0..num_clusters {
            let c_vec = vec_slice(&cluster_centroids, dims, c_idx);
            let sim = dot_product(v, c_vec);
            if sim >= similarity_threshold
                && best_cluster.map(|(_, best)| sim > best).unwrap_or(true)
            {
                best_cluster = Some((c_idx, sim));
            }
        }

        if let Some((c_idx, _)) = best_cluster {
            cluster_members[c_idx].push(idx);
            let start = c_idx * dims;
            let sum_slice = &mut cluster_sums[start..start + dims];
            for (s, &x) in sum_slice.iter_mut().zip(v.iter()) {
                *s += x;
            }
            let centroid_slice = &mut cluster_centroids[start..start + dims];
            centroid_slice.copy_from_slice(sum_slice);
            l2_normalize(centroid_slice);
        } else {
            if valid_indices.len() > 256 && num_clusters >= greedy_cluster_cap {
                hit_greedy_cap = true;
                break;
            }
            cluster_sums.extend_from_slice(v);
            let start = cluster_centroids.len();
            cluster_centroids.extend_from_slice(v);
            l2_normalize(&mut cluster_centroids[start..start + dims]);
            cluster_members.push(vec![idx]);
            cluster_protected.push(false);
        }
    }

    if hit_greedy_cap {
        return cluster_large_spherical_minibatch_kmeans(
            vectors,
            dims,
            valid_indices.len(),
            valid_indices,
            similarity_threshold,
            min_k,
            max_k,
            seeds,
        );
    }

    // 保留非单点簇，低频孤立噪声与未吸纳够成员的空种子不生成碎片主题
    let mut multi_clusters: Vec<(usize, Vec<usize>, bool)> = cluster_members
        .into_iter()
        .enumerate()
        .filter(|(_, m)| m.len() >= 2)
        .map(|(c_idx, m)| (c_idx, m, cluster_protected[c_idx]))
        .collect();

    if multi_clusters.is_empty() {
        return Vec::new();
    }

    let merge_threshold = centroid_merge_threshold(similarity_threshold);

    if multi_clusters.len() <= max_k {
        // 对贪心扫描产生的多点簇做一次质心加权凝聚去重，消除输入顺序造成的近义拆簇
        let mut raw_centroids = Vec::with_capacity(multi_clusters.len() * dims);
        let mut raw_weights = Vec::with_capacity(multi_clusters.len());
        let mut raw_protected = Vec::with_capacity(multi_clusters.len());
        let mut non_noise_indices = Vec::new();
        for (_c_idx, members, prot) in &multi_clusters {
            // 用真实成员向量重算精确质心（剥离预热先验伪样本），避免小簇质心偏移
            let mut exact_c = vec![0.0f32; dims];
            for &m_idx in members {
                let v = vec_slice(vectors, dims, m_idx);
                for (dst, &x) in exact_c.iter_mut().zip(v.iter()) {
                    *dst += x;
                }
            }
            l2_normalize(&mut exact_c);
            raw_centroids.extend_from_slice(&exact_c);
            raw_weights.push(members.len() as f64);
            raw_protected.push(*prot);
            non_noise_indices.extend_from_slice(members);
        }
        let merged_centroids = deduplicate_centroids_weighted_protected(
            &raw_centroids,
            &raw_weights,
            &raw_protected,
            dims,
            min_k.min(multi_clusters.len()),
            merge_threshold,
        );
        let merged_k = merged_centroids.len() / dims;
        if merged_k < multi_clusters.len() && merged_k > 0 {
            let mut members_per_cluster: Vec<Vec<usize>> = vec![Vec::new(); merged_k];
            for idx in non_noise_indices {
                let v = vec_slice(vectors, dims, idx);
                let best_c = nearest_centroid(v, &merged_centroids, dims, merged_k);
                members_per_cluster[best_c].push(idx);
            }
            return build_vector_clusters_from_assignments(vectors, dims, members_per_cluster);
        }

        let mut out = Vec::with_capacity(multi_clusters.len());
        for (pos, (_c_idx, members, _prot)) in multi_clusters.into_iter().enumerate() {
            let centroid = vec_slice(&raw_centroids, dims, pos);
            let representative_indices =
                select_top_representatives(vectors, dims, &members, centroid);
            out.push(VectorCluster {
                member_indices: members,
                representative_indices,
                centroid: centroid.to_vec(),
            });
        }
        out.sort_by(|a, b| {
            b.member_indices
                .len()
                .cmp(&a.member_indices.len())
                .then_with(|| a.member_indices.first().cmp(&b.member_indices.first()))
        });
        return out;
    }

    // 非单点簇数超过 max_k：优先保留受保护大簇质心，再从其余大簇质心中用确定性最远点选 k 个种子，跑二次球面 K-Means 收敛
    multi_clusters.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| b.1.len().cmp(&a.1.len()))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut non_noise_indices: Vec<usize> = Vec::new();
    let mut seed_pool: Vec<f32> = Vec::with_capacity(multi_clusters.len() * dims);
    let mut initial_protected_centroids: Vec<f32> = Vec::new();
    let mut initial_protected_count = 0usize;
    for (c_idx, members, prot) in &multi_clusters {
        non_noise_indices.extend_from_slice(members);
        let c_slice = vec_slice(&cluster_centroids, dims, *c_idx);
        seed_pool.extend_from_slice(c_slice);
        if *prot && initial_protected_count < max_k {
            initial_protected_centroids.extend_from_slice(c_slice);
            initial_protected_count += 1;
        }
    }

    let pool_count = multi_clusters.len();
    let target_k = (((non_noise_indices.len() as f64).sqrt() / 1.5).round() as usize)
        .max(initial_protected_count)
        .clamp(min_k, max_k)
        .min(pool_count)
        .min((non_noise_indices.len() / 2).max(1))
        .max(1);

    let mut centroids = deterministic_farthest_point_seeds_extending(
        &initial_protected_centroids,
        &seed_pool,
        dims,
        &(0..pool_count).collect::<Vec<_>>(),
        target_k,
    );
    let k = centroids.len() / dims;
    let mut centroid_protected = vec![false; k];
    for p in centroid_protected.iter_mut().take(initial_protected_count.min(k)) {
        *p = true;
    }

    let mut sums = vec![0.0f32; k * dims];
    let mut counts = vec![0usize; k];
    let mut assignments = vec![0usize; non_noise_indices.len()];

    for _iter in 0..10 {
        sums.fill(0.0);
        counts.fill(0);
        let mut changed = false;

        for (pos, &idx) in non_noise_indices.iter().enumerate() {
            let v = vec_slice(vectors, dims, idx);
            let best_c = nearest_centroid(v, &centroids, dims, k);
            if assignments[pos] != best_c {
                assignments[pos] = best_c;
                changed = true;
            }
            counts[best_c] += 1;
            let s_slice = &mut sums[best_c * dims..(best_c + 1) * dims];
            for (s, &x) in s_slice.iter_mut().zip(v.iter()) {
                *s += x;
            }
        }

        for c in 0..k {
            if counts[c] > 0 {
                let start = c * dims;
                let dst = &mut centroids[start..start + dims];
                dst.copy_from_slice(&sums[start..start + dims]);
                l2_normalize(dst);
            }
        }

        if !changed {
            break;
        }
    }

    // 剔除空簇并按成员权重凝聚合并过近质心，避免强行拆出近义簇（两个受保护锚定质心不互相吞并）
    let mut active_raw = Vec::with_capacity(k * dims);
    let mut active_weights = Vec::with_capacity(k);
    let mut active_protected = Vec::with_capacity(k);
    for c in 0..k {
        if counts[c] >= 2 {
            active_raw.extend_from_slice(vec_slice(&centroids, dims, c));
            active_weights.push(counts[c] as f64);
            active_protected.push(centroid_protected[c]);
        }
    }
    let active_centroids = if !active_weights.is_empty() {
        deduplicate_centroids_weighted_protected(
            &active_raw,
            &active_weights,
            &active_protected,
            dims,
            min_k.min(active_weights.len()),
            merge_threshold,
        )
    } else {
        centroids
    };
    let final_k = active_centroids.len() / dims;
    if final_k == 0 {
        return Vec::new();
    }

    let mut members_per_cluster: Vec<Vec<usize>> = vec![Vec::new(); final_k];
    for &idx in &non_noise_indices {
        let v = vec_slice(vectors, dims, idx);
        let best_c = nearest_centroid(v, &active_centroids, dims, final_k);
        members_per_cluster[best_c].push(idx);
    }

    build_vector_clusters_from_assignments(vectors, dims, members_per_cluster)
}

#[allow(clippy::too_many_arguments)]
fn cluster_large_spherical_minibatch_kmeans(
    vectors: &[f32],
    dims: usize,
    count: usize,
    valid_indices: &[usize],
    similarity_threshold: f64,
    min_k: usize,
    max_k: usize,
    seeds: &[SeedCentroid],
) -> Vec<VectorCluster> {
    let valid_len = valid_indices.len();
    let raw_k = ((count as f64).sqrt() / 2.0).round() as usize;
    let seed_count = seeds.len().min(max_k);
    // 保证每个已通过预去重的稳定流都拥有独立质心座位，不因 raw_k 偏小而被硬挤进相邻大簇
    let target_k = raw_k
        .max(seed_count)
        .clamp(min_k, max_k)
        .min((valid_len / 2).max(1))
        .max(1);

    // 1. 先载入稳定流先验种子质心，再按需用确定性最远点采样补足剩余新簇种子
    let init_seed_k = seed_count.min(target_k);
    let mut initial_seed_flat = Vec::with_capacity(init_seed_k * dims);
    for s in seeds.iter().take(init_seed_k) {
        initial_seed_flat.extend_from_slice(&s.centroid);
    }

    let pool_cap = (target_k * 16).min(valid_len);
    let mut pool_indices = Vec::with_capacity(pool_cap);
    if pool_cap == valid_len {
        pool_indices.extend_from_slice(valid_indices);
    } else {
        for p in 0..pool_cap {
            let pos = (p * valid_len) / pool_cap;
            pool_indices.push(valid_indices[pos]);
        }
    }

    let mut centroids = deterministic_farthest_point_seeds_extending(
        &initial_seed_flat,
        vectors,
        dims,
        &pool_indices,
        target_k,
    );
    let k = centroids.len() / dims;
    if k == 0 {
        return Vec::new();
    }

    let mut centroid_protected = vec![false; k];
    let mut cluster_counts = vec![1u32; k];
    for c in 0..init_seed_k.min(k) {
        centroid_protected[c] = seeds[c].protected;
        // 给稳定流种子赋予适度先验惯性，防止首个随机 mini-batch 拉偏稳定流质心
        cluster_counts[c] = (seeds[c].weight.clamp(2.0, 16.0).round() as u32).max(2);
    }

    // 2. 确定性 Fisher-Yates 洗牌 + 球面 Mini-Batch K-Means（消除时间排序偏斜并保证 >14,336 篇也能全量覆盖）
    let mut shuffled_indices = valid_indices.to_vec();
    let mut rng_state: u64 = 0x9e37_79b9_7f4a_7c15 ^ (valid_len as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    for i in (1..shuffled_indices.len()).rev() {
        rng_state = rng_state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        let j = (z as usize) % (i + 1);
        shuffled_indices.swap(i, j);
    }

    let batch_size = 1024usize.min(valid_len);
    let min_full_pass_iters = (valid_len + batch_size - 1) / batch_size;
    let iters = min_full_pass_iters.clamp(14, 48);
    let mut hit_counts = vec![0u32; k];
    let mut batch_sums = vec![0.0f32; k * dims];
    let mut batch_counts = vec![0u32; k];

    for iter in 0..iters {
        batch_sums.fill(0.0);
        batch_counts.fill(0);

        let start_pos = (iter * batch_size) % valid_len;
        for step in 0..batch_size {
            let idx = shuffled_indices[(start_pos + step) % valid_len];
            let v = vec_slice(vectors, dims, idx);
            let best_c = nearest_centroid(v, &centroids, dims, k);
            batch_counts[best_c] = batch_counts[best_c].saturating_add(1);
            let sum_slice = &mut batch_sums[best_c * dims..(best_c + 1) * dims];
            for (dst, &x) in sum_slice.iter_mut().zip(v.iter()) {
                *dst += x;
            }
        }

        for c in 0..k {
            let bc = batch_counts[c];
            if bc == 0 {
                continue;
            }
            hit_counts[c] = hit_counts[c].saturating_add(bc);
            let prev = cluster_counts[c];
            let new_total = prev.saturating_add(bc);
            let keep = (prev as f32) / (new_total as f32);
            let inv_total = 1.0f32 / (new_total as f32);
            let start = c * dims;
            let c_slice = &mut centroids[start..start + dims];
            let s_slice = &batch_sums[start..start + dims];
            for (dst, &sum_x) in c_slice.iter_mut().zip(s_slice.iter()) {
                *dst = *dst * keep + sum_x * inv_total;
            }
            l2_normalize(c_slice);
            cluster_counts[c] = new_total;
        }
    }

    // 3. 过滤空质心，再按真实累计权重凝聚合并过近质心，让簇数随真实语义密度自然收敛（保护锚定流不互相吞并）
    let merge_threshold = centroid_merge_threshold(similarity_threshold);
    let mut non_empty_centroids = Vec::with_capacity(k * dims);
    let mut non_empty_weights = Vec::with_capacity(k);
    let mut non_empty_protected = Vec::with_capacity(k);
    for c in 0..k {
        if hit_counts[c] > 0 {
            non_empty_centroids.extend_from_slice(vec_slice(&centroids, dims, c));
            non_empty_weights.push(hit_counts[c] as f64);
            non_empty_protected.push(centroid_protected[c]);
        }
    }
    let active_centroids = if non_empty_weights.is_empty() {
        let fallback_weights = vec![1.0f64; k];
        deduplicate_centroids_weighted_protected(
            &centroids,
            &fallback_weights,
            &centroid_protected,
            dims,
            min_k.min(k),
            merge_threshold,
        )
    } else {
        deduplicate_centroids_weighted_protected(
            &non_empty_centroids,
            &non_empty_weights,
            &non_empty_protected,
            dims,
            min_k.min(non_empty_weights.len()),
            merge_threshold,
        )
    };
    let final_k = active_centroids.len() / dims;
    if final_k == 0 {
        return Vec::new();
    }

    // 4. 一次全量分配到最终质心并选出每个簇的 Top 15 代表样本
    let mut members_per_cluster: Vec<Vec<usize>> = vec![Vec::new(); final_k];
    for &idx in valid_indices {
        let v = vec_slice(vectors, dims, idx);
        let best_c = nearest_centroid(v, &active_centroids, dims, final_k);
        members_per_cluster[best_c].push(idx);
    }

    build_vector_clusters_from_assignments(vectors, dims, members_per_cluster)
}

/// 在已有先验种子 `initial_seeds` 的基础上，用确定性最远点采样从 `pool_indices` 补足至 `k` 个质心
fn deterministic_farthest_point_seeds_extending(
    initial_seeds: &[f32],
    vectors: &[f32],
    dims: usize,
    pool_indices: &[usize],
    k: usize,
) -> Vec<f32> {
    if k == 0 || dims == 0 {
        return Vec::new();
    }
    let init_k = (initial_seeds.len() / dims).min(k);
    let mut centroids = Vec::with_capacity(k * dims);
    for c in 0..init_k {
        let start = centroids.len();
        centroids.extend_from_slice(vec_slice(initial_seeds, dims, c));
        l2_normalize(&mut centroids[start..start + dims]);
    }
    if init_k >= k || pool_indices.is_empty() {
        return centroids;
    }

    let mut chosen = vec![false; pool_indices.len()];
    let mut max_sim_to_seeds = vec![f64::NEG_INFINITY; pool_indices.len()];

    if init_k == 0 {
        // 无先验种子时，第一个种子固定取 pool[0]，保证完全确定性
        chosen[0] = true;
        let first_start = centroids.len();
        centroids.extend_from_slice(vec_slice(vectors, dims, pool_indices[0]));
        l2_normalize(&mut centroids[first_start..first_start + dims]);
    } else {
        // 先计算候选池到所有已有先验种子的最大相似度，确保补采的新种子远离已有稳定流
        for (p, &idx) in pool_indices.iter().enumerate() {
            let v = vec_slice(vectors, dims, idx);
            let mut best = f64::NEG_INFINITY;
            for c in 0..init_k {
                let sim = dot_product(v, vec_slice(&centroids, dims, c));
                if sim > best {
                    best = sim;
                }
            }
            max_sim_to_seeds[p] = best;
        }
    }

    let current_k = centroids.len() / dims;
    let remaining_target = k.min(current_k.saturating_add(pool_indices.len()));

    for seed_no in current_k..remaining_target {
        // 仅当上一步刚从 pool 新增了种子（或无先验种子刚放入 pool[0]）时，用最新种子更新 max_sim_to_seeds
        if seed_no > init_k {
            let last_seed = vec_slice(&centroids, dims, seed_no - 1);
            for (p, &idx) in pool_indices.iter().enumerate() {
                if chosen[p] {
                    continue;
                }
                let sim = dot_product(vec_slice(vectors, dims, idx), last_seed);
                if sim > max_sim_to_seeds[p] {
                    max_sim_to_seeds[p] = sim;
                }
            }
        }

        let mut next_pool_pos: Option<(usize, f64)> = None;
        for (p, &cur) in max_sim_to_seeds.iter().enumerate() {
            if chosen[p] {
                continue;
            }
            if next_pool_pos.map(|(_, best)| cur < best).unwrap_or(true) {
                next_pool_pos = Some((p, cur));
            }
        }

        let Some((pick, _)) = next_pool_pos else {
            break;
        };
        chosen[pick] = true;
        let start = centroids.len();
        centroids.extend_from_slice(vec_slice(vectors, dims, pool_indices[pick]));
        l2_normalize(&mut centroids[start..start + dims]);
    }

    centroids
}

#[inline]
fn nearest_centroid(vec: &[f32], centroids: &[f32], dims: usize, k: usize) -> usize {
    let mut best_c = 0usize;
    let mut best_sim = f64::NEG_INFINITY;
    for c in 0..k {
        let sim = dot_product(vec, vec_slice(centroids, dims, c));
        if sim > best_sim {
            best_sim = sim;
            best_c = c;
        }
    }
    best_c
}

/// 按成员权重贪心凝聚合并最相似的质心对（支持 `protected` 锚定质心保护）：
/// 每轮优先合并 `dot_product` 最高且 >= `merge_threshold` 的一对质心，
/// 两个均带 `protected = true` 的锚定流质心绝不互相合并。
fn deduplicate_centroids_weighted_protected(
    centroids: &[f32],
    weights: &[f64],
    protected: &[bool],
    dims: usize,
    min_k: usize,
    merge_threshold: f64,
) -> Vec<f32> {
    let k = centroids.len() / dims;
    if k == 0 {
        return Vec::new();
    }
    let mut active: Vec<(Vec<f32>, f64, bool)> = (0..k)
        .map(|c| {
            let w = weights.get(c).copied().unwrap_or(1.0).max(1.0);
            let p = protected.get(c).copied().unwrap_or(false);
            (vec_slice(centroids, dims, c).to_vec(), w, p)
        })
        .collect();

    let floor_k = min_k.max(1);
    while active.len() > floor_k {
        let mut best_pair: Option<(usize, usize, f64)> = None;
        for i in 0..active.len() {
            for j in (i + 1)..active.len() {
                if active[i].2 && active[j].2 {
                    continue;
                }
                let sim = dot_product(&active[i].0, &active[j].0);
                if sim >= merge_threshold
                    && best_pair.map(|(_, _, best)| sim > best).unwrap_or(true)
                {
                    best_pair = Some((i, j, sim));
                }
            }
        }
        let Some((i, j, _)) = best_pair else {
            break;
        };
        let (merged_vec, merged_w, merged_p) = active.remove(j);
        let (dst_vec, dst_w, dst_p) = &mut active[i];
        let wi = *dst_w as f32;
        let wj = merged_w as f32;
        for (dst, &x) in dst_vec.iter_mut().zip(merged_vec.iter()) {
            *dst = *dst * wi + x * wj;
        }
        l2_normalize(dst_vec);
        *dst_w += merged_w;
        *dst_p = *dst_p || merged_p;
    }

    let mut flat = Vec::with_capacity(active.len() * dims);
    for (c, _, _) in active {
        flat.extend_from_slice(&c);
    }
    flat
}

/// 基于代表样本的 `title + summary` 跑停用词过滤 + `jieba` 词频，返回 `词1 · 词2` 聚类名称
pub fn name_cluster_from_samples(samples: &[&str]) -> String {
    let stopwords: BTreeSet<&str> = [
        "的", "了", "是", "在", "和", "与", "我", "你", "他", "她", "它", "这", "那", "有", "不",
        "就", "都", "也", "很", "要", "会", "可以", "一个", "我们", "你们", "他们", "进行", "使用",
        "通过", "支持", "实现", "以及", "关于", "记录", "笔记", "今天", "整理", "内容", "问题",
        "需要", "已经", "如果", "因为", "所以", "但是", "还是", "或者", "一些", "部分", "主要",
        "the", "and", "for", "with", "that", "this", "from", "are", "was", "have", "not", "but",
        "into", "about", "using", "based", "note", "notes", "todo", "http", "https",
    ]
    .into_iter()
    .collect();

    let mut doc_freq: BTreeMap<String, usize> = BTreeMap::new();
    let mut term_freq: BTreeMap<String, usize> = BTreeMap::new();

    for text in samples {
        let cleaned = strip_non_semantic_markup(text);
        let mut seen_in_doc = BTreeSet::new();
        for tok in tokenize_vec(&cleaned, false) {
            if !is_meaningful_topic_token(&tok)
                || stopwords.contains(tok.as_str())
                || is_placeholder_topic(&tok)
            {
                continue;
            }
            *term_freq.entry(tok.clone()).or_insert(0) += 1;
            if seen_in_doc.insert(tok.clone()) {
                *doc_freq.entry(tok).or_insert(0) += 1;
            }
        }
    }

    let mut ranked: Vec<(String, usize, usize)> = term_freq
        .into_iter()
        .map(|(t, tf)| {
            let df = *doc_freq.get(&t).unwrap_or(&1);
            (t, df, tf)
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    let top: Vec<String> = ranked.into_iter().take(2).map(|(t, _, _)| t).collect();
    if top.is_empty() {
        "自动聚类主题".to_string()
    } else {
        top.join(" · ")
    }
}

/// 判断是否为离线降级命名生成的机械拼接流名（`词1 · 词2`）
pub fn is_offline_compound_topic_name(name: &str) -> bool {
    name.contains('·')
}

/// 信息量较低的泛称或纯容器/形态词：重洗时不应被自动沿用（用户置顶/锁定流豁免），合并时优先让位给更具体的流名。
pub fn is_generic_topic_name(name: &str) -> bool {
    let clean = name.trim().trim_start_matches('#').trim();
    matches!(
        clean,
        "项目"
            | "实施"
            | "会议"
            | "记录"
            | "工作记录"
            | "笔记"
            | "文档"
            | "资料"
            | "工作"
            | "内容"
            | "方案"
            | "计划"
            | "总结"
            | "汇总"
            | "问题"
            | "沟通"
            | "整理"
            | "管理"
    )
}

/// 从具体项目/客户类瀑布流名中提取核心专有实体词（用于体检保护与跨流实体捞回）。
/// 例如：`"01 珂睿斯 AI 项目"` -> `Some("珂睿斯")`，`"远邦CRM项目"` -> `Some("远邦")`。
/// 仅在流名带有编号前缀或明确项目/客户后缀、且剥离后核心词不是通用业务泛词时触发，避免误捞。
pub fn extract_stream_core_entity(name: &str) -> Option<String> {
    let clean = name.trim().trim_start_matches('#').trim();
    if clean.is_empty()
        || is_placeholder_topic(clean)
        || is_offline_compound_topic_name(clean)
        || is_generic_topic_name(clean)
    {
        return None;
    }

    // 1. 剥离常见前导序号（如 `01 `、`02-`、`1.`、`[01]`）
    let mut s = clean;
    let mut had_number_prefix = false;
    let stripped_bracket = s
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .and_then(|(num, rest)| {
            if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                Some(rest.trim())
            } else {
                None
            }
        });
    if let Some(rest) = stripped_bracket {
        s = rest;
        had_number_prefix = true;
    } else {
        let digit_len = s
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digit_len > 0 && digit_len <= 3 {
            let after_digits = &s[digit_len..];
            let sep_trimmed = after_digits.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '.' | '、' | '-' | '_' | ':' | '：' | ')')
            });
            if sep_trimmed.len() < after_digits.len() && !sep_trimmed.is_empty() {
                s = sep_trimmed;
                had_number_prefix = true;
            }
        }
    }

    // 2. 剥离尾部项目/客户/技术修饰后缀，识别是否属于具体项目或客户流
    let project_suffixes = ["项目", "客户", "工程", "专项", "实施项目"];
    let aux_suffixes = ["AI", "ai", "Ai", "CRM", "crm", "ERP", "erp", "系统", "平台", "客服"];
    let mut had_project_suffix = false;
    loop {
        let before = s;
        s = s.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '/'));
        let mut matched = false;
        for suf in &project_suffixes {
            if let Some(rest) = s.strip_suffix(suf) {
                s = rest.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '/'));
                had_project_suffix = true;
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        if had_project_suffix || had_number_prefix {
            for suf in &aux_suffixes {
                if let Some(rest) = s.strip_suffix(suf) {
                    let trimmed = rest.trim_end_matches(|c: char| {
                        c.is_whitespace() || matches!(c, '-' | '_' | '/')
                    });
                    if !trimmed.is_empty() {
                        s = trimmed;
                        matched = true;
                        break;
                    }
                }
            }
        }
        if !matched || s == before {
            break;
        }
    }

    if !had_project_suffix && !had_number_prefix {
        return None;
    }

    let core = s.trim();
    if core.is_empty() || is_generic_topic_name(core) {
        return None;
    }
    let cjk_count = core.chars().filter(|&c| is_cjk(c)).count();
    let alnum_count = core.chars().filter(|c| c.is_ascii_alphanumeric()).count();
    if cjk_count < 2 && alnum_count < 3 {
        return None;
    }
    let core_lc = core.to_lowercase();
    const BROAD_DOMAIN_TERMS: &[&str] = &[
        "实施", "销售", "技术", "产品", "运营", "研发", "测试", "运维", "市场", "采购",
        "财务", "人力", "客服", "法务", "设计", "数据", "管理", "工作", "学习", "日常",
        "个人", "团队", "公司", "内部", "外部", "重点", "核心", "基础", "通用", "业务",
        "需求", "流程", "系统", "平台", "视频", "影视", "分镜", "制作", "漫剧", "提示词",
        "ai", "crm", "erp", "saas", "app", "web", "api", "llm", "mvp",
    ];
    if BROAD_DOMAIN_TERMS.contains(&core_lc.as_str()) {
        return None;
    }

    Some(core.to_string())
}

/// 剥离瀑布流名前导 1~2 位排序序号（如 `"01 珂睿斯 AI 项目"` -> `Some("珂睿斯AI项目")`、`"2. 产品设计"` -> `Some("产品设计")`），
/// 严格避开 4 位年份（如 `"2025年度计划"`）或正常数字专名，仅供体检生成默认不勾选的规范化建议。
pub fn strip_leading_sort_prefix(name: &str) -> Option<String> {
    let clean = name.trim().trim_start_matches('#').trim();
    if clean.is_empty() || is_placeholder_topic(clean) || is_offline_compound_topic_name(clean) {
        return None;
    }

    let mut rest_opt: Option<&str> = None;
    if let Some(after_l) = clean.strip_prefix('[') {
        if let Some((num, rest)) = after_l.split_once(']') {
            if !num.is_empty() && num.len() <= 2 && num.chars().all(|c| c.is_ascii_digit()) {
                let r = rest.trim();
                if !r.is_empty() {
                    rest_opt = Some(r);
                }
            }
        }
    } else {
        let digits = clean.bytes().take_while(|b| b.is_ascii_digit()).count();
        // 仅剥离 1~2 位排序编号，绝不误伤 4 位年份（2024/2025/2026）
        if (1..=2).contains(&digits) {
            let after = &clean[digits..];
            let trimmed = after.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '.' | '、' | '-' | '_' | ':' | '：' | ')')
            });
            if trimmed.len() < after.len() && !trimmed.is_empty() {
                rest_opt = Some(trimmed);
            }
        }
    }

    let rest = rest_opt?;
    // 压缩中英文混合中的多余空格（如 "珂睿斯 AI 项目" -> "珂睿斯AI项目"），保留纯英文词间空格
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let mut normalized = String::new();
    for (idx, tok) in tokens.iter().enumerate() {
        if idx > 0 {
            let prev_ascii = tokens[idx - 1]
                .chars()
                .last()
                .map(|c| c.is_ascii_alphanumeric())
                .unwrap_or(false);
            let curr_ascii = tok
                .chars()
                .next()
                .map(|c| c.is_ascii_alphanumeric())
                .unwrap_or(false);
            if prev_ascii && curr_ascii {
                normalized.push(' ');
            }
        }
        normalized.push_str(tok);
    }
    let normalized = normalized.trim().to_string();
    if normalized.is_empty() || normalized == clean || is_placeholder_topic(&normalized) {
        return None;
    }
    Some(normalized)
}

/// 执行用户自定义的确定性关键词规则（不经 AI，优先级仅次于用户手动标签）。
/// 返回 `(forced_include_topics, excluded_topics)`。
pub fn apply_keyword_rules(
    lower_text: &str,
    rules: &[TopicKeywordRule],
    max_topics: usize,
) -> (Vec<String>, HashSet<String>) {
    let mut includes: Vec<String> = Vec::new();
    let mut excludes: HashSet<String> = HashSet::new();
    if rules.is_empty() || lower_text.trim().is_empty() {
        return (includes, excludes);
    }

    for rule in rules {
        let kw = rule.keyword.trim();
        let topic = rule.topic.trim().trim_start_matches('#').trim();
        if kw.is_empty() || topic.is_empty() {
            continue;
        }
        if contains_term_smart(lower_text, kw) {
            match rule.mode {
                KeywordRuleMode::Exclude => {
                    excludes.insert(topic.to_string());
                }
                KeywordRuleMode::Include => {
                    if !includes.iter().any(|t| t == topic) {
                        includes.push(topic.to_string());
                    }
                }
            }
        }
    }

    // 若同一规则集中既命中 Include 又命中 Exclude，以 Exclude 为准（安全优先）
    // 单流极简原则：始终最多返回 1 个主瀑布流
    includes.retain(|t| !excludes.contains(t));
    let _ = max_topics;
    includes.truncate(1);
    (includes, excludes)
}

/// 判断一篇笔记是否属于极短纯文本随手记（统一单一事实源口径）：
/// 1. 排除代码块、纯图片/空白与多行结构化内容（>= 3 个非空语义行）；
/// 2. 先在保留换行时检测行结构，再剥离非语义标记与 Markdown 行首符号；
/// 3. 有效非空白语义字符数严格落在 `2..=11` 区间（含去重标题与正文），确保 12 字及以上自动升级云端精准归类。
pub fn is_short_casual_note(title: &str, body_or_excerpt: &str) -> bool {
    if body_or_excerpt.contains("```") || body_or_excerpt.contains("~~~") {
        return false;
    }

    static COMMENT_RE: OnceLock<Regex> = OnceLock::new();
    static MD_IMG_RE: OnceLock<Regex> = OnceLock::new();
    let comment_re =
        COMMENT_RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").expect("comment regex"));
    let img_re =
        MD_IMG_RE.get_or_init(|| Regex::new(r"!\[[^\]]*\]\([^)]+\)").expect("img regex"));

    // 保留原始换行结构统计非空语义行数（修复此前在 strip_non_semantic_markup 折叠换行后再 count lines 恒为 1 的 Bug）
    let without_comments = comment_re.replace_all(body_or_excerpt, "");
    let mut semantic_lines: Vec<String> = Vec::new();
    for raw_line in without_comments.lines() {
        let no_img = img_re.replace_all(raw_line, " ");
        let stripped = strip_markdown_prefix(&no_img);
        let cleaned = strip_non_semantic_markup(&stripped);
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            semantic_lines.push(trimmed.to_string());
            if semantic_lines.len() >= 3 {
                return false;
            }
        }
    }

    let body_clean = semantic_lines.join(" ");
    let body_chars = body_clean.chars().filter(|c| !c.is_whitespace()).count();

    let title_clean = if is_placeholder_topic(title) {
        String::new()
    } else {
        let no_img = img_re.replace_all(title, " ");
        strip_non_semantic_markup(&strip_markdown_prefix(&no_img))
    };
    let title_chars = title_clean.chars().filter(|c| !c.is_whitespace()).count();

    // 纯图片、空白或无有效语义正文/标题绝不算随手记
    if body_chars == 0 && title_chars == 0 {
        return false;
    }

    // 若正文已包含标题（常见于 auto_title 由正文首行派生），不重复累加
    let effective_chars = if title_chars == 0 || body_clean.contains(title_clean.trim()) {
        body_chars
    } else if body_chars == 0 || title_clean.contains(body_clean.trim()) {
        title_chars
    } else {
        title_chars + body_chars
    };

    (2..=11).contains(&effective_chars)
}

pub fn canonical_topic_key(name: &str) -> String {
    name.trim()
        .trim_start_matches('#')
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_' | '/' | '·' | '•' | '・'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn clean_topic_for_match(name: &str) -> String {
    name.trim()
        .trim_start_matches('#')
        .trim()
        .to_lowercase()
}

/// 检查 `short` 是否作为有意义的语义子串被 `long` 包含（如「项目」被「实施项目」包含），
/// 同时用 ASCII 词边界避免 `java` 误匹配 `javascript`。
pub(crate) fn is_subsumed_topic_name(short: &str, long: &str) -> bool {
    let s = clean_topic_for_match(short);
    let l = clean_topic_for_match(long);
    if s.is_empty() || l.is_empty() || s == l || s.len() >= l.len() {
        return false;
    }
    let cjk_count = s.chars().filter(|&c| is_cjk(c)).count();
    let alnum_count = s.chars().filter(|c| c.is_ascii_alphanumeric()).count();
    // 至少 2 个汉字，或至少 3 个 ASCII 字母数字，避免单字或超短缩写误合并
    if cjk_count < 2 && alnum_count < 3 {
        return false;
    }

    let s_starts_ascii = s
        .chars()
        .next()
        .map(|c| c.is_ascii_alphanumeric())
        .unwrap_or(false);
    let s_ends_ascii = s
        .chars()
        .last()
        .map(|c| c.is_ascii_alphanumeric())
        .unwrap_or(false);

    let mut search_start = 0usize;
    while let Some(rel) = l[search_start..].find(&s) {
        let start = search_start + rel;
        let end = start + s.len();
        let left_ok = !s_starts_ascii
            || l[..start]
                .chars()
                .next_back()
                .map(|c| !c.is_ascii_alphanumeric())
                .unwrap_or(true);
        let right_ok = !s_ends_ascii
            || l[end..]
                .chars()
                .next()
                .map(|c| !c.is_ascii_alphanumeric())
                .unwrap_or(true);
        if left_ok && right_ok {
            return true;
        }
        search_start = start + s.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
    }
    false
}

/// 离线降级命名（`词1 · 词2`）共享有效关键词段检测
fn shares_compound_topic_segment(a: &str, b: &str) -> bool {
    if !a.contains('·') && !b.contains('·') {
        return false;
    }
    let segs_a: BTreeSet<String> = a
        .split('·')
        .map(clean_topic_for_match)
        .filter(|s| s.chars().count() >= 2 && !is_placeholder_topic(s))
        .collect();
    if segs_a.is_empty() {
        return false;
    }
    b.split('·')
        .map(clean_topic_for_match)
        .filter(|s| s.chars().count() >= 2 && !is_placeholder_topic(s))
        .any(|seg| segs_a.contains(&seg))
}

fn pick_preferred_merged_name(
    name_a: &str,
    count_a: usize,
    name_b: &str,
    count_b: usize,
    protected: &HashSet<String>,
) -> String {
    let prot_a = protected.contains(name_a);
    let prot_b = protected.contains(name_b);
    if prot_a && !prot_b {
        return name_a.to_string();
    }
    if prot_b && !prot_a {
        return name_b.to_string();
    }

    let gen_a = is_generic_topic_name(name_a);
    let gen_b = is_generic_topic_name(name_b);
    if gen_a != gen_b {
        return if gen_a {
            name_b.to_string()
        } else {
            name_a.to_string()
        };
    }

    // 自然主题名优先于本地降级生成的 `词1 · 词2` 拼接名
    let comp_a = name_a.contains('·');
    let comp_b = name_b.contains('·');
    if comp_a != comp_b {
        return if comp_a {
            name_b.to_string()
        } else {
            name_a.to_string()
        };
    }

    // 两者都不是空泛词且存在包含关系时（如「产品需求」与「产品需求评审」），优先保留更简洁通用的短名
    if is_subsumed_topic_name(name_a, name_b) {
        return name_a.to_string();
    }
    if is_subsumed_topic_name(name_b, name_a) {
        return name_b.to_string();
    }

    if count_a != count_b {
        return if count_a > count_b {
            name_a.to_string()
        } else {
            name_b.to_string()
        };
    }

    // 完全平手时优先较短名称，最后按字典序保证确定性
    match name_a.chars().count().cmp(&name_b.chars().count()) {
        std::cmp::Ordering::Less => name_a.to_string(),
        std::cmp::Ordering::Greater => name_b.to_string(),
        std::cmp::Ordering::Equal => {
            if name_a <= name_b {
                name_a.to_string()
            } else {
                name_b.to_string()
            }
        }
    }
}

/// 命名后确定性去重与近义归并（作为 LLM Prompt 约束与本地降级命名的双重兜底）：
/// - 归一化等价名无条件合并（如「AI 项目」与「AI项目」）；
/// - 包含关系名（如「项目」与「实施项目」、「产品需求」与「产品需求评审」）结合质心相似度合并，
///   且当短名为泛称词时采用更宽松的语义校验确保不会并存；
/// - 离线复合关键词名（`词1 · 词2`）共享关键词段且语义接近时合并；
/// - 用户置顶或锁定的 `protected_names` 绝不被非受保护名称吞并，两个均受保护的主题绝不强行合并。
pub fn consolidate_cluster_names(
    names: &[String],
    centroids: &[&[f32]],
    member_counts: &[usize],
    similarity_threshold: f64,
    protected_names: &HashSet<String>,
) -> Vec<String> {
    let n = names.len();
    if n <= 1 {
        return names.to_vec();
    }

    struct NameGroup {
        name: String,
        centroid: Vec<f32>,
        weight: usize,
        cluster_indices: Vec<usize>,
    }

    let mut groups: Vec<NameGroup> = (0..n)
        .map(|i| NameGroup {
            name: names[i].clone(),
            centroid: centroids.get(i).map(|c| c.to_vec()).unwrap_or_default(),
            weight: member_counts.get(i).copied().unwrap_or(1).max(1),
            cluster_indices: vec![i],
        })
        .collect();

    let merge_thr = centroid_merge_threshold(similarity_threshold);
    let generic_subsumed_thr = (similarity_threshold * 0.45).clamp(0.10, 0.30);
    let regular_subsumed_thr = (merge_thr - 0.24).clamp(0.20, 0.54);
    let compound_overlap_thr = (merge_thr - 0.16).clamp(0.24, 0.62);
    let pure_vec_thr = (merge_thr + 0.06).min(0.88);

    loop {
        let mut best_merge: Option<(usize, usize, f64)> = None;

        for i in 0..groups.len() {
            for j in (i + 1)..groups.len() {
                let na = &groups[i].name;
                let nb = &groups[j].name;
                let both_protected = protected_names.contains(na) && protected_names.contains(nb);

                let key_same = canonical_topic_key(na) == canonical_topic_key(nb);
                if both_protected && !key_same {
                    continue;
                }

                let sim = if !groups[i].centroid.is_empty()
                    && groups[i].centroid.len() == groups[j].centroid.len()
                {
                    cosine_similarity(&groups[i].centroid, &groups[j].centroid)
                } else {
                    0.0
                };

                let merge_score = if key_same {
                    Some(2.0 + sim)
                } else if is_subsumed_topic_name(na, nb) || is_subsumed_topic_name(nb, na) {
                    let short = if is_subsumed_topic_name(na, nb) { na } else { nb };
                    let req = if is_generic_topic_name(short) {
                        generic_subsumed_thr
                    } else {
                        regular_subsumed_thr
                    };
                    if sim >= req {
                        Some(1.5 + sim)
                    } else {
                        None
                    }
                } else if shares_compound_topic_segment(na, nb) && sim >= compound_overlap_thr {
                    Some(1.2 + sim)
                } else if !both_protected && sim >= pure_vec_thr {
                    Some(sim)
                } else {
                    None
                };

                if let Some(score) = merge_score {
                    if best_merge.map(|(_, _, best)| score > best).unwrap_or(true) {
                        best_merge = Some((i, j, score));
                    }
                }
            }
        }

        let Some((i, j, _)) = best_merge else {
            break;
        };

        let right = groups.remove(j);
        let left = &mut groups[i];
        left.name = pick_preferred_merged_name(
            &left.name,
            left.weight,
            &right.name,
            right.weight,
            protected_names,
        );
        if !left.centroid.is_empty() && left.centroid.len() == right.centroid.len() {
            let wl = left.weight as f32;
            let wr = right.weight as f32;
            for (dst, &x) in left.centroid.iter_mut().zip(right.centroid.iter()) {
                *dst = *dst * wl + x * wr;
            }
            l2_normalize(&mut left.centroid);
        }
        left.weight = left.weight.saturating_add(right.weight);
        left.cluster_indices.extend(right.cluster_indices);
    }

    let mut resolved = names.to_vec();
    for g in groups {
        for idx in g.cluster_indices {
            resolved[idx] = g.name.clone();
        }
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_markdown_features_and_tags() {
        let body = "# 自动归类思考\n\n准备用 #Rust 和 #本地AI 解决分类熵增。\n- [ ] 跑通 FTS5\n```rust\nfn main() {}\n```\n参考 https://example.com";
        let a = analyze_body(body);
        assert_eq!(a.auto_title, "自动归类思考");
        assert!(a.has_code);
        assert!(a.has_todo);
        assert!(a.has_link);
        assert!(!a.has_image);
        assert!(a.inline_tags.contains(&"Rust".to_string()));
        assert!(a.inline_tags.contains(&"本地AI".to_string()));
    }

    #[test]
    fn auto_cluster_vectors_small_filters_noise_and_caps_topics() {
        // 1. 少量数据：3 个相似点 + 1 个正交噪声点，噪声不形成碎片簇
        let dims = 4;
        let mut flat = Vec::new();
        let raw = [
            [0.98f32, 0.19, 0.0, 0.0],
            [0.96, 0.28, 0.0, 0.0],
            [0.99, 0.14, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        for mut v in raw {
            l2_normalize(&mut v);
            flat.extend_from_slice(&v);
        }
        let clusters = auto_cluster_vectors(&flat, dims, 4, 0.7, 15, 50);
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].member_indices, vec![0, 1, 2]);
        assert_eq!(clusters[0].representative_indices.len(), 3);

        // 2. count <= 2000 但原始非单点簇数 > 50 时，自动收敛到 15..=50
        let dims2 = 96;
        let num_groups = 72usize;
        let per_group = 4usize;
        let total = num_groups * per_group;
        let mut flat2 = Vec::with_capacity(total * dims2);
        for g in 0..num_groups {
            for m in 0..per_group {
                let mut v = vec![0.0f32; dims2];
                v[g % dims2] = 1.0;
                v[(g * 7 + 3) % dims2] += 0.35;
                v[(g + m) % dims2] += 0.03;
                l2_normalize(&mut v);
                flat2.extend_from_slice(&v);
            }
        }
        let capped = auto_cluster_vectors(&flat2, dims2, total, 0.85, 15, 50);
        assert!(
            (15..=50).contains(&capped.len()),
            "expected 15..=50 clusters, got {}",
            capped.len()
        );
        for c in &capped {
            assert!(c.member_indices.len() >= 2);
            assert!(c.representative_indices.len() <= 15);
            assert!(!c.representative_indices.is_empty());
        }
    }

    #[test]
    fn auto_cluster_vectors_large_converges_between_15_and_50() {
        // 3,000 个合成向量（> 2000 触发球面 Mini-Batch K-Means），分布在 28 个正交主题上
        let dims = 64;
        let num_themes = 28usize;
        let count = 3000usize;
        let mut flat = Vec::with_capacity(count * dims);
        for i in 0..count {
            let theme = i % num_themes;
            let mut v = vec![0.0f32; dims];
            v[theme] = 1.0;
            v[(theme + 29) % dims] = 0.45;
            // 微小确定性扰动
            let jitter_dim = (i * 13 + 5) % dims;
            v[jitter_dim] += 0.08;
            l2_normalize(&mut v);
            flat.extend_from_slice(&v);
        }

        let clusters = auto_cluster_vectors(&flat, dims, count, 0.62, 15, 50);
        assert!(
            (15..=50).contains(&clusters.len()),
            "expected 15..=50 clusters, got {}",
            clusters.len()
        );
        let covered: usize = clusters.iter().map(|c| c.member_indices.len()).sum();
        assert!(covered >= count - 50, "covered={} count={}", covered, count);
        for c in &clusters {
            assert!(c.member_indices.len() >= 2);
            assert!(c.representative_indices.len() <= 15);
            assert!(!c.representative_indices.is_empty());
        }
    }

    #[test]
    fn name_cluster_from_samples_extracts_top_keywords() {
        let samples = [
            "Redis 缓存穿透与雪崩方案总结",
            "Redis 主从复制与缓存过期策略",
            "排查线上 Redis 缓存击穿问题",
        ];
        let name = name_cluster_from_samples(&samples);
        assert!(name.contains("redis") || name.contains("缓存"), "name={}", name);
        assert!(name.contains(" · "));
    }

    #[test]
    fn infer_topics_with_cached_vectors_uses_corrections_centroids_and_streams() {
        use crate::embedder::{Embedder, LocalLexicalEmbedder};

        let emb = LocalLexicalEmbedder::default();
        let store = TaxonomyStore::default();
        let analysis = analyze_body("讨论 Redis 缓存穿透与过期策略");
        let note_vec = emb.try_embed_document("缓存设计\n讨论 Redis 缓存穿透与过期策略").unwrap();

        let corr_vec = emb.try_embed_document("Redis 缓存雪崩和主从同步").unwrap();
        let correction_vecs = vec![(vec!["系统架构".to_string()], Vec::new(), corr_vec)];

        let stream_vecs = vec![
            ("买菜清单".to_string(), emb.try_embed_query("买菜清单").unwrap()),
            ("技术沉淀".to_string(), emb.try_embed_query("技术沉淀").unwrap()),
        ];

        let topics = infer_topics_with_cached_vectors_v2(
            "缓存设计",
            "讨论 Redis 缓存穿透与过期策略",
            &analysis,
            &store,
            emb.is_dense_semantic(),
            emb.topic_infer_threshold(),
            None,
            Some(&note_vec),
            &correction_vecs,
            &stream_vecs,
            &HashMap::new(),
        );
        assert_eq!(topics, vec!["系统架构".to_string()], "topics={:?}", topics);

        // 当 note_vec 为 None 时（如远端异步新建跳过同步向量化），正文直接提及流名仍能命中且严格单流
        let analysis_direct = analyze_body("今天去买菜清单：牛奶、鸡蛋、面包");
        let direct_topics = infer_topics_with_cached_vectors_v2(
            "日常",
            "今天去买菜清单：牛奶、鸡蛋、面包",
            &analysis_direct,
            &store,
            true,
            0.56,
            None,
            None,
            &[],
            &stream_vecs,
            &HashMap::new(),
        );
        assert_eq!(direct_topics, vec!["买菜清单"]);
    }

    #[test]
    fn infer_topics_skips_empty_or_placeholder_notes_and_short_vector_noise() {
        let store = TaxonomyStore::default();
        let unit_vec = vec![1.0_f32, 0.0, 0.0];
        let stream_vecs = vec![("技术".to_string(), unit_vec.clone())];
        let mut centroids = HashMap::new();
        centroids.insert("技术".to_string(), unit_vec.clone());
        let correction_vecs = vec![(vec!["技术".to_string()], Vec::new(), unit_vec.clone())];

        // 1. 空正文 + 自动占位标题“无标题笔记”即使向量完全一致也绝不能默认归入“技术”
        let empty_analysis = analyze_body("");
        let empty_topics = infer_topics_with_cached_vectors_v2(
            &empty_analysis.auto_title,
            "",
            &empty_analysis,
            &store,
            true,
            0.50,
            None,
            Some(&unit_vec),
            &correction_vecs,
            &stream_vecs,
            &centroids,
        );
        assert!(empty_topics.is_empty(), "empty_topics={:?}", empty_topics);

        // 2. 极短正文（如刚输入“你好”）无关键词/流名提及，不应被向量噪声强行归入“技术”
        let short_analysis = analyze_body("你好");
        let short_topics = infer_topics_with_cached_vectors_v2(
            "无标题笔记",
            "你好",
            &short_analysis,
            &store,
            true,
            0.50,
            None,
            Some(&unit_vec),
            &correction_vecs,
            &stream_vecs,
            &centroids,
        );
        assert!(short_topics.is_empty(), "short_topics={:?}", short_topics);

        // 3. 短文本若显式提及流名（如“技术”），规则直匹配依然生效
        let explicit_analysis = analyze_body("技术");
        let explicit_topics = infer_topics_with_cached_vectors_v2(
            "无标题笔记",
            "技术",
            &explicit_analysis,
            &store,
            true,
            0.50,
            None,
            Some(&unit_vec),
            &correction_vecs,
            &stream_vecs,
            &centroids,
        );
        assert_eq!(explicit_topics, vec!["技术"]);
    }

    #[test]
    fn is_short_casual_note_enforces_2_to_11_chars_multiline_and_non_empty() {
        // 2~11 字纯文本 -> true
        assert!(is_short_casual_note("下午买牛奶", "下午买牛奶"));
        assert!(is_short_casual_note("无标题笔记", "明天记得拿快递"));
        assert!(is_short_casual_note("测试", "一二三四五六七八九")); // 2 + 9 = 11 字
        // 边界：0~1 字 / 纯图片 -> false
        assert!(!is_short_casual_note("无标题笔记", ""));
        assert!(!is_short_casual_note("无标题笔记", "嗯"));
        assert!(!is_short_casual_note("图片笔记", "![截图](../assets/n1/a.png)"));
        // 边界：>= 12 字 -> false（自动升级云端精准归类）
        assert!(!is_short_casual_note("无标题笔记", "一二三四五六七八九十十一"));
        assert!(!is_short_casual_note(
            "人体工学支架",
            "今天研究了一下人体工学显示器支架"
        ));
        // 边界：>= 3 个非空语义行即使总字数 <= 11 也返回 false
        assert!(!is_short_casual_note("清单", "- 买牛奶\n- 买鸡蛋\n- 买面包"));
        // 边界：含代码块 -> false
        assert!(!is_short_casual_note("代码", "```\nlet x=1;\n```"));
    }

    #[test]
    fn infer_note_kind_classifies_five_kinds_and_does_not_misclassify_personal_reflection() {
        // 1. Meeting（有录音）
        let b_plain = "简单记两句";
        assert_eq!(
            infer_note_kind("简单记两句", b_plain, &analyze_body(b_plain), true),
            NoteKind::Meeting
        );

        // 1b. Meeting（标题或正文前部含明确会议特征，含复盘会）
        let b_meet = "参会人：张总、李工\n议程：讨论导出需求与上线节奏";
        assert_eq!(
            infer_note_kind("远邦周会纪要", b_meet, &analyze_body(b_meet), false),
            NoteKind::Meeting
        );
        let b_meet_retro = "今天召开项目复盘会，同步上线问题和改进措施。";
        assert_eq!(
            infer_note_kind("Q1项目复盘会", b_meet_retro, &analyze_body(b_meet_retro), false),
            NoteKind::Meeting
        );

        // 1c. 个人复盘思考（裸词「复盘」）绝不能硬判为 Meeting
        let b_personal_reflect = "今年第一季度个人成长复盘与思考。".repeat(20);
        assert_eq!(
            infer_note_kind(
                "2026年Q1个人复盘思考",
                &b_personal_reflect,
                &analyze_body(&b_personal_reflect),
                false
            ),
            NoteKind::Note
        );

        // 2. Todo
        let b_todo = "本周行动项\n- [ ] 核对远邦对账单\n- [ ] 发送报价单\n- [x] 预约演示环境";
        assert_eq!(
            infer_note_kind("本周行动项", b_todo, &analyze_body(b_todo), false),
            NoteKind::Todo
        );

        // 3. Reference
        let b_ref_code = "```rust\nfn main() {\n    println!(\"hello\");\n}\n```";
        assert_eq!(
            infer_note_kind("代码片段", b_ref_code, &analyze_body(b_ref_code), false),
            NoteKind::Reference
        );

        // 4. Idea
        let b_idea_short = "突然想到可以在输入停顿时浮现相关旧笔记，帮我把零碎想法串起来。";
        assert_eq!(
            infer_note_kind(
                "突然想到可以在输入停顿时浮现相关旧笔记",
                b_idea_short,
                &analyze_body(b_idea_short),
                false
            ),
            NoteKind::Idea
        );
    }

    #[test]
    fn filters_timestamps_and_numeric_noise_from_cluster_and_placeholders() {
        // 1. 垃圾/纯数字/时间戳/符号组合主题名必须被 is_placeholder_topic 拦截
        for bad in [
            "00 · 02",
            "00.02",
            "00:04",
            "12/17",
            "2026",
            "v0.2",
            "会议 · 00",
            "---",
            "无标题",
            "m4a",
        ] {
            assert!(is_placeholder_topic(bad), "expected placeholder: {}", bad);
        }
        for good in ["影视", "技术", "日常", "AI", "会议纪要", "AI项目", "Rust"] {
            assert!(!is_placeholder_topic(good), "expected valid topic: {}", good);
        }

        // 2. 满屏音频时间戳与版本号的会议纪要样本绝不能产出数字/时间戳作为聚类名
        let samples = [
            "滤芯客户AI客服项目复盘 [00:26] [00:38] [00:52] [02:01] [02:21] 扣子AI客服知识库痛点 v0.2 30ms",
            "会议记录 12/17 00:39 离线语音转写与会议纪要体验验证 [00:04][00:12][00:28][02:16] 00.02",
        ];
        let name = name_cluster_from_samples(&samples);
        assert!(
            !name.contains("00") && !name.contains("02") && !name.contains("12") && !name.contains("30ms"),
            "unexpected noisy cluster name: {}",
            name
        );
        assert!(!is_placeholder_topic(&name), "name={}", name);

        // 3. analyze_body 自动剥离 HTML 注释与 [00:04] 时间戳
        let body = "<!-- mote:summary:start -->\n## 背景与目标\n- 离线转写准确度验证 `[00:04][00:12][02:16]` 体验良好";
        let analysis = analyze_body(body);
        assert_eq!(analysis.auto_title, "背景与目标");
        assert!(
            !analysis.auto_summary.contains("00:04") && !analysis.auto_summary.contains("02:16"),
            "summary={}",
            analysis.auto_summary
        );

        // 4. record_user_correction 过滤占位主题与空标题占位样本
        let mut store = TaxonomyStore::default();
        record_user_correction(
            &mut store,
            "n1",
            "中国合伙人",
            "电影不错",
            &["影视".into(), "无标题".into(), "00 · 02".into()],
        );
        assert_eq!(store.corrections.len(), 1);
        assert_eq!(store.corrections[0].topics, vec!["影视"]);

        record_user_correction(&mut store, "n2", "无标题笔记", "", &["技术".into()]);
        assert_eq!(store.corrections.len(), 1);
    }

    #[test]
    fn analyzes_tags_inside_headings_and_strips_ordered_lists() {
        let body = "# 关于 #Rust 与 #SQLite 的架构思考\n\n1. 第一条有序列表内容\n2) 第二条内容\n";
        let a = analyze_body(body);
        assert!(a.inline_tags.contains(&"Rust".to_string()));
        assert!(a.inline_tags.contains(&"SQLite".to_string()));
        assert_eq!(a.auto_title, "关于 #Rust 与 #SQLite 的架构思考");
        assert!(
            a.auto_summary.starts_with("第一条有序列表内容"),
            "summary={}",
            a.auto_summary
        );
        assert!(!a.auto_summary.contains("1. "));
        assert!(!a.auto_summary.contains("2) "));
    }

    #[test]
    fn auto_cluster_vectors_10k_adapts_to_true_semantic_density() {
        // 场景 A：10,000 篇笔记，真实只有 6 个清晰主题；min_k=1 时应自动凝聚回 6 个簇，绝不硬凑 15 个
        let dims = 64;
        let count = 10_000usize;
        let true_small_k = 6usize;
        let mut flat_small = Vec::with_capacity(count * dims);
        for i in 0..count {
            let theme = i % true_small_k;
            let mut v = vec![0.0f32; dims];
            v[theme * 4] = 1.0;
            v[theme * 4 + 1] = 0.5;
            // 在主题内部加入适度子方向变化，模拟同一话题的不同侧面
            v[theme * 4 + 2 + (i % 2)] = 0.18;
            let jitter_dim = 40 + (i * 17) % 24;
            v[jitter_dim] += 0.06;
            l2_normalize(&mut v);
            flat_small.extend_from_slice(&v);
        }

        let clusters_small = auto_cluster_vectors(&flat_small, dims, count, 0.62, 1, 50);
        assert_eq!(
            clusters_small.len(),
            true_small_k,
            "10k notes with 6 true themes should converge to 6 clusters, got {}",
            clusters_small.len()
        );
        let covered_small: usize = clusters_small.iter().map(|c| c.member_indices.len()).sum();
        assert_eq!(covered_small, count);

        // 场景 B：10,000 篇笔记，真实有 28 个清晰独立主题；应自然收敛在 24..=32 附近，绝不硬压成大杂烩
        let true_large_k = 28usize;
        let mut flat_large = Vec::with_capacity(count * dims);
        for i in 0..count {
            let theme = i % true_large_k;
            let mut v = vec![0.0f32; dims];
            v[theme] = 1.0;
            v[(theme + 31) % dims] = 0.45;
            let jitter_dim = (i * 13 + 7) % dims;
            v[jitter_dim] += 0.08;
            l2_normalize(&mut v);
            flat_large.extend_from_slice(&v);
        }

        let clusters_large = auto_cluster_vectors(&flat_large, dims, count, 0.62, 1, 50);
        assert!(
            (24..=32).contains(&clusters_large.len()),
            "10k notes with 28 true themes should preserve ~28 clusters, got {}",
            clusters_large.len()
        );
        let covered_large: usize = clusters_large.iter().map(|c| c.member_indices.len()).sum();
        assert!(covered_large >= count - 20);
    }

    #[test]
    fn consolidate_cluster_names_merges_subsumed_and_respects_boundaries() {
        // 3 对互不正交子空间中的 6 维质心：
        // - c0/c1: 「项目」vs「实施项目」（相似度 ~0.95）
        // - c2/c3: 「产品需求」vs「产品需求评审」（相似度 ~0.96）
        // - c4/c5: 「Java」vs「JavaScript」（刻意给中等相似度 ~0.65，检验 ASCII 词边界不会按包含关系误合并）
        let mut c0 = vec![0.85f32, 0.52, 0.0, 0.0, 0.0, 0.0];
        let mut c1 = vec![0.65f32, 0.76, 0.0, 0.0, 0.0, 0.0];
        let mut c2 = vec![0.0f32, 0.0, 0.95, 0.31, 0.0, 0.0];
        let mut c3 = vec![0.0f32, 0.0, 0.85, 0.52, 0.0, 0.0];
        let mut c4 = vec![0.0f32, 0.0, 0.0, 0.0, 0.96, 0.28];
        let mut c5 = vec![0.0f32, 0.0, 0.0, 0.0, 0.42, 0.91];
        for c in [&mut c0, &mut c1, &mut c2, &mut c3, &mut c4, &mut c5] {
            l2_normalize(c);
        }

        // 1. 「项目」与「交付项目」合并为更具体的「交付项目」；
        //    「产品需求」与「产品需求评审」合并为更简洁的「产品需求」；
        //    「Java」与「JavaScript」受 ASCII 词边界保护不误合并
        let names = vec![
            "项目".to_string(),
            "交付项目".to_string(),
            "产品需求".to_string(),
            "产品需求评审".to_string(),
            "Java".to_string(),
            "JavaScript".to_string(),
        ];
        let centroids: Vec<&[f32]> = vec![&c0, &c1, &c2, &c3, &c4, &c5];
        let counts = vec![40, 25, 30, 12, 18, 22];
        let protected = HashSet::new();

        let merged = consolidate_cluster_names(&names, &centroids, &counts, 0.62, &protected);
        assert_eq!(merged[0], "交付项目");
        assert_eq!(merged[1], "交付项目");
        assert_eq!(merged[2], "产品需求");
        assert_eq!(merged[3], "产品需求");
        assert_eq!(merged[4], "Java");
        assert_eq!(merged[5], "JavaScript");

        // 2. 归一化等价名（空格/大小写）无条件合并
        let eq_names = vec!["AI 项目".to_string(), "ai项目".to_string()];
        let eq_centroids: Vec<&[f32]> = vec![&c4, &c5];
        let eq_counts = vec![5, 20];
        let eq_merged = consolidate_cluster_names(&eq_names, &eq_centroids, &eq_counts, 0.62, &protected);
        assert_eq!(eq_merged[0], eq_merged[1]);

        // 3. 两个用户锁定的受保护主题即使存在包含关系也绝不强行合并
        let mut both_prot = HashSet::new();
        both_prot.insert("产品需求".to_string());
        both_prot.insert("产品需求评审".to_string());
        let prot_merged = consolidate_cluster_names(
            &names[2..4],
            &centroids[2..4],
            &counts[2..4],
            0.62,
            &both_prot,
        );
        assert_eq!(prot_merged, vec!["产品需求".to_string(), "产品需求评审".to_string()]);

        // 4. 离线降级复合名共享关键词段且语义接近时合并
        let comp_names = vec!["缓存 · redis".to_string(), "redis · 过期".to_string()];
        let comp_merged = consolidate_cluster_names(
            &comp_names,
            &centroids[0..2],
            &[30, 10],
            0.62,
            &protected,
        );
        assert_eq!(comp_merged, vec!["缓存 · redis".to_string(), "缓存 · redis".to_string()]);
    }
}
