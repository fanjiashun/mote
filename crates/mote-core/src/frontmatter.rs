use chrono::{DateTime, Local};
use rand::Rng;

use crate::error::{MoteError, Result};
use crate::model::{NoteKind, NoteMeta, TitleSource};

const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// 生成稳定且按时间字典序可排的笔记 ID：YYYYMMDD-HHMMSS-xxxx
pub fn generate_note_id(now: DateTime<Local>) -> String {
    let mut rng = rand::thread_rng();
    let suffix: String = (0..4)
        .map(|_| {
            let idx = rng.gen_range(0..ID_ALPHABET.len());
            ID_ALPHABET[idx] as char
        })
        .collect();
    format!("{}-{}", now.format("%Y%m%d-%H%M%S"), suffix)
}

/// 防止路径穿越或非法字符
pub fn validate_note_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 80 {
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

/// 将 NoteMeta 与正文序列化为标准 Markdown + YAML Frontmatter
pub fn serialize_note_file(meta: &NoteMeta, body: &str) -> Result<String> {
    let yaml = serde_yaml::to_string(meta)?;
    let yaml_trimmed = yaml.trim_start_matches("---\n").trim_end();
    let body_normalized = body.trim_start_matches('\n');
    if body_normalized.is_empty() {
        Ok(format!("---\n{}\n---\n", yaml_trimmed))
    } else if body_normalized.ends_with('\n') {
        Ok(format!("---\n{}\n---\n\n{}", yaml_trimmed, body_normalized))
    } else {
        Ok(format!("---\n{}\n---\n\n{}\n", yaml_trimmed, body_normalized))
    }
}

/// 解析 Markdown + YAML Frontmatter；如果文件没有 Frontmatter（如外部直接放入的 .md），
/// 则返回 `(None, full_content)`，由调用方优雅补齐元数据。
/// 兼容 UTF-8 BOM、CRLF、分隔线尾随空格以及开头孤立水平分隔线 `---`。
pub fn parse_note_file(raw: &str) -> Result<(Option<NoteMeta>, String)> {
    let stripped_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized: std::borrow::Cow<'_, str> = if stripped_bom.contains('\r') {
        std::borrow::Cow::Owned(stripped_bom.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(stripped_bom)
    };

    // 第一行须为 `---`（允许行尾空白）
    let Some(first_nl) = normalized.find('\n') else {
        return Ok((None, normalized.into_owned()));
    };
    if normalized[..first_nl].trim_end() != "---" {
        return Ok((None, normalized.into_owned()));
    }

    let rest = &normalized[first_nl + 1..];
    let mut offset = 0usize;
    let mut end_idx = None;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches('\n').trim_end();
        if trimmed == "---" || trimmed == "..." {
            end_idx = Some((offset, offset + line.len()));
            break;
        }
        offset += line.len();
    }

    let Some((yaml_end, body_start)) = end_idx else {
        // 如果第一行只是孤立的 Markdown 水平分隔线（不含 YAML 键值特征），优雅降级为无 Frontmatter
        let looks_like_yaml = rest.lines().take(6).any(|l| {
            let t = l.trim();
            t.starts_with("id:") || t.starts_with("title:") || t.starts_with("created_at:")
        });
        if !looks_like_yaml {
            return Ok((None, normalized.into_owned()));
        }
        return Err(MoteError::Frontmatter(
            "unterminated YAML frontmatter block".to_string(),
        ));
    };

    let yaml_str = &rest[..yaml_end];
    let meta: NoteMeta = serde_yaml::from_str(yaml_str)
        .map_err(|e| MoteError::Frontmatter(e.to_string()))?;

    let mut body = &rest[body_start..];
    if let Some(stripped) = body.strip_prefix('\n') {
        body = stripped;
    }

    Ok((Some(meta), body.to_string()))
}

/// 快速原地替换 Markdown Frontmatter 中的 `topics` 与 `version` 字段（零 YAML 全量反序列化/重序列化开销）：
/// - 严格校验 `topics_locked: true`，若已锁定返回 `Ok(None)`；
/// - 若无法安全识别标准 `topics:` / `version:` 块则回退返回 `Ok(None)`，由调用方平滑降级到 `serde_yaml` 全量路径；
/// - 保证正文 Body 100% 字节级原样不变。
pub fn try_rewrite_topics_and_version_fast(
    raw: &str,
    new_topics: &[String],
) -> Result<Option<(u64, String)>> {
    let stripped_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    if stripped_bom.contains('\r') {
        return Ok(None);
    }
    let Some(first_nl) = stripped_bom.find('\n') else {
        return Ok(None);
    };
    if stripped_bom[..first_nl].trim_end() != "---" {
        return Ok(None);
    }

    let rest = &stripped_bom[first_nl + 1..];
    let mut offset = 0usize;
    let mut end_idx = None;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches('\n').trim_end();
        if trimmed == "---" || trimmed == "..." {
            end_idx = Some((offset, offset + line.len()));
            break;
        }
        offset += line.len();
    }
    let Some((yaml_end, body_rel_start)) = end_idx else {
        return Ok(None);
    };
    let yaml_str = &rest[..yaml_end];
    let closing_and_body = &rest[yaml_end..];

    // 安全检查：遇到任何复杂结构（如多行块标量 | / > 或非标准缩进）立刻回退完整解析
    let mut locked = false;
    let mut version: Option<u64> = None;
    let mut lines: Vec<&str> = yaml_str.lines().collect();
    let mut version_line_idx: Option<usize> = None;
    let mut topics_start_idx: Option<usize> = None;
    let mut topics_end_idx: Option<usize> = None;

    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("topic_sources:") {
            // 含单标签来源映射时回退完整 YAML 序列化，确保 topics 与 topic_sources 严格一致
            return Ok(None);
        }
        if let Some(val) = line.strip_prefix("topics_locked:") {
            if val.trim() == "true" {
                locked = true;
            }
        } else if let Some(val) = line.strip_prefix("version:") {
            version = val.trim().parse::<u64>().ok();
            version_line_idx = Some(i);
        } else if let Some(val) = line.strip_prefix("topics:") {
            let trimmed = val.trim();
            topics_start_idx = Some(i);
            if trimmed == "[]" || (trimmed.starts_with('[') && trimmed.ends_with(']')) {
                topics_end_idx = Some(i + 1);
            } else if trimmed.is_empty() {
                let mut j = i + 1;
                while j < lines.len() {
                    let sub = lines[j];
                    if sub.starts_with("- ") || sub.starts_with("  - ") || sub.starts_with("\t- ") {
                        j += 1;
                    } else if sub.trim().is_empty() {
                        j += 1;
                    } else {
                        break;
                    }
                }
                topics_end_idx = Some(j);
                i = j;
                continue;
            } else {
                // 非标准 topics 格式，回退完整 YAML
                return Ok(None);
            }
        }
        i += 1;
    }

    if locked {
        return Ok(None);
    }
    let (Some(ver), Some(v_idx), Some(t_start), Some(t_end)) =
        (version, version_line_idx, topics_start_idx, topics_end_idx)
    else {
        return Ok(None);
    };

    // 如果包含非简单引号/特殊 YAML 字符的主题，使用 serde_yaml 仅序列化单个 topics 字段确保 100% YAML 合法
    let topics_yaml = if new_topics.is_empty() {
        "topics: []\n".to_string()
    } else {
        let mut s = String::with_capacity(new_topics.len() * 24 + 8);
        s.push_str("topics:\n");
        for t in new_topics {
            if t.contains('\n')
                || t.contains(':')
                || t.contains('#')
                || t.contains('"')
                || t.contains('\'')
                || t.contains('[')
                || t.contains(']')
                || t.contains('{')
                || t.contains('}')
                || t.starts_with(' ')
                || t.ends_with(' ')
                || t.starts_with('-')
                || t.starts_with('*')
                || t.starts_with('&')
                || t.starts_with('!')
            {
                let encoded = serde_yaml::to_string(t)?;
                let single = encoded.trim_start_matches("---\n").trim();
                s.push_str("- ");
                s.push_str(single);
                s.push('\n');
            } else {
                s.push_str("- ");
                s.push_str(t);
                s.push('\n');
            }
        }
        s
    };

    let new_ver = ver + 1;
    let ver_line = format!("version: {}", new_ver);
    let _ = body_rel_start;

    let mut out = String::with_capacity(stripped_bom.len() + topics_yaml.len() + 16);
    out.push_str("---\n");
    let mut idx = 0usize;
    while idx < lines.len() {
        if idx == t_start {
            out.push_str(&topics_yaml);
            idx = t_end;
            continue;
        }
        if idx == v_idx {
            out.push_str(&ver_line);
            out.push('\n');
        } else {
            out.push_str(lines[idx]);
            out.push('\n');
        }
        idx += 1;
    }
    let _ = &mut lines;
    out.push_str(closing_and_body);
    Ok(Some((new_ver, out)))
}

pub fn fallback_meta_from_raw(id: String, body: &str, now: DateTime<Local>) -> NoteMeta {
    NoteMeta {
        id,
        title: String::new(),
        title_source: TitleSource::Auto,
        created_at: now,
        updated_at: now,
        deleted_at: None,
        version: 1,
        topics: Vec::new(),
        topics_locked: false,
        topic_sources: std::collections::BTreeMap::new(),
        note_kind: NoteKind::Note,
        tags: Vec::new(),
        summary: body.chars().take(120).collect(),
        has_image: false,
        has_code: false,
        has_todo: false,
        has_link: false,
        has_audio: false,
        recordings: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_frontmatter_and_body() {
        let now = Local::now();
        let meta = NoteMeta {
            id: "20261216-190630-k8f2".into(),
            title: "测试笔记".into(),
            title_source: TitleSource::Auto,
            created_at: now,
            updated_at: now,
            deleted_at: None,
            version: 2,
            topics: vec!["产品设计".into(), "架构".into()],
            topics_locked: true,
            topic_sources: std::collections::BTreeMap::new(),
            note_kind: NoteKind::Note,
            tags: vec!["mote".into(), "极简".into()],
            summary: "一句话摘要".into(),
            has_image: true,
            has_code: false,
            has_todo: true,
            has_link: false,
            has_audio: false,
            recordings: Vec::new(),
        };
        let body = "第一行正文\n\n- [ ] 待办事项\n";
        let serialized = serialize_note_file(&meta, body).unwrap();
        let (parsed_meta, parsed_body) = parse_note_file(&serialized).unwrap();
        let parsed_meta = parsed_meta.unwrap();
        assert_eq!(parsed_meta.id, meta.id);
        assert_eq!(parsed_meta.version, 2);
        assert_eq!(parsed_meta.topics, meta.topics);
        assert!(parsed_meta.topics_locked);
        assert_eq!(parsed_body, body);
    }

    #[test]
    fn plain_markdown_without_frontmatter() {
        let raw = "# 无头笔记\n直接写的内容";
        let (meta, body) = parse_note_file(raw).unwrap();
        assert!(meta.is_none());
        assert_eq!(body, raw);
    }

    #[test]
    fn handles_utf8_bom_trailing_spaces_and_leading_horizontal_rule() {
        let now = Local::now();
        let meta = NoteMeta {
            id: "20261217-100000-bom1".into(),
            title: "BOM测试".into(),
            title_source: TitleSource::User,
            created_at: now,
            updated_at: now,
            deleted_at: None,
            version: 1,
            topics: vec!["测试".into()],
            topics_locked: false,
            topic_sources: std::collections::BTreeMap::new(),
            note_kind: NoteKind::Note,
            tags: Vec::new(),
            summary: "摘要".into(),
            has_image: false,
            has_code: false,
            has_todo: false,
            has_link: false,
            has_audio: false,
            recordings: Vec::new(),
        };
        let serialized = serialize_note_file(&meta, "正文内容\n").unwrap();
        // 加上 UTF-8 BOM、CRLF 和分隔线尾随空格
        let with_bom = format!(
            "\u{feff}{}",
            serialized
                .replacen("---\n", "---   \r\n", 1)
                .replace("\n---\n", "\r\n---  \r\n")
                .replace('\n', "\r\n")
        );
        let (parsed_meta, parsed_body) = parse_note_file(&with_bom).unwrap();
        assert_eq!(parsed_meta.unwrap().title, "BOM测试");
        assert_eq!(parsed_body.trim(), "正文内容");

        // 开头孤立 Markdown 水平分隔线应优雅降级为纯正文而不是报错
        let hr_only = "---\n这是一段以横线开头的普通笔记\n没有第二个分隔线";
        let (hr_meta, hr_body) = parse_note_file(hr_only).unwrap();
        assert!(hr_meta.is_none());
        assert_eq!(hr_body, hr_only);
    }

    #[test]
    fn legacy_frontmatter_with_entity_fields_deserializes_and_strips_on_save() {
        let legacy_raw = r#"---
id: 20261217-120000-leg1
title: 远邦需求同步
title_source: user
created_at: 2026-12-17T12:00:00+08:00
updated_at: 2026-12-17T12:00:00+08:00
version: 3
topics:
- 远邦
- 销售流程需求
topics_locked: false
entities:
- 远邦
pending_entities:
- 滤芯客户
entities_locked: true
note_kind: meeting
tags:
- 需求
summary: 远邦需求摘要
has_image: false
has_code: false
has_todo: false
has_link: false
has_audio: false
---

正文完好保留
"#;
        let (parsed_meta, body) = parse_note_file(legacy_raw).unwrap();
        let meta = parsed_meta.expect("legacy frontmatter should parse cleanly");
        assert_eq!(meta.id, "20261217-120000-leg1");
        assert_eq!(meta.topics, vec!["远邦", "销售流程需求"]);
        assert_eq!(meta.note_kind, NoteKind::Meeting);
        assert_eq!(body.trim(), "正文完好保留");

        // 重新写盘时不再输出任何遗留实体字段
        let rewritten = serialize_note_file(&meta, &body).unwrap();
        assert!(!rewritten.contains("entities:"));
        assert!(!rewritten.contains("pending_entities:"));
        assert!(!rewritten.contains("entities_locked:"));
        assert!(rewritten.contains("note_kind: meeting"));
    }
}
