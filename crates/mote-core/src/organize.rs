use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use chrono::Local;
use regex::Regex;

use crate::embedder::{cosine_similarity, dot_product, l2_normalize, Embedder};
use crate::error::Result;
use crate::model::{TaxonomyStore, TopicCorrection};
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

    // 扫描正文（跳过代码块），提取标题、摘要候选和 #tag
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

/// 规范化主题名（应用别名合并映射，去重并保持顺序）
pub fn normalize_topics(topics: &[String], store: &TaxonomyStore) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for t in topics {
        let trimmed = t.trim();
        if trimmed.is_empty() {
            continue;
        }
        let canonical = store
            .aliases
            .get(trimmed)
            .map(|s| s.as_str())
            .unwrap_or(trimmed);
        if seen.insert(canonical.to_string()) {
            out.push(canonical.to_string());
        }
    }
    out
}

/// 自动归类推荐（Tier 0 规则 + 纠偏样本向量原型匹配）：
/// 优先复用用户已有主题和纠偏记录，避免无端制造碎片分类。
pub fn infer_topics(
    title: &str,
    body: &str,
    analysis: &BodyAnalysis,
    store: &TaxonomyStore,
    embedder: &dyn Embedder,
) -> Vec<String> {
    infer_topics_with_candidates(
        title,
        body,
        analysis,
        store,
        embedder,
        &[],
        &HashMap::new(),
    )
}

/// 零重复 Embedding 推理的纯本地语义归类：
/// 由调用方传入已缓存的当前笔记向量、历史纠偏样本向量、候选流名向量与主题质心，
/// 在毫秒级内完成规则 + 语义多路打分（支持 `note_vec = None` 时的无阻塞轻量规则/流名匹配）。
#[allow(clippy::too_many_arguments)]
pub fn infer_topics_with_cached_vectors(
    title: &str,
    body: &str,
    analysis: &BodyAnalysis,
    store: &TaxonomyStore,
    is_dense_semantic: bool,
    topic_infer_threshold: f64,
    note_vec: Option<&[f32]>,
    correction_vecs: &[(Vec<String>, Vec<f32>)],
    stream_vecs: &[(String, Vec<f32>)],
    topic_centroids: &HashMap<String, Vec<f32>>,
) -> Vec<String> {
    // 过滤占位自动标题（如“无标题笔记”/“图片笔记”）；若无任何有效标题与正文，直接不归类，
    // 彻底杜绝空笔记或刚建草稿被向量相似度胡乱塞入某个默认瀑布流（如“技术”）。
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

    // 1. 用户自定义/已沉淀的主题关键词命中
    for (topic, keywords) in &store.topic_keywords {
        let mut hits = 0usize;
        for kw in keywords {
            let kw_l = kw.trim().to_lowercase();
            if !kw_l.is_empty() && lower_text.contains(&kw_l) {
                hits += 1;
            }
        }
        if hits > 0 {
            *topic_scores.entry(topic.clone()).or_insert(0.0) +=
                0.45 + 0.2 * (hits as f64).min(3.0);
        }
    }

    // 1b. 正文或标题直接提及候选瀑布流名（即使 note_vec 为 None 也可即时命中）
    let mut direct_matched_streams: BTreeSet<String> = BTreeSet::new();
    for (stream, _) in stream_vecs {
        let name = stream.trim();
        if name.chars().count() >= 2 && lower_text.contains(&name.to_lowercase()) {
            let entry = topic_scores.entry(name.to_string()).or_insert(0.0);
            *entry = entry.max(0.82);
            direct_matched_streams.insert(name.to_string());
        }
    }

    // 2~4. 基于已缓存向量的纯内存语义匹配（零重复 Embedding 推理）
    // 需具备最小有效文本长度，防止刚打 1~5 个字时被短文本向量噪声误塞入默认瀑布流
    if effective_chars >= 6 {
        if let Some(q_vec) = note_vec.filter(|v| !v.is_empty()) {
            // 2. 用户历史纠偏样本向量原型相似度（越用越懂你）
            for (topics, sample_vec) in correction_vecs {
                if sample_vec.len() != q_vec.len() {
                    continue;
                }
                let sim = cosine_similarity(q_vec, sample_vec);
                if sim >= topic_infer_threshold {
                    for t in topics {
                        let entry = topic_scores.entry(t.clone()).or_insert(0.0);
                        *entry = entry.max(sim * 1.25);
                    }
                }
            }

            // 3. 已有瀑布流内笔记的语义质心匹配
            let centroid_threshold = if is_dense_semantic { 0.50 } else { 0.18 };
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
            let zero_shot_floor = if is_dense_semantic { 0.42 } else { 0.16 };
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
                let entry = topic_scores.entry(best_name.clone()).or_insert(0.0);
                *entry = entry.max(*best_sim * 1.05);
                // 仅当第二名和第一名非常接近且同样高分时才作为次主题纳入，防噪声扩散
                if let Some((second_name, second_sim)) = zero_shot_scored.get(1) {
                    if best_sim - second_sim <= 0.045 && *second_sim >= zero_shot_floor + 0.06 {
                        let entry2 = topic_scores.entry(second_name.clone()).or_insert(0.0);
                        *entry2 = entry2.max(*second_sim);
                    }
                }
            }
        }
    }

    // 5. 极轻量的内建结构特征兜底（仅当尚无足够强匹配时启用）
    if topic_scores.is_empty() {
        if analysis.has_code {
            topic_scores.insert("技术与代码".to_string(), 0.45);
        }
        if analysis.has_todo {
            topic_scores.insert("待办行动".to_string(), 0.40);
        }
        if analysis.has_link && !analysis.has_code {
            topic_scores.insert("资料与书签".to_string(), 0.35);
        }
    }

    let final_floor = if is_dense_semantic { 0.40 } else { 0.16 };
    let mut ranked: Vec<(String, f64)> = topic_scores
        .into_iter()
        .filter(|(_, score)| *score >= final_floor)
        .collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    // 若最高分明显领先第二名，只归入 1 个最贴切的流；势均力敌才保留 2 个
    let mut raw_topics = Vec::new();
    if let Some((first, first_score)) = ranked.first() {
        raw_topics.push(first.clone());
        if let Some((second, second_score)) = ranked.get(1) {
            if first_score - second_score <= 0.08 {
                raw_topics.push(second.clone());
            }
        }
    }
    normalize_topics(&raw_topics, store)
}

/// 增强版纯本地语义归类（榨干本地向量模型，无 LLM 也能把卡片归入最贴切的瀑布流）：
/// 1. 用户自定义主题关键词；
/// 2. 用户历史人工纠偏样本向量相似度；
/// 3. 已有瀑布流内所有笔记的语义质心向量相似度；
/// 4. 零样本语义匹配已建/固定的瀑布流名称（哪怕是刚建好的空流也能匹配）；
/// 5. 结构特征兜底（代码/待办/链接）。
pub fn infer_topics_with_candidates(
    title: &str,
    body: &str,
    analysis: &BodyAnalysis,
    store: &TaxonomyStore,
    embedder: &dyn Embedder,
    candidate_streams: &[String],
    topic_centroids: &HashMap<String, Vec<f32>>,
) -> Vec<String> {
    let full_text = format!("{}\n{}", title, body);
    let lower_text = full_text.to_lowercase();

    let note_vec = if !store.corrections.is_empty()
        || !topic_centroids.is_empty()
        || !candidate_streams.is_empty()
    {
        embedder.try_embed_document(&full_text)
    } else {
        None
    };

    let correction_vecs: Vec<(Vec<String>, Vec<f32>)> =
        if note_vec.is_some() && !store.corrections.is_empty() {
            let sample_texts: Vec<String> = store
                .corrections
                .iter()
                .map(|c| c.sample_text.clone())
                .collect();
            let embedded = embedder.try_embed_documents_batch(&sample_texts);
            store
                .corrections
                .iter()
                .zip(embedded.into_iter())
                .filter_map(|(corr, vec_opt)| vec_opt.map(|v| (corr.topics.clone(), v)))
                .collect()
        } else {
            Vec::new()
        };

    let mut stream_vecs: Vec<(String, Vec<f32>)> = Vec::with_capacity(candidate_streams.len());
    for stream in candidate_streams {
        let name = stream.trim();
        if name.is_empty() {
            continue;
        }
        // 已直接文本命中流名或无笔记向量时跳过无效的 query embedding
        if (name.chars().count() >= 2 && lower_text.contains(&name.to_lowercase()))
            || note_vec.is_none()
        {
            stream_vecs.push((name.to_string(), Vec::new()));
        } else if let Some(sv) = embedder.try_embed_query(name) {
            stream_vecs.push((name.to_string(), sv));
        }
    }

    infer_topics_with_cached_vectors(
        title,
        body,
        analysis,
        store,
        embedder.is_dense_semantic(),
        embedder.topic_infer_threshold(),
        note_vec.as_deref(),
        &correction_vecs,
        &stream_vecs,
        topic_centroids,
    )
}

/// 当用户手动修改并锁定某篇笔记的主题时，记录为纠偏学习样本并沉淀关键词
pub fn record_user_correction(
    store: &mut TaxonomyStore,
    note_id: &str,
    title: &str,
    body: &str,
    topics: &[String],
) {
    let canonical: Vec<String> = normalize_topics(topics, store)
        .into_iter()
        .filter(|t| !is_placeholder_topic(t))
        .collect();
    if canonical.is_empty() {
        return;
    }
    if body.trim().is_empty() && is_placeholder_topic(title) {
        return;
    }

    // 移除同一笔记的旧纠偏记录，避免重复堆叠
    store.corrections.retain(|c| c.note_id != note_id);
    let sample_text = truncate_chars(&format!("{} {}", title, body), 300);
    store.corrections.push(TopicCorrection {
        note_id: note_id.to_string(),
        sample_text,
        topics: canonical,
        recorded_at: Local::now(),
    });

    // 控制纠偏样本上限为最近 200 条
    if store.corrections.len() > 200 {
        let excess = store.corrections.len() - 200;
        store.corrections.drain(0..excess);
    }
}

/// 高性能扁平向量聚类结果（零文本拷贝，仅返回成员索引与代表样本索引）
#[derive(Debug, Clone)]
pub struct VectorCluster {
    pub member_indices: Vec<usize>,
    /// 距离最终质心 `dot_product` 最高的最多 15 个样本索引（供低 I/O 命名使用）
    pub representative_indices: Vec<usize>,
}

const MAX_CLUSTER_REPRESENTATIVES: usize = 15;
const MINI_BATCH_KMEANS_SWITCH_COUNT: usize = 800;

/// 基于连续扁平 L2 归一化向量矩阵的快速离线聚类：
/// - `vectors` 按行连续存储，第 `i` 个向量为 `&vectors[i * dims..(i + 1) * dims]`；
/// - `count <= 2000`：优化贪心球面聚类（L2 归一化质心 + `dot_product`）；若非单点簇数超过 `target_max_k`，
///   对非单点成员执行二次球面 K-Means 收敛至 `target_min_k..=target_max_k`，单点低频噪声不生成碎片主题；
/// - `count > 2000`：确定性最远点初始化 + 14 轮球面 Mini-Batch K-Means，将万篇聚类控制在 < 300ms
///   且顶层主题稳定收敛在 `target_min_k..=target_max_k`。
pub fn auto_cluster_vectors(
    vectors: &[f32],
    dims: usize,
    count: usize,
    similarity_threshold: f64,
    target_min_k: usize,
    target_max_k: usize,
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

    if count <= MINI_BATCH_KMEANS_SWITCH_COUNT {
        cluster_small_greedy_with_cap(
            vectors,
            dims,
            &valid_indices,
            similarity_threshold,
            min_k,
            max_k,
        )
    } else {
        cluster_large_spherical_minibatch_kmeans(vectors, dims, count, &valid_indices, min_k, max_k)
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
) -> Vec<VectorCluster> {
    let mut cluster_sums: Vec<f32> = Vec::new();
    let mut cluster_centroids: Vec<f32> = Vec::new();
    let mut cluster_members: Vec<Vec<usize>> = Vec::new();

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
        }
    }

    if hit_greedy_cap {
        return cluster_large_spherical_minibatch_kmeans(
            vectors,
            dims,
            valid_indices.len(),
            valid_indices,
            min_k,
            max_k,
        );
    }

    // 保留非单点簇，低频孤立噪声不生成碎片主题
    let mut multi_clusters: Vec<(usize, Vec<usize>)> = cluster_members
        .into_iter()
        .enumerate()
        .filter(|(_, m)| m.len() >= 2)
        .collect();

    if multi_clusters.is_empty() {
        return Vec::new();
    }

    if multi_clusters.len() <= max_k {
        let mut out = Vec::with_capacity(multi_clusters.len());
        for (c_idx, members) in multi_clusters {
            let centroid = vec_slice(&cluster_centroids, dims, c_idx);
            let representative_indices =
                select_top_representatives(vectors, dims, &members, centroid);
            out.push(VectorCluster {
                member_indices: members,
                representative_indices,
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

    // 非单点簇数超过 max_k：从大簇质心中用确定性最远点选 k 个种子，对非单点成员跑二次球面 K-Means 收敛
    multi_clusters.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

    let mut non_noise_indices: Vec<usize> = Vec::new();
    let mut seed_pool: Vec<f32> = Vec::with_capacity(multi_clusters.len() * dims);
    for (c_idx, members) in &multi_clusters {
        non_noise_indices.extend_from_slice(members);
        seed_pool.extend_from_slice(vec_slice(&cluster_centroids, dims, *c_idx));
    }

    let pool_count = multi_clusters.len();
    let target_k = (((non_noise_indices.len() as f64).sqrt() / 1.5).round() as usize)
        .clamp(min_k, max_k)
        .min(pool_count)
        .min((non_noise_indices.len() / 2).max(1))
        .max(1);

    let mut centroids =
        deterministic_farthest_point_seeds(&seed_pool, dims, &(0..pool_count).collect::<Vec<_>>(), target_k);
    let k = centroids.len() / dims;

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

    let mut members_per_cluster: Vec<Vec<usize>> = vec![Vec::new(); k];
    for (pos, &idx) in non_noise_indices.iter().enumerate() {
        members_per_cluster[assignments[pos]].push(idx);
    }

    build_vector_clusters_from_assignments(vectors, dims, members_per_cluster)
}

fn cluster_large_spherical_minibatch_kmeans(
    vectors: &[f32],
    dims: usize,
    count: usize,
    valid_indices: &[usize],
    min_k: usize,
    max_k: usize,
) -> Vec<VectorCluster> {
    let valid_len = valid_indices.len();
    let raw_k = ((count as f64).sqrt() / 2.0).round() as usize;
    let target_k = raw_k
        .clamp(min_k, max_k)
        .min((valid_len / 2).max(1))
        .max(1);

    // 1. 均匀步长抽取确定性候选池，再用确定性最远点采样初始化 k 个质心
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

    let mut centroids = deterministic_farthest_point_seeds(vectors, dims, &pool_indices, target_k);
    let k = centroids.len() / dims;
    if k == 0 {
        return Vec::new();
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
    let mut cluster_counts = vec![1u32; k];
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

    // 3. 合并几乎重合的冗余质心（保证不超过 max_k 且不低于 min_k）
    let active_centroids = deduplicate_centroids(&centroids, dims, k, min_k, 0.94);
    let final_k = active_centroids.len() / dims;

    // 4. 一次全量分配到最终质心并选出每个簇的 Top 15 代表样本
    let mut members_per_cluster: Vec<Vec<usize>> = vec![Vec::new(); final_k];
    for &idx in valid_indices {
        let v = vec_slice(vectors, dims, idx);
        let best_c = nearest_centroid(v, &active_centroids, dims, final_k);
        members_per_cluster[best_c].push(idx);
    }

    build_vector_clusters_from_assignments(vectors, dims, members_per_cluster)
}

fn deterministic_farthest_point_seeds(
    vectors: &[f32],
    dims: usize,
    pool_indices: &[usize],
    k: usize,
) -> Vec<f32> {
    if pool_indices.is_empty() || k == 0 {
        return Vec::new();
    }
    let actual_k = k.min(pool_indices.len());
    let mut centroids = Vec::with_capacity(actual_k * dims);
    let mut chosen = vec![false; pool_indices.len()];
    let mut max_sim_to_seeds = vec![f64::NEG_INFINITY; pool_indices.len()];

    // 第一个种子固定取 pool[0]，保证完全确定性
    chosen[0] = true;
    let first_start = centroids.len();
    centroids.extend_from_slice(vec_slice(vectors, dims, pool_indices[0]));
    l2_normalize(&mut centroids[first_start..first_start + dims]);

    for seed_no in 1..actual_k {
        let last_seed = vec_slice(&centroids, dims, seed_no - 1);
        let mut next_pool_pos: Option<(usize, f64)> = None;

        for (p, &idx) in pool_indices.iter().enumerate() {
            if chosen[p] {
                continue;
            }
            let sim = dot_product(vec_slice(vectors, dims, idx), last_seed);
            if sim > max_sim_to_seeds[p] {
                max_sim_to_seeds[p] = sim;
            }
            let cur = max_sim_to_seeds[p];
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

fn deduplicate_centroids(
    centroids: &[f32],
    dims: usize,
    k: usize,
    min_k: usize,
    merge_threshold: f64,
) -> Vec<f32> {
    let mut active: Vec<Vec<f32>> = (0..k)
        .map(|c| vec_slice(centroids, dims, c).to_vec())
        .collect();

    let mut i = 0usize;
    while i < active.len() && active.len() > min_k {
        let mut j = i + 1;
        while j < active.len() && active.len() > min_k {
            if dot_product(&active[i], &active[j]) >= merge_threshold {
                let merged = active.remove(j);
                for (dst, &x) in active[i].iter_mut().zip(merged.iter()) {
                    *dst += x;
                }
                l2_normalize(&mut active[i]);
            } else {
                j += 1;
            }
        }
        i += 1;
    }

    let mut flat = Vec::with_capacity(active.len() * dims);
    for c in active {
        flat.extend_from_slice(&c);
    }
    flat
}

/// 离线向量图聚类（用于无显式映射时的“一键无损重洗”，保留向后兼容签名）：
/// 把语义高度相似的未锁定笔记聚成簇，并用簇内高频关键词自动命名。
pub fn auto_cluster_notes(
    items: &[(String, String, Vec<f32>)], // (note_id, text_for_naming, vector)
    similarity_threshold: f64,
) -> HashMap<String, String> {
    let n = items.len();
    if n < 2 {
        return HashMap::new();
    }

    // 简单稳健的连通分量 / 贪心簇中心聚类（防链式漂移：必须与簇中心相似度 >= threshold）
    let mut clusters: Vec<(Vec<f32>, Vec<usize>)> = Vec::new();
    for (idx, (_, _, vec)) in items.iter().enumerate() {
        let mut best_cluster: Option<(usize, f64)> = None;
        for (c_idx, (centroid, _)) in clusters.iter().enumerate() {
            let sim = cosine_similarity(vec, centroid);
            if sim >= similarity_threshold {
                if best_cluster.map(|(_, s)| sim > s).unwrap_or(true) {
                    best_cluster = Some((c_idx, sim));
                }
            }
        }
        if let Some((c_idx, _)) = best_cluster {
            let (centroid, members) = &mut clusters[c_idx];
            let k = members.len() as f32;
            for (c, &v) in centroid.iter_mut().zip(vec.iter()) {
                *c = (*c * k + v) / (k + 1.0);
            }
            members.push(idx);
        } else {
            clusters.push((vec.clone(), vec![idx]));
        }
    }

    let mut assignments = HashMap::new();
    for (_, members) in clusters {
        if members.len() < 2 {
            continue;
        }
        let samples: Vec<&str> = members.iter().map(|&i| items[i].1.as_str()).collect();
        let cluster_name = name_cluster_from_samples(&samples);
        for i in members {
            assignments.insert(items[i].0.clone(), cluster_name.clone());
        }
    }

    assignments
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
        use crate::embedder::LocalLexicalEmbedder;

        let emb = LocalLexicalEmbedder::default();
        let store = TaxonomyStore::default();
        let analysis = analyze_body("讨论 Redis 缓存穿透与过期策略");
        let note_vec = emb.try_embed_document("缓存设计\n讨论 Redis 缓存穿透与过期策略").unwrap();

        let corr_vec = emb.try_embed_document("Redis 缓存雪崩和主从同步").unwrap();
        let correction_vecs = vec![(vec!["系统架构".to_string()], corr_vec)];

        let stream_vecs = vec![
            ("买菜清单".to_string(), emb.try_embed_query("买菜清单").unwrap()),
            ("技术沉淀".to_string(), emb.try_embed_query("技术沉淀").unwrap()),
        ];

        let topics = infer_topics_with_cached_vectors(
            "缓存设计",
            "讨论 Redis 缓存穿透与过期策略",
            &analysis,
            &store,
            emb.is_dense_semantic(),
            emb.topic_infer_threshold(),
            Some(&note_vec),
            &correction_vecs,
            &stream_vecs,
            &HashMap::new(),
        );
        assert!(topics.contains(&"系统架构".to_string()), "topics={:?}", topics);

        // 当 note_vec 为 None 时（如远端异步新建跳过同步向量化），正文直接提及流名仍能命中
        let analysis_direct = analyze_body("今天去买菜清单：牛奶、鸡蛋、面包");
        let direct_topics = infer_topics_with_cached_vectors(
            "日常",
            "今天去买菜清单：牛奶、鸡蛋、面包",
            &analysis_direct,
            &store,
            true,
            0.56,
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
        let correction_vecs = vec![(vec!["技术".to_string()], unit_vec.clone())];

        // 1. 空正文 + 自动占位标题“无标题笔记”即使向量完全一致也绝不能默认归入“技术”
        let empty_analysis = analyze_body("");
        let empty_topics = infer_topics_with_cached_vectors(
            &empty_analysis.auto_title,
            "",
            &empty_analysis,
            &store,
            true,
            0.50,
            Some(&unit_vec),
            &correction_vecs,
            &stream_vecs,
            &centroids,
        );
        assert!(empty_topics.is_empty(), "empty_topics={:?}", empty_topics);

        // 2. 极短正文（如刚输入“你好”）无关键词/流名提及，不应被向量噪声强行归入“技术”
        let short_analysis = analyze_body("你好");
        let short_topics = infer_topics_with_cached_vectors(
            "无标题笔记",
            "你好",
            &short_analysis,
            &store,
            true,
            0.50,
            Some(&unit_vec),
            &correction_vecs,
            &stream_vecs,
            &centroids,
        );
        assert!(short_topics.is_empty(), "short_topics={:?}", short_topics);

        // 3. 短文本若显式提及流名（如“技术”），规则直匹配依然生效
        let explicit_analysis = analyze_body("技术");
        let explicit_topics = infer_topics_with_cached_vectors(
            "无标题笔记",
            "技术",
            &explicit_analysis,
            &store,
            true,
            0.50,
            Some(&unit_vec),
            &correction_vecs,
            &stream_vecs,
            &centroids,
        );
        assert_eq!(explicit_topics, vec!["技术"]);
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
}
