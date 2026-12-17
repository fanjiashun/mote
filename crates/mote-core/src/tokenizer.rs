use std::sync::OnceLock;

use jieba_rs::Jieba;

static JIEBA: OnceLock<Jieba> = OnceLock::new();

fn jieba() -> &'static Jieba {
    JIEBA.get_or_init(Jieba::new)
}

/// 可选预热 jieba 分词词典，避免首次交互搜索/新建时同步冷启动
pub fn warmup_tokenizer() {
    let _ = jieba();
}

/// 索引分词：对中文采用搜索引擎模式切词（兼顾长词与子词），英文/数字统一小写，过滤纯标点与 NUL 字符。
/// 单缓冲直写，避免产生海量中间 `Vec<String>` 堆分配。
pub fn tokenize_for_index(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let raw_tokens = jieba().cut_for_search(text, true);
    let mut out = String::with_capacity(text.len().saturating_add(text.len() / 2));
    for tok in raw_tokens {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        if trimmed.is_ascii() {
            for b in trimmed.bytes() {
                if b != 0 {
                    out.push((b.to_ascii_lowercase()) as char);
                }
            }
        } else {
            for ch in trimmed.chars() {
                if ch == '\0' {
                    continue;
                }
                if ch.is_ascii() {
                    out.push(ch.to_ascii_lowercase());
                } else {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
        }
    }
    out
}

/// 查询分词：对用户输入切出核心检索词项（自动剔除 NUL 控制字符）
pub fn tokenize_for_query(query: &str) -> Vec<String> {
    tokenize_vec(query, false)
}

pub fn tokenize_vec(text: &str, search_mode: bool) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let raw_tokens = if search_mode {
        jieba().cut_for_search(text, true)
    } else {
        jieba().cut(text, true)
    };

    let mut out = Vec::with_capacity(raw_tokens.len());
    for tok in raw_tokens {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }
        let lower: String = if trimmed.contains('\0') {
            trimmed.chars().filter(|&c| c != '\0').flat_map(|c| c.to_lowercase()).collect()
        } else {
            trimmed.to_lowercase()
        };
        if !lower.is_empty() {
            out.push(lower);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_chinese_and_english_mixed() {
        let s = tokenize_for_index("自动归类和SQLite FTS5中文搜索");
        assert!(s.contains("自动"));
        assert!(s.contains("归类"));
        assert!(s.contains("sqlite"));
        assert!(s.contains("fts5"));
        assert!(s.contains("搜索"));
    }
}
