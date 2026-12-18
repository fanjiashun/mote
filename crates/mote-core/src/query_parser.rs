use std::sync::OnceLock;

use chrono::{DateTime, Datelike, Duration, Local, LocalResult, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::model::{NoteKind, SearchMode, SearchQuery};

/// 自然语言查询拆解后的结构化检索意图（零 LLM、微秒级纯本地规则引擎）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedNaturalQuery {
    /// 用户原始输入
    pub raw_query: String,
    /// 剔除时间词、已匹配瀑布流、形态词与连接虚词后的核心语义检索词
    pub semantic_query: String,
    /// 兼容单流字段：当 `topics` 非空时为其首个瀑布流名
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// 匹配到的唯一主瀑布流名（单流极简原则：最多 1 个，避免单流库下多流 AND 交集恒为空）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    /// 笔记形态提示：`"meeting" | "todo" | "idea" | "reference"`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_kind_hint: Option<String>,
    /// 是否限定包含待办事项
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_todo: Option<bool>,
    /// 时间范围起点（含当日 00:00:00）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Local>>,
    /// 时间范围终点（含当日 23:59:59.999999999）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Local>>,
    /// 供前端徽章展示的规范化时间标签（如 `"上个月"`、`"最近7天"`、`"2026-11"`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_label: Option<String>,
}

impl ParsedNaturalQuery {
    /// 是否拆解出了至少一项结构化过滤条件（时间、瀑布流、形态或待办）
    pub fn has_structured_filters(&self) -> bool {
        !self.topics.is_empty()
            || self.topic.is_some()
            || self.note_kind_hint.is_some()
            || self.has_todo.is_some()
            || self.since.is_some()
            || self.until.is_some()
    }

    /// 转换为可直接传给 `IndexDb::search` / `Vault::search_notes` 的结构化 `SearchQuery`
    pub fn to_search_query(&self, limit: usize) -> SearchQuery {
        let primary_topic = self
            .topics
            .first()
            .cloned()
            .or_else(|| self.topic.clone());
        let topics: Vec<String> = primary_topic.iter().cloned().collect();
        SearchQuery {
            query: self.semantic_query.clone(),
            topic: primary_topic,
            topics,
            note_kind: self
                .note_kind_hint
                .as_deref()
                .map(NoteKind::from_str_lossy),
            has_todo: self.has_todo,
            since: self.since,
            until: self.until,
            limit: Some(limit),
            mode: SearchMode::Hybrid,
            ..Default::default()
        }
    }
}

/// 将自然语言查询拆解为结构化检索意图（接受注入 `now` 以保证 100% 确定性）
///
/// 解析阶段按「低歧义优先」依次提取：
/// 1. 时间表达式（绝对日期/年月、相对周期、纯月份）
/// 2. 显式 `#瀑布流` 或已知瀑布流 `known_topics`（单流极简原则：最多提取 1 个最核心流，其余词留在 `semantic_query` 走全文/tags/语义召回）
/// 3. 笔记形态词与待办意图（`meeting` / `todo` / `idea` / `reference` + `has_todo`）
/// 4. 清洗剩余片段的连接虚词与泛指壳词，生成核心 `semantic_query`
pub fn parse_natural_query(
    raw: &str,
    now: DateTime<Local>,
    known_topics: &[String],
) -> ParsedNaturalQuery {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedNaturalQuery {
            raw_query: raw.to_string(),
            semantic_query: String::new(),
            topic: None,
            topics: Vec::new(),
            note_kind_hint: None,
            has_todo: None,
            since: None,
            until: None,
            time_label: None,
        };
    }

    let mut working = trimmed.to_string();

    // 1. 提取时间范围
    let (since, until, time_label) = extract_time_range(&mut working, now);

    // 2. 提取显式 #瀑布流 或已知瀑布流（单流原则：最多 1 个最核心流，其余保留在 semantic_query）
    let mut topics = extract_explicit_hash_topics(&mut working, known_topics, 1);
    let known_matched = extract_known_topics(&mut working, known_topics, &topics, 1);
    topics.extend(known_matched);
    topics.truncate(1);
    let topic = topics.first().cloned();

    // 3. 提取笔记形态提示与待办过滤
    let (note_kind_hint, has_todo) = extract_kind_and_todo(&mut working);

    let has_any_filter = !topics.is_empty()
        || note_kind_hint.is_some()
        || has_todo.is_some()
        || since.is_some()
        || until.is_some();

    // 4. 清洗核心语义词：仅在拆出结构化过滤条件时执行激进虚词清理，避免误伤普通关键词搜索
    let semantic_query = if has_any_filter {
        clean_semantic_query(&working)
    } else {
        collapse_whitespace(trimmed)
    };

    ParsedNaturalQuery {
        raw_query: raw.to_string(),
        semantic_query,
        topic,
        topics,
        note_kind_hint,
        has_todo,
        since,
        until,
        time_label,
    }
}

struct TimeExtraction {
    start_byte: usize,
    end_byte: usize,
    since: DateTime<Local>,
    until: DateTime<Local>,
    label: String,
}

fn extract_time_range(
    working: &mut String,
    now: DateTime<Local>,
) -> (Option<DateTime<Local>>, Option<DateTime<Local>>, Option<String>) {
    let Some(hit) = find_time_expression(working, now) else {
        return (None, None, None);
    };
    working.replace_range(hit.start_byte..hit.end_byte, " ");
    (Some(hit.since), Some(hit.until), Some(hit.label))
}

fn find_time_expression(text: &str, now: DateTime<Local>) -> Option<TimeExtraction> {
    let today = now.date_naive();

    // 1. 绝对年月日：2026年11月5日 / 2026年11月5号 / 2026-11-05 / 2026/11/05
    static YMD_CN_RE: OnceLock<Regex> = OnceLock::new();
    let ymd_cn = YMD_CN_RE.get_or_init(|| {
        Regex::new(r"(\d{4})\s*年\s*(\d{1,2})\s*月\s*(\d{1,2})\s*[日号]").expect("ymd_cn regex")
    });
    if let Some(cap) = ymd_cn.captures(text) {
        if let (Some(m), Some(date)) = (cap.get(0), parse_valid_ymd(&cap[1], &cap[2], &cap[3])) {
            return Some(TimeExtraction {
                start_byte: m.start(),
                end_byte: m.end(),
                since: day_start(date, now),
                until: day_end(date, now),
                label: format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()),
            });
        }
    }

    static YMD_ISO_RE: OnceLock<Regex> = OnceLock::new();
    let ymd_iso = YMD_ISO_RE.get_or_init(|| {
        Regex::new(r"(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})").expect("ymd_iso regex")
    });
    if let Some(cap) = ymd_iso.captures(text) {
        if let Some(m) = cap.get(0) {
            if has_non_digit_boundaries(text, m.start(), m.end()) {
                if let Some(date) = parse_valid_ymd(&cap[1], &cap[2], &cap[3]) {
                    return Some(TimeExtraction {
                        start_byte: m.start(),
                        end_byte: m.end(),
                        since: day_start(date, now),
                        until: day_end(date, now),
                        label: format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()),
                    });
                }
            }
        }
    }

    // 2. 绝对年月：2026年11月 / 2026-11 / 2026/11
    static YM_CN_RE: OnceLock<Regex> = OnceLock::new();
    let ym_cn = YM_CN_RE.get_or_init(|| {
        Regex::new(r"(\d{4})\s*年\s*(\d{1,2})\s*月份?").expect("ym_cn regex")
    });
    if let Some(cap) = ym_cn.captures(text) {
        if let (Some(m), Some((y, mo))) = (cap.get(0), parse_valid_ym(&cap[1], &cap[2])) {
            let (first, last) = month_bounds(y, mo);
            return Some(TimeExtraction {
                start_byte: m.start(),
                end_byte: m.end(),
                since: day_start(first, now),
                until: day_end(last, now),
                label: format!("{:04}-{:02}", y, mo),
            });
        }
    }

    static YM_ISO_RE: OnceLock<Regex> = OnceLock::new();
    let ym_iso = YM_ISO_RE.get_or_init(|| {
        Regex::new(r"(\d{4})[-/.](\d{1,2})").expect("ym_iso regex")
    });
    if let Some(cap) = ym_iso.captures(text) {
        if let Some(m) = cap.get(0) {
            if has_non_digit_boundaries(text, m.start(), m.end()) {
                if let Some((y, mo)) = parse_valid_ym(&cap[1], &cap[2]) {
                    let (first, last) = month_bounds(y, mo);
                    return Some(TimeExtraction {
                        start_byte: m.start(),
                        end_byte: m.end(),
                        since: day_start(first, now),
                        until: day_end(last, now),
                        label: format!("{:04}-{:02}", y, mo),
                    });
                }
            }
        }
    }

    // 3. 相对 N 天：最近N天 / 近N天 / 过去N天 / 最近七天 / last N days / past N days
    static RECENT_DAYS_CN_RE: OnceLock<Regex> = OnceLock::new();
    let recent_days_cn = RECENT_DAYS_CN_RE.get_or_init(|| {
        Regex::new(r"(?:最近|过去|近)\s*(\d{1,4}|[一二两三四五六七八九十]{1,3})\s*[天日]")
            .expect("recent_days_cn regex")
    });
    if let Some(cap) = recent_days_cn.captures(text) {
        if let (Some(m), Some(days)) = (
            cap.get(0),
            parse_cn_or_ascii_u32(&cap[1]).filter(|&d| (1..=3650).contains(&d)),
        ) {
            let start_date = today - Duration::days((days - 1) as i64);
            return Some(TimeExtraction {
                start_byte: m.start(),
                end_byte: m.end(),
                since: day_start(start_date, now),
                until: day_end(today, now),
                label: format!("最近{}天", days),
            });
        }
    }

    static RECENT_DAYS_EN_RE: OnceLock<Regex> = OnceLock::new();
    let recent_days_en = RECENT_DAYS_EN_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:last|past|recent)\s+(\d{1,4})\s+days?\b")
            .expect("recent_days_en regex")
    });
    if let Some(cap) = recent_days_en.captures(text) {
        if let (Some(m), Some(days)) = (
            cap.get(0),
            cap[1].parse::<u32>().ok().filter(|&d| (1..=3650).contains(&d)),
        ) {
            let start_date = today - Duration::days((days - 1) as i64);
            return Some(TimeExtraction {
                start_byte: m.start(),
                end_byte: m.end(),
                since: day_start(start_date, now),
                until: day_end(today, now),
                label: format!("最近{}天", days),
            });
        }
    }

    // 4. 相对周期短语（长模式优先）
    let relative_phrases: &[(&str, RelativeTimeKind)] = &[
        ("最近一个月", RelativeTimeKind::RecentMonth),
        ("最近1个月", RelativeTimeKind::RecentMonth),
        ("过去一个月", RelativeTimeKind::RecentMonth),
        ("近一个月", RelativeTimeKind::RecentMonth),
        ("近1个月", RelativeTimeKind::RecentMonth),
        ("最近一月", RelativeTimeKind::RecentMonth),
        ("近一月", RelativeTimeKind::RecentMonth),
        ("近1月", RelativeTimeKind::RecentMonth),
        ("最近半个月", RelativeTimeKind::RecentHalfMonth),
        ("近半个月", RelativeTimeKind::RecentHalfMonth),
        ("最近一星期", RelativeTimeKind::RecentWeek),
        ("近一星期", RelativeTimeKind::RecentWeek),
        ("最近一周", RelativeTimeKind::RecentWeek),
        ("过去一周", RelativeTimeKind::RecentWeek),
        ("最近1周", RelativeTimeKind::RecentWeek),
        ("近一周", RelativeTimeKind::RecentWeek),
        ("近1周", RelativeTimeKind::RecentWeek),
        ("上个月", RelativeTimeKind::LastMonth),
        ("上月", RelativeTimeKind::LastMonth),
        ("这个月", RelativeTimeKind::ThisMonth),
        ("本月", RelativeTimeKind::ThisMonth),
        ("这月", RelativeTimeKind::ThisMonth),
        ("上星期", RelativeTimeKind::LastWeek),
        ("上礼拜", RelativeTimeKind::LastWeek),
        ("上周", RelativeTimeKind::LastWeek),
        ("这星期", RelativeTimeKind::ThisWeek),
        ("本星期", RelativeTimeKind::ThisWeek),
        ("这礼拜", RelativeTimeKind::ThisWeek),
        ("本礼拜", RelativeTimeKind::ThisWeek),
        ("本周", RelativeTimeKind::ThisWeek),
        ("这周", RelativeTimeKind::ThisWeek),
        ("前天", RelativeTimeKind::DayBeforeYesterday),
        ("昨天", RelativeTimeKind::Yesterday),
        ("昨日", RelativeTimeKind::Yesterday),
        ("今天", RelativeTimeKind::Today),
        ("今日", RelativeTimeKind::Today),
        ("去年", RelativeTimeKind::LastYear),
        ("上年", RelativeTimeKind::LastYear),
        ("今年", RelativeTimeKind::ThisYear),
        ("本年", RelativeTimeKind::ThisYear),
    ];

    for &(phrase, kind) in relative_phrases {
        if let Some(start) = text.find(phrase) {
            let (since, until, label) = resolve_relative_time(kind, now);
            return Some(TimeExtraction {
                start_byte: start,
                end_byte: start + phrase.len(),
                since,
                until,
                label,
            });
        }
    }

    // 英文相对时间短语
    static EN_REL_RE: OnceLock<Regex> = OnceLock::new();
    let en_rel = EN_REL_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(today|yesterday|this\s+week|last\s+week|this\s+month|last\s+month|this\s+year|last\s+year)\b",
        )
        .expect("en_rel regex")
    });
    if let Some(m) = en_rel.find(text) {
        let normalized = collapse_whitespace(&m.as_str().to_ascii_lowercase());
        let kind = match normalized.as_str() {
            "today" => RelativeTimeKind::Today,
            "yesterday" => RelativeTimeKind::Yesterday,
            "this week" => RelativeTimeKind::ThisWeek,
            "last week" => RelativeTimeKind::LastWeek,
            "this month" => RelativeTimeKind::ThisMonth,
            "last month" => RelativeTimeKind::LastMonth,
            "this year" => RelativeTimeKind::ThisYear,
            "last year" => RelativeTimeKind::LastYear,
            _ => return None,
        };
        let (since, until, label) = resolve_relative_time(kind, now);
        return Some(TimeExtraction {
            start_byte: m.start(),
            end_byte: m.end(),
            since,
            until,
            label,
        });
    }

    // 5. 纯月份：11月 / 3月份（若大于当前月份则回推至去年，贴合找回历史笔记心智）
    static MONTH_ONLY_RE: OnceLock<Regex> = OnceLock::new();
    let month_only = MONTH_ONLY_RE.get_or_init(|| {
        Regex::new(r"(\d{1,2})\s*月份?").expect("month_only regex")
    });
    for cap in month_only.captures_iter(text) {
        let Some(m) = cap.get(0) else {
            continue;
        };
        if !has_non_digit_boundaries(text, m.start(), m.end()) {
            continue;
        }
        // 若紧跟「日」或「号」（允许中间有空白），不在此截断
        let after_trimmed = text[m.end()..].trim_start();
        if after_trimmed.starts_with('日') || after_trimmed.starts_with('号') {
            continue;
        }
        if let Ok(mo) = cap[1].parse::<u32>() {
            if (1..=12).contains(&mo) {
                let year = if mo > today.month() {
                    today.year() - 1
                } else {
                    today.year()
                };
                let (first, last) = month_bounds(year, mo);
                return Some(TimeExtraction {
                    start_byte: m.start(),
                    end_byte: m.end(),
                    since: day_start(first, now),
                    until: day_end(last, now),
                    label: format!("{:04}-{:02}", year, mo),
                });
            }
        }
    }

    None
}

#[derive(Debug, Clone, Copy)]
enum RelativeTimeKind {
    Today,
    Yesterday,
    DayBeforeYesterday,
    ThisWeek,
    LastWeek,
    ThisMonth,
    LastMonth,
    ThisYear,
    LastYear,
    RecentWeek,
    RecentHalfMonth,
    RecentMonth,
}

fn resolve_relative_time(
    kind: RelativeTimeKind,
    now: DateTime<Local>,
) -> (DateTime<Local>, DateTime<Local>, String) {
    let today = now.date_naive();
    match kind {
        RelativeTimeKind::Today => (day_start(today, now), day_end(today, now), "今天".into()),
        RelativeTimeKind::Yesterday => {
            let d = today - Duration::days(1);
            (day_start(d, now), day_end(d, now), "昨天".into())
        }
        RelativeTimeKind::DayBeforeYesterday => {
            let d = today - Duration::days(2);
            (day_start(d, now), day_end(d, now), "前天".into())
        }
        RelativeTimeKind::ThisWeek => {
            let offset = today.weekday().num_days_from_monday() as i64;
            let monday = today - Duration::days(offset);
            let sunday = monday + Duration::days(6);
            (day_start(monday, now), day_end(sunday, now), "本周".into())
        }
        RelativeTimeKind::LastWeek => {
            let offset = today.weekday().num_days_from_monday() as i64;
            let this_monday = today - Duration::days(offset);
            let last_monday = this_monday - Duration::days(7);
            let last_sunday = this_monday - Duration::days(1);
            (
                day_start(last_monday, now),
                day_end(last_sunday, now),
                "上周".into(),
            )
        }
        RelativeTimeKind::ThisMonth => {
            let (first, last) = month_bounds(today.year(), today.month());
            (day_start(first, now), day_end(last, now), "本月".into())
        }
        RelativeTimeKind::LastMonth => {
            let (y, mo) = if today.month() == 1 {
                (today.year() - 1, 12)
            } else {
                (today.year(), today.month() - 1)
            };
            let (first, last) = month_bounds(y, mo);
            (day_start(first, now), day_end(last, now), "上个月".into())
        }
        RelativeTimeKind::ThisYear => {
            let first = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today);
            let last = NaiveDate::from_ymd_opt(today.year(), 12, 31).unwrap_or(today);
            (day_start(first, now), day_end(last, now), "今年".into())
        }
        RelativeTimeKind::LastYear => {
            let y = today.year().saturating_sub(1);
            let first = NaiveDate::from_ymd_opt(y, 1, 1).unwrap_or(today);
            let last = NaiveDate::from_ymd_opt(y, 12, 31).unwrap_or(today);
            (day_start(first, now), day_end(last, now), "去年".into())
        }
        RelativeTimeKind::RecentWeek => {
            let start = today - Duration::days(6);
            (day_start(start, now), day_end(today, now), "最近7天".into())
        }
        RelativeTimeKind::RecentHalfMonth => {
            let start = today - Duration::days(14);
            (day_start(start, now), day_end(today, now), "最近15天".into())
        }
        RelativeTimeKind::RecentMonth => {
            let start = today - Duration::days(29);
            (day_start(start, now), day_end(today, now), "最近30天".into())
        }
    }
}

fn extract_explicit_hash_topics(
    working: &mut String,
    known_topics: &[String],
    max_total: usize,
) -> Vec<String> {
    if max_total == 0 {
        return Vec::new();
    }
    static EXPLICIT_TOPIC_RE: OnceLock<Regex> = OnceLock::new();
    let re = EXPLICIT_TOPIC_RE.get_or_init(|| {
        Regex::new(r"#([A-Za-z0-9_\-\u{4e00}-\u{9fff}]{1,24})").expect("explicit topic regex")
    });

    let mut sorted_known: Vec<&str> = known_topics
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect();
    sorted_known.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));

    let mut out: Vec<String> = Vec::new();
    let mut seen_lc: std::collections::HashSet<String> = std::collections::HashSet::new();

    while out.len() < max_total {
        let mut found_span: Option<(usize, usize, String)> = None;
        for cap in re.captures_iter(working) {
            let Some(full) = cap.get(0) else {
                continue;
            };
            if let Some(prev) = working[..full.start()].chars().next_back() {
                if prev.is_ascii_alphanumeric() || prev == '_' || prev == '-' {
                    continue;
                }
            }
            let captured = &cap[1];
            if captured.trim().is_empty() || captured.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let hash_start = full.start();
            let content_start = hash_start + 1;

            // 优先匹配已知瀑布流前缀
            let mut matched_known = None;
            for &known in &sorted_known {
                if let Some(prefix_len) = match_prefix_case_insensitive(captured, known) {
                    let tail = &captured[prefix_len..];
                    let boundary_ok = !known.is_ascii()
                        || tail
                            .chars()
                            .next()
                            .map(|c| !c.is_ascii_alphanumeric())
                            .unwrap_or(true);
                    if boundary_ok {
                        matched_known = Some((content_start + prefix_len, known.to_string()));
                        break;
                    }
                }
            }

            if let Some((end_byte, canonical)) = matched_known {
                found_span = Some((hash_start, end_byte, canonical));
                break;
            }

            let trimmed_len = trim_ad_hoc_hash_topic_len(captured);
            let raw_name = captured[..trimmed_len].trim().to_string();
            if !raw_name.is_empty() {
                found_span = Some((hash_start, content_start + trimmed_len, raw_name));
                break;
            }
        }

        let Some((start, end, name)) = found_span else {
            break;
        };
        working.replace_range(start..end, " ");
        if seen_lc.insert(name.to_lowercase()) {
            out.push(name);
        }
    }

    out
}

fn match_prefix_case_insensitive(text: &str, prefix: &str) -> Option<usize> {
    let mut text_chars = text.char_indices();
    let mut prefix_chars = prefix.chars();
    let mut end_byte = 0usize;
    loop {
        match prefix_chars.next() {
            None => return Some(end_byte),
            Some(pc) => match text_chars.next() {
                Some((idx, tc)) if tc.to_ascii_lowercase() == pc.to_ascii_lowercase() => {
                    end_byte = idx + tc.len_utf8();
                }
                _ => return None,
            },
        }
    }
}

fn trim_ad_hoc_hash_topic_len(captured: &str) -> usize {
    const DELIMITERS: &[&str] = &[
        "的", "和", "与", "跟", "在", "开会", "会议", "待办", "发来", "提到", "提的", "聊的",
        "聊过", "说的", "说过", "写的", "记的", "关于",
    ];
    let mut best_cut = captured.len();
    for (byte_idx, _) in captured.char_indices() {
        if captured[..byte_idx].chars().count() < 2 {
            continue;
        }
        let rest = &captured[byte_idx..];
        if DELIMITERS.iter().any(|d| rest.starts_with(d)) {
            best_cut = byte_idx;
            break;
        }
    }
    best_cut
}

fn extract_known_topics(
    working: &mut String,
    known_topics: &[String],
    already: &[String],
    max_total: usize,
) -> Vec<String> {
    if already.len() >= max_total {
        return Vec::new();
    }
    let mut candidates: Vec<&str> = known_topics
        .iter()
        .map(|t| t.trim())
        .filter(|t| t.chars().count() >= 2)
        .collect();
    candidates.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));

    let mut seen_lc: std::collections::HashSet<String> =
        already.iter().map(|t| t.to_lowercase()).collect();
    let mut out = Vec::new();

    for topic in candidates {
        if already.len() + out.len() >= max_total {
            break;
        }
        let lc = topic.to_lowercase();
        if seen_lc.contains(&lc) {
            continue;
        }
        if let Some((start, end)) = find_term_match(working, topic) {
            working.replace_range(start..end, " ");
            seen_lc.insert(lc);
            out.push(topic.to_string());
        }
    }
    out
}

fn extract_kind_and_todo(working: &mut String) -> (Option<String>, Option<bool>) {
    let mut kind: Option<String> = None;
    let mut has_todo: Option<bool> = None;

    // 1. 会议形态（优先级最高：会议里可同时出现待办，如「上周开会的待办事项」）
    const MEETING_TERMS: &[&str] = &[
        "会议纪要",
        "会议记录",
        "会议笔记",
        "开会纪要",
        "开会记录",
        "录音纪要",
        "录音转写",
        "访谈记录",
        "面谈记录",
        "复盘会",
        "评审会",
        "讨论会",
        "对齐会",
        "同步会",
        "沟通会",
        "周会",
        "例会",
        "站会",
        "开会",
        "会议",
        "meeting minutes",
        "meeting notes",
        "meetings",
        "meeting",
        "standup",
    ];
    if remove_matching_terms(working, MEETING_TERMS) {
        kind = Some("meeting".to_string());
    }

    // 2. 待办意图（设置 has_todo = Some(true)，若尚未命中更具体形态则设 note_kind_hint = "todo"）
    const TODO_TERMS: &[&str] = &[
        "未完成待办",
        "待办事项",
        "待办清单",
        "任务清单",
        "行动项",
        "未完成的",
        "未完成",
        "待完成",
        "待处理",
        "待跟进",
        "待办",
        "action items",
        "todo list",
        "to-do",
        "todos",
        "todo",
        "unfinished",
        "checklist",
    ];
    if remove_matching_terms(working, TODO_TERMS) {
        has_todo = Some(true);
        if kind.is_none() {
            kind = Some("todo".to_string());
        }
    }

    // 3. 灵感 / 想法形态
    const IDEA_TERMS: &[&str] = &[
        "灵感记录",
        "灵感笔记",
        "想法记录",
        "头脑风暴",
        "奇思妙想",
        "脑暴",
        "灵感",
        "点子",
        "想法",
        "随想",
        "brainstorm",
        "ideas",
        "idea",
    ];
    if kind.is_none() && remove_matching_terms(working, IDEA_TERMS) {
        kind = Some("idea".to_string());
    }

    // 4. 参考 / 资料形态
    const REFERENCE_TERMS: &[&str] = &[
        "参考资料",
        "技术文档",
        "资料归档",
        "文档资料",
        "收藏夹",
        "参考",
        "资料",
        "摘录",
        "书签",
        "references",
        "reference",
        "bookmarks",
        "bookmark",
    ];
    if kind.is_none() && remove_matching_terms(working, REFERENCE_TERMS) {
        kind = Some("reference".to_string());
    }

    (kind, has_todo)
}

/// 在 `working` 中移除命中的所有候选词（支持一句中同时出现「未完成」和「待办」等组合词）
fn remove_matching_terms(working: &mut String, terms: &[&str]) -> bool {
    let mut matched = false;
    for &term in terms {
        while let Some((start, end)) = find_term_match(working, term) {
            working.replace_range(start..end, " ");
            matched = true;
        }
    }
    matched
}

/// 在 `haystack` 中进行不区分 ASCII 大小写的词项匹配；
/// 若 `needle` 仅含 ASCII 字母数字/空格/连字符，强制左右词边界防止误切英文单词（如 `AI` 不匹配 `email`）。
fn find_term_match(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let is_ascii_only = needle.is_ascii();
    if is_ascii_only {
        let lower_hay = haystack.to_ascii_lowercase();
        let lower_needle = needle.to_ascii_lowercase();
        let mut search_from = 0usize;
        while let Some(rel) = lower_hay[search_from..].find(&lower_needle) {
            let start = search_from + rel;
            let end = start + lower_needle.len();
            let left_ok = haystack[..start]
                .chars()
                .next_back()
                .map(|c| !c.is_ascii_alphanumeric())
                .unwrap_or(true);
            let right_ok = haystack[end..]
                .chars()
                .next()
                .map(|c| !c.is_ascii_alphanumeric())
                .unwrap_or(true);
            if left_ok && right_ok {
                return Some((start, end));
            }
            search_from = start + 1;
        }
        None
    } else {
        // 含中文/Unicode 词项：按字符做大小写不敏感匹配，保证返回原始 haystack 的精确字节切片
        let needle_chars: Vec<char> = needle.chars().map(|c| c.to_ascii_lowercase()).collect();
        let hay_indices: Vec<(usize, char)> = haystack
            .char_indices()
            .map(|(idx, c)| (idx, c.to_ascii_lowercase()))
            .collect();
        if needle_chars.len() > hay_indices.len() {
            return None;
        }
        for i in 0..=hay_indices.len() - needle_chars.len() {
            let mut ok = true;
            for j in 0..needle_chars.len() {
                if hay_indices[i + j].1 != needle_chars[j] {
                    ok = false;
                    break;
                }
            }
            if ok {
                let start = hay_indices[i].0;
                let end = if i + needle_chars.len() < hay_indices.len() {
                    hay_indices[i + needle_chars.len()].0
                } else {
                    haystack.len()
                };
                return Some((start, end));
            }
        }
        None
    }
}

/// 清洗剔除结构化槽位后残余的查询虚词、连接词、转述短语与标点
fn clean_semantic_query(raw_remaining: &str) -> String {
    // 1. 标点替换为空格
    let punct_cleaned: String = raw_remaining
        .chars()
        .map(|c| {
            if matches!(
                c,
                '，' | ',' | '。' | '；' | ';' | '：' | ':' | '、' | '？' | '?' | '！' | '!'
                    | '（' | '）' | '(' | ')' | '【' | '】' | '[' | ']' | '「' | '」'
                    | '《' | '》' | '"' | '\'' | '“' | '”' | '‘' | '’' | '/' | '\\'
            ) {
                ' '
            } else {
                c
            }
        })
        .collect();

    const LEADING_FILLERS: &[&str] = &[
        "帮我找一下",
        "帮我查一下",
        "帮我搜一下",
        "帮我看看",
        "帮我找",
        "帮我查",
        "帮我搜",
        "帮我看",
        "我想找",
        "我要找",
        "找一下",
        "查一下",
        "搜一下",
        "看一下",
        "有没有",
        "有哪些",
        "有什么",
        "请问",
        "查找",
        "搜索",
        "查询",
        "列出",
        "看看",
        "寻找",
        "关于",
        "有关",
        "涉及",
        "提到的",
        "提过的",
        "聊到的",
        "聊过的",
        "说过的",
        "讲过的",
        "讨论过的",
        "讨论的",
        "沟通的",
        "谈到的",
        "谈过的",
        "记录的",
        "收藏的",
        "整理的",
        "提的",
        "说的",
        "聊的",
        "讲的",
        "写的",
        "记的",
        "里提的",
        "中提的",
        "里说的",
        "中说的",
        "上的",
        "里的",
        "中的",
        "和",
        "与",
        "跟",
        "同",
        "给",
        "向",
        "对",
        "在",
        "于",
        "从",
        "把",
        "由",
        "的",
        "了",
        "过",
    ];

    const TRAILING_FILLERS: &[&str] = &[
        "的笔记",
        "的记录",
        "的内容",
        "的卡片",
        "的事项",
        "的讨论",
        "的东西",
        "笔记",
        "记录",
        "卡片",
        "事项",
        "内容",
        "的",
        "吗",
        "呢",
        "吧",
        "呀",
        "啊",
    ];

    const EN_STOPWORDS: &[&str] = &[
        "about", "with", "from", "for", "in", "on", "of", "the", "a", "an", "my", "all",
        "notes", "note", "find", "search", "show", "list", "me", "and", "or", "that", "which",
    ];

    let mut kept_segments: Vec<String> = Vec::new();
    for part in punct_cleaned.split_whitespace() {
        let mut s = part.trim();
        if s.is_empty() {
            continue;
        }
        if s.is_ascii() && EN_STOPWORDS.contains(&s.to_ascii_lowercase().as_str()) {
            continue;
        }

        // 迭代剥离中文段首连接/转述虚词和段尾泛指载体后缀
        loop {
            let before = s;
            for &prefix in LEADING_FILLERS {
                if let Some(rest) = s.strip_prefix(prefix) {
                    s = rest.trim();
                    break;
                }
            }
            for &suffix in TRAILING_FILLERS {
                if let Some(rest) = s.strip_suffix(suffix) {
                    s = rest.trim();
                    break;
                }
            }
            if s == before || s.is_empty() {
                break;
            }
        }

        if s.is_empty() {
            continue;
        }
        if s.is_ascii() && EN_STOPWORDS.contains(&s.to_ascii_lowercase().as_str()) {
            continue;
        }
        // 丢弃孤立单字纯虚词
        if matches!(
            s,
            "的" | "地" | "得" | "和" | "与" | "跟" | "在" | "于" | "里" | "中" | "上" | "下"
                | "提" | "说" | "聊" | "看" | "找" | "查" | "搜" | "有" | "吗" | "呢" | "吧"
        ) {
            continue;
        }
        kept_segments.push(s.to_string());
    }

    kept_segments.join(" ")
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn has_non_digit_boundaries(text: &str, start: usize, end: usize) -> bool {
    let left_ok = text[..start]
        .chars()
        .next_back()
        .map(|c| !c.is_ascii_digit())
        .unwrap_or(true);
    let right_ok = text[end..]
        .chars()
        .next()
        .map(|c| !c.is_ascii_digit())
        .unwrap_or(true);
    left_ok && right_ok
}

fn parse_valid_ym(y_str: &str, m_str: &str) -> Option<(i32, u32)> {
    let y: i32 = y_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    if (1970..=2100).contains(&y) && (1..=12).contains(&m) {
        Some((y, m))
    } else {
        None
    }
}

fn parse_valid_ymd(y_str: &str, m_str: &str, d_str: &str) -> Option<NaiveDate> {
    let (y, m) = parse_valid_ym(y_str, m_str)?;
    let d: u32 = d_str.parse().ok()?;
    NaiveDate::from_ymd_opt(y, m, d)
}

fn month_bounds(year: i32, month: u32) -> (NaiveDate, NaiveDate) {
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("valid first day of month");
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next_first = NaiveDate::from_ymd_opt(next_y, next_m, 1).expect("valid next month");
    let last = next_first - Duration::days(1);
    (first, last)
}

/// 将 `NaiveDate` 安全转换为本地时区当日 00:00:00（容忍夏令时跳变，永不 panic）
fn day_start(date: NaiveDate, fallback: DateTime<Local>) -> DateTime<Local> {
    let naive = date
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 is always valid");
    naive_to_local_safe(naive, fallback)
}

/// 将 `NaiveDate` 安全转换为本地时区当日 23:59:59.999999999（容忍夏令时跳变，永不 panic）
fn day_end(date: NaiveDate, fallback: DateTime<Local>) -> DateTime<Local> {
    let naive = date
        .and_hms_nano_opt(23, 59, 59, 999_999_999)
        .expect("23:59:59.999999999 is always valid");
    naive_to_local_safe(naive, fallback)
}

fn naive_to_local_safe(naive: NaiveDateTime, fallback: DateTime<Local>) -> DateTime<Local> {
    match Local.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt,
        LocalResult::Ambiguous(earliest, _) => earliest,
        LocalResult::None => {
            // 极少数夏令时春季跳变导致本地 00:00 不存在时，向后顺延 1 小时安全落地
            let shifted = naive + Duration::hours(1);
            match Local.from_local_datetime(&shifted) {
                LocalResult::Single(dt) => dt,
                LocalResult::Ambiguous(earliest, _) => earliest,
                LocalResult::None => fallback,
            }
        }
    }
}

/// 解析阿拉伯数字或常见中文数字（1~99）
fn parse_cn_or_ascii_u32(s: &str) -> Option<u32> {
    if let Ok(n) = s.parse::<u32>() {
        return Some(n);
    }
    let digit = |c: char| -> Option<u32> {
        match c {
            '一' => Some(1),
            '二' | '两' => Some(2),
            '三' => Some(3),
            '四' => Some(4),
            '五' => Some(5),
            '六' => Some(6),
            '七' => Some(7),
            '八' => Some(8),
            '九' => Some(9),
            _ => None,
        }
    };
    let chars: Vec<char> = s.chars().collect();
    match chars.as_slice() {
        ['十'] => Some(10),
        [c] => digit(*c),
        ['十', b] => Some(10 + digit(*b)?),
        [a, '十'] => Some(digit(*a)? * 10),
        [a, '十', b] => Some(digit(*a)? * 10 + digit(*b)?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    fn fixed_now(year: i32, month: u32, day: u32) -> DateTime<Local> {
        let naive = NaiveDate::from_ymd_opt(year, month, day)
            .unwrap()
            .and_hms_opt(14, 30, 0)
            .unwrap();
        match Local.from_local_datetime(&naive) {
            LocalResult::Single(dt) => dt,
            LocalResult::Ambiguous(dt, _) => dt,
            LocalResult::None => Local::now(),
        }
    }

    fn sample_topics() -> Vec<String> {
        vec![
            "远邦".into(),
            "销售流程需求".into(),
            "张总".into(),
            "Mote".into(),
            "AI".into(),
            "系统架构".into(),
            "产品设计".into(),
            "客户沟通".into(),
            "技术债".into(),
        ]
    }

    #[test]
    fn parses_last_month_single_topic_meeting_and_preserves_other_terms_in_semantic_query() {
        // 2026-12-18 (周五)
        let now = fixed_now(2026, 12, 18);
        let parsed = parse_natural_query(
            "上个月和远邦开会提的销售流程需求导出需求",
            now,
            &sample_topics(),
        );
        assert_eq!(parsed.raw_query, "上个月和远邦开会提的销售流程需求导出需求");
        // 单流极简原则：只拆出最长匹配的 1 个主瀑布流，其余关键词留在 semantic_query 走全文/语义召回
        assert_eq!(parsed.topics, vec!["销售流程需求"]);
        assert_eq!(parsed.topic.as_deref(), Some("销售流程需求"));
        assert_eq!(parsed.note_kind_hint.as_deref(), Some("meeting"));
        assert_eq!(parsed.time_label.as_deref(), Some("上个月"));
        assert!(parsed.semantic_query.contains("远邦"));
        assert!(parsed.semantic_query.contains("导出需求"));
        assert_eq!(
            parsed.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()
        );
        assert_eq!(
            parsed.until.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
        );
    }

    #[test]
    fn parses_last_week_unfinished_todos() {
        // 2026-12-18 是周五 -> 本周一 2026-12-14 -> 上周为 2026-12-07 ~ 2026-12-13
        let now = fixed_now(2026, 12, 18);
        let parsed = parse_natural_query("上周未完成的待办", now, &sample_topics());
        assert_eq!(parsed.time_label.as_deref(), Some("上周"));
        assert_eq!(parsed.has_todo, Some(true));
        assert_eq!(parsed.note_kind_hint.as_deref(), Some("todo"));
        assert_eq!(parsed.semantic_query, "");
        assert_eq!(
            parsed.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 7).unwrap()
        );
        assert_eq!(
            parsed.until.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()
        );
    }

    #[test]
    fn parses_absolute_year_month_and_topic() {
        let now = fixed_now(2026, 12, 18);
        let parsed = parse_natural_query("2026年11月关于系统架构的笔记", now, &sample_topics());
        assert_eq!(parsed.time_label.as_deref(), Some("2026-11"));
        assert_eq!(parsed.topic.as_deref(), Some("系统架构"));
        assert_eq!(parsed.topics, vec!["系统架构"]);
        assert_eq!(parsed.semantic_query, "");
        assert_eq!(
            parsed.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()
        );
        assert_eq!(
            parsed.until.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
        );
    }

    #[test]
    fn parses_recent_days_topic_and_meeting_minutes() {
        let now = fixed_now(2026, 12, 18);
        let parsed = parse_natural_query("最近7天张总的会议纪要", now, &sample_topics());
        assert_eq!(parsed.time_label.as_deref(), Some("最近7天"));
        assert_eq!(parsed.topics, vec!["张总"]);
        assert_eq!(parsed.note_kind_hint.as_deref(), Some("meeting"));
        assert_eq!(parsed.semantic_query, "");
        assert_eq!(
            parsed.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 12).unwrap()
        );
        assert_eq!(
            parsed.until.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 18).unwrap()
        );
    }

    #[test]
    fn parses_explicit_hash_topics_both_known_and_ad_hoc() {
        let now = fixed_now(2026, 12, 18);
        // 单流极简原则：多个 #流仅取首个作为主瀑布流，其余留在 semantic_query
        let p1 = parse_natural_query("今天#远邦 #销售流程需求 合同条款", now, &sample_topics());
        assert_eq!(p1.topics, vec!["远邦"]);
        assert_eq!(p1.topic.as_deref(), Some("远邦"));
        assert_eq!(p1.time_label.as_deref(), Some("今天"));
        assert!(p1.semantic_query.contains("销售流程需求"));
        assert!(p1.semantic_query.contains("合同条款"));

        let p2 = parse_natural_query("昨天#新客户发来的报价单", now, &sample_topics());
        assert_eq!(p2.topics, vec!["新客户"]);
        assert_eq!(p2.time_label.as_deref(), Some("昨天"));
        assert_eq!(
            p2.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 17).unwrap()
        );
        assert_eq!(p2.semantic_query, "发来的报价单");
    }

    #[test]
    fn parses_meeting_with_todos_without_overwriting_kind() {
        let now = fixed_now(2026, 12, 18);
        let parsed = parse_natural_query("本周和远邦开会的待办事项", now, &sample_topics());
        assert_eq!(parsed.time_label.as_deref(), Some("本周"));
        assert_eq!(parsed.topics, vec!["远邦"]);
        assert_eq!(parsed.note_kind_hint.as_deref(), Some("meeting"));
        assert_eq!(parsed.has_todo, Some(true));
        assert_eq!(parsed.semantic_query, "");
    }

    #[test]
    fn parses_cross_year_last_month_and_leap_year_february() {
        let jan = fixed_now(2026, 1, 10);
        let p_last = parse_natural_query("上个月的总结", jan, &[]);
        assert_eq!(p_last.time_label.as_deref(), Some("上个月"));
        assert_eq!(
            p_last.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2025, 12, 1).unwrap()
        );
        assert_eq!(
            p_last.until.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2025, 12, 31).unwrap()
        );

        let p_leap = parse_natural_query("2024-02 架构评审", jan, &[]);
        assert_eq!(p_leap.time_label.as_deref(), Some("2024-02"));
        assert_eq!(
            p_leap.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2024, 2, 1).unwrap()
        );
        assert_eq!(
            p_leap.until.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2024, 2, 29).unwrap()
        );
        assert_eq!(p_leap.semantic_query, "架构评审");
    }

    #[test]
    fn parses_month_only_with_past_year_rollover() {
        let mar = fixed_now(2026, 3, 15);
        // 3 月查 11 月 -> 回推至 2025-11
        let p_past = parse_natural_query("11月的财务复盘", mar, &[]);
        assert_eq!(p_past.time_label.as_deref(), Some("2025-11"));
        assert_eq!(
            p_past.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2025, 11, 1).unwrap()
        );
        assert_eq!(p_past.semantic_query, "财务复盘");

        // 3 月查 2 月 -> 当年 2026-02
        let p_same = parse_natural_query("2月上线计划", mar, &[]);
        assert_eq!(p_same.time_label.as_deref(), Some("2026-02"));
        assert_eq!(
            p_same.until.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 2, 28).unwrap()
        );
        assert_eq!(p_same.semantic_query, "上线计划");
    }

    #[test]
    fn parses_relative_periods_cn_and_years() {
        let now = fixed_now(2026, 12, 18);

        let p_dby = parse_natural_query("前天写的部署脚本", now, &[]);
        assert_eq!(p_dby.time_label.as_deref(), Some("前天"));
        assert_eq!(
            p_dby.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 16).unwrap()
        );
        assert_eq!(p_dby.semantic_query, "部署脚本");

        let p_week = parse_natural_query("近一周性能压测", now, &[]);
        assert_eq!(p_week.time_label.as_deref(), Some("最近7天"));
        assert_eq!(p_week.semantic_query, "性能压测");

        let p_month = parse_natural_query("最近一个月接口文档", now, &[]);
        assert_eq!(p_month.time_label.as_deref(), Some("最近30天"));
        assert_eq!(p_month.semantic_query, "接口文档");

        let p_cn_num = parse_natural_query("近三天崩溃日志", now, &[]);
        assert_eq!(p_cn_num.time_label.as_deref(), Some("最近3天"));
        assert_eq!(
            p_cn_num.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 12, 16).unwrap()
        );
        assert_eq!(p_cn_num.semantic_query, "崩溃日志");

        let p_last_year = parse_natural_query("去年年终总结", now, &[]);
        assert_eq!(p_last_year.time_label.as_deref(), Some("去年"));
        assert_eq!(
            p_last_year.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()
        );
        assert_eq!(
            p_last_year.until.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2025, 12, 31).unwrap()
        );
        assert_eq!(p_last_year.semantic_query, "年终总结");

        let p_this_year = parse_natural_query("今年产品规划", now, &[]);
        assert_eq!(p_this_year.time_label.as_deref(), Some("今年"));
        assert_eq!(
            p_this_year.since.unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()
        );
        assert_eq!(p_this_year.semantic_query, "产品规划");
    }

    #[test]
    fn parses_idea_and_reference_hints() {
        let now = fixed_now(2026, 12, 18);
        let p_idea = parse_natural_query("本月关于交互优化的灵感", now, &sample_topics());
        assert_eq!(p_idea.time_label.as_deref(), Some("本月"));
        assert_eq!(p_idea.note_kind_hint.as_deref(), Some("idea"));
        assert_eq!(p_idea.semantic_query, "交互优化");

        let p_ref = parse_natural_query("去年收藏的 Rust 参考资料", now, &sample_topics());
        assert_eq!(p_ref.time_label.as_deref(), Some("去年"));
        assert_eq!(p_ref.note_kind_hint.as_deref(), Some("reference"));
        assert_eq!(p_ref.semantic_query, "Rust");
    }

    #[test]
    fn parses_english_natural_queries_and_respects_ascii_boundaries() {
        let now = fixed_now(2026, 12, 18);
        let topics = sample_topics();
        let p_en = parse_natural_query(
            "last week meeting with Mote about export api",
            now,
            &topics,
        );
        assert_eq!(p_en.time_label.as_deref(), Some("上周"));
        assert_eq!(p_en.topics, vec!["Mote"]);
        assert_eq!(p_en.note_kind_hint.as_deref(), Some("meeting"));
        assert_eq!(p_en.semantic_query, "export api");

        let p_todo = parse_natural_query("unfinished todos from last 5 days", now, &topics);
        assert_eq!(p_todo.time_label.as_deref(), Some("最近5天"));
        assert_eq!(p_todo.has_todo, Some(true));
        assert_eq!(p_todo.note_kind_hint.as_deref(), Some("todo"));
        assert_eq!(p_todo.semantic_query, "");

        // 英文短词 "AI" 绝不能误匹配 "email" 中的子串
        let p_safe = parse_natural_query("email 告警 user@example.com", now, &topics);
        assert!(p_safe.topics.is_empty());
        assert!(!p_safe.has_structured_filters());
        assert_eq!(p_safe.semantic_query, "email 告警 user@example.com");
    }

    #[test]
    fn preserves_plain_keyword_query_and_time_bounds_precision() {
        let now = fixed_now(2026, 12, 18);
        let plain = parse_natural_query("Redis 缓存穿透", now, &[]);
        assert!(!plain.has_structured_filters());
        assert_eq!(plain.semantic_query, "Redis 缓存穿透");

        let today_q = parse_natural_query("今天 架构", now, &[]);
        let since = today_q.since.unwrap();
        let until = today_q.until.unwrap();
        assert_eq!((since.hour(), since.minute(), since.second()), (0, 0, 0));
        assert_eq!((until.hour(), until.minute(), until.second()), (23, 59, 59));
    }
}
