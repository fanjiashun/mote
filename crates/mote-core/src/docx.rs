//! 纯 Rust 零依赖 Markdown → Word (.docx) 商务排版导出器。
//!
//! 严格遵循 ECMA-376 (Office Open XML) 与 PKZIP 2.0 规范，生成的 `.docx`
//! 兼容 Microsoft Word、WPS、Apple Pages、LibreOffice 与飞书文档，
//! 适用于将会议纪要或笔记修改润色后直接通过邮件发送给客户。

use chrono::Local;

use crate::templates::{SUMMARY_END_MARKER, SUMMARY_START_MARKER};

const CONTENT_TYPES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/>
</Types>"#;

const ROOT_RELS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

const DOCUMENT_RELS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>
</Relationships>"#;

const STYLES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault>
      <w:rPr>
        <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="PingFang SC" w:cs="Calibri"/>
        <w:color w:val="1F2937"/>
        <w:sz w:val="21"/>
        <w:szCs w:val="21"/>
        <w:lang w:val="en-US" w:eastAsia="zh-CN"/>
      </w:rPr>
    </w:rPrDefault>
    <w:pPrDefault>
      <w:pPr>
        <w:spacing w:after="120" w:line="336" w:lineRule="auto"/>
      </w:pPr>
    </w:pPrDefault>
  </w:docDefaults>

  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
    <w:qFormat/>
  </w:style>

  <w:style w:type="paragraph" w:styleId="DocTitle">
    <w:name w:val="Title"/>
    <w:basedOn w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:pBdr>
        <w:bottom w:val="single" w:sz="6" w:space="8" w:color="E2E8F0"/>
      </w:pBdr>
      <w:spacing w:before="0" w:after="240" w:line="280" w:lineRule="auto"/>
    </w:pPr>
    <w:rPr>
      <w:b/>
      <w:color w:val="0F172A"/>
      <w:sz w:val="36"/>
      <w:szCs w:val="36"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:name w:val="heading 1"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:spacing w:before="300" w:after="140" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="0"/>
    </w:pPr>
    <w:rPr>
      <w:b/>
      <w:color w:val="0F172A"/>
      <w:sz w:val="30"/>
      <w:szCs w:val="30"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading2">
    <w:name w:val="heading 2"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:pBdr>
        <w:bottom w:val="single" w:sz="4" w:space="4" w:color="E2E8F0"/>
      </w:pBdr>
      <w:spacing w:before="260" w:after="120" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="1"/>
    </w:pPr>
    <w:rPr>
      <w:b/>
      <w:color w:val="1E3A5F"/>
      <w:sz w:val="26"/>
      <w:szCs w:val="26"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading3">
    <w:name w:val="heading 3"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:spacing w:before="200" w:after="80" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="2"/>
    </w:pPr>
    <w:rPr>
      <w:b/>
      <w:color w:val="1F2937"/>
      <w:sz w:val="23"/>
      <w:szCs w:val="23"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading4">
    <w:name w:val="heading 4"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:spacing w:before="160" w:after="60" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="3"/>
    </w:pPr>
    <w:rPr>
      <w:b/>
      <w:color w:val="374151"/>
      <w:sz w:val="21"/>
      <w:szCs w:val="21"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Quote">
    <w:name w:val="Quote"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:pBdr>
        <w:left w:val="single" w:sz="18" w:space="10" w:color="64748B"/>
      </w:pBdr>
      <w:shd w:val="clear" w:color="auto" w:fill="F8FAFC"/>
      <w:ind w:left="360" w:right="200"/>
      <w:spacing w:before="80" w:after="120" w:line="336" w:lineRule="auto"/>
    </w:pPr>
    <w:rPr>
      <w:color w:val="475569"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="CodeBlock">
    <w:name w:val="Code Block"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:pBdr>
        <w:top w:val="single" w:sz="4" w:space="4" w:color="E5E7EB"/>
        <w:left w:val="single" w:sz="4" w:space="8" w:color="E5E7EB"/>
        <w:bottom w:val="single" w:sz="4" w:space="4" w:color="E5E7EB"/>
        <w:right w:val="single" w:sz="4" w:space="8" w:color="E5E7EB"/>
      </w:pBdr>
      <w:shd w:val="clear" w:color="auto" w:fill="F3F4F6"/>
      <w:ind w:left="200" w:right="200"/>
      <w:spacing w:before="80" w:after="120" w:line="280" w:lineRule="auto"/>
    </w:pPr>
    <w:rPr>
      <w:rFonts w:ascii="Menlo" w:hAnsi="Menlo" w:eastAsia="PingFang SC" w:cs="Menlo"/>
      <w:color w:val="1F2937"/>
      <w:sz w:val="19"/>
      <w:szCs w:val="19"/>
    </w:rPr>
  </w:style>
</w:styles>"#;

const NUMBERING_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:multiLevelType w:val="hybridMultilevel"/>
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="•"/>
      <w:lvlJc w:val="left"/>
      <w:pPr><w:ind w:left="420" w:hanging="240"/></w:pPr>
      <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="PingFang SC"/></w:rPr>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:start w:val="1"/>
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="◦"/>
      <w:lvlJc w:val="left"/>
      <w:pPr><w:ind w:left="840" w:hanging="240"/></w:pPr>
      <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="PingFang SC"/></w:rPr>
    </w:lvl>
    <w:lvl w:ilvl="2">
      <w:start w:val="1"/>
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="▪"/>
      <w:lvlJc w:val="left"/>
      <w:pPr><w:ind w:left="1260" w:hanging="240"/></w:pPr>
      <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="PingFang SC"/></w:rPr>
    </w:lvl>
  </w:abstractNum>

  <w:abstractNum w:abstractNumId="1">
    <w:multiLevelType w:val="hybridMultilevel"/>
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
      <w:lvlText w:val="%1."/>
      <w:lvlJc w:val="left"/>
      <w:pPr><w:ind w:left="420" w:hanging="260"/></w:pPr>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:start w:val="1"/>
      <w:numFmt w:val="lowerLetter"/>
      <w:lvlText w:val="%2."/>
      <w:lvlJc w:val="left"/>
      <w:pPr><w:ind w:left="840" w:hanging="260"/></w:pPr>
    </w:lvl>
    <w:lvl w:ilvl="2">
      <w:start w:val="1"/>
      <w:numFmt w:val="lowerRoman"/>
      <w:lvlText w:val="%3."/>
      <w:lvlJc w:val="left"/>
      <w:pPr><w:ind w:left="1260" w:hanging="260"/></w:pPr>
    </w:lvl>
  </w:abstractNum>

  <w:num w:numId="1">
    <w:abstractNumId w:val="0"/>
  </w:num>
  <w:num w:numId="2">
    <w:abstractNumId w:val="1"/>
  </w:num>
</w:numbering>"#;

#[derive(Debug, Clone, Default)]
struct RunStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: bool,
    muted: bool,
}

#[derive(Debug, Clone)]
struct InlineRun {
    text: String,
    style: RunStyle,
}

/// 根据笔记标题生成安全的默认 `.docx` 文件名（不含路径）
pub fn sanitize_docx_filename(title: &str) -> String {
    let cleaned: String = title
        .replace(['\r', '\n', '\t'], " ")
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ if c.is_control() => ' ',
            _ => c,
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(['.', ' ', '-']);

    let stem = if trimmed.is_empty() {
        format!("Mote-笔记-{}", Local::now().format("%Y-%m-%d"))
    } else {
        trimmed.chars().take(64).collect::<String>().trim().to_string()
    };

    if stem.to_ascii_lowercase().ends_with(".docx") {
        stem
    } else {
        format!("{}.docx", stem)
    }
}

/// 将笔记标题与 Markdown 正文渲染为完整的 `.docx` 字节流
pub fn render_markdown_to_docx(title: &str, markdown_body: &str) -> Vec<u8> {
    render_markdown_to_docx_with_chrome(title, markdown_body, None, None)
}

/// 将笔记标题与 Markdown 正文渲染为 `.docx`，并可选写入 Word 原生页眉（`header1.xml`）与页脚（`footer1.xml`）
pub fn render_markdown_to_docx_with_chrome(
    title: &str,
    markdown_body: &str,
    header_text: Option<&str>,
    footer_text: Option<&str>,
) -> Vec<u8> {
    let header_clean = header_text
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let footer_clean = footer_text
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let has_header = header_clean.is_some();
    let has_footer = footer_clean.is_some();

    let content_types = build_content_types_xml(has_header, has_footer);
    let doc_rels = build_document_rels_xml(has_header, has_footer);
    let document_xml = build_document_xml_with_refs(title, markdown_body, has_header, has_footer);
    let header_xml = header_clean.map(build_header_xml);
    let footer_xml = footer_clean.map(build_footer_xml);

    let mut owned_entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", ROOT_RELS_XML.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/styles.xml", STYLES_XML.as_bytes()),
        ("word/numbering.xml", NUMBERING_XML.as_bytes()),
        ("word/document.xml", document_xml.as_bytes()),
    ];
    if let Some(ref h) = header_xml {
        owned_entries.push(("word/header1.xml", h.as_bytes()));
    }
    if let Some(ref f) = footer_xml {
        owned_entries.push(("word/footer1.xml", f.as_bytes()));
    }
    build_stored_zip(&owned_entries)
}

fn build_content_types_xml(has_header: bool, has_footer: bool) -> String {
    let mut extra = String::new();
    if has_header {
        extra.push_str("\n  <Override PartName=\"/word/header1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml\"/>");
    }
    if has_footer {
        extra.push_str("\n  <Override PartName=\"/word/footer1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml\"/>");
    }
    if extra.is_empty() {
        CONTENT_TYPES_XML.to_string()
    } else {
        CONTENT_TYPES_XML.replace("</Types>", &format!("{}\n</Types>", extra))
    }
}

fn build_document_rels_xml(has_header: bool, has_footer: bool) -> String {
    let mut extra = String::new();
    if has_header {
        extra.push_str("\n  <Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/header\" Target=\"header1.xml\"/>");
    }
    if has_footer {
        extra.push_str("\n  <Relationship Id=\"rId4\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer\" Target=\"footer1.xml\"/>");
    }
    if extra.is_empty() {
        DOCUMENT_RELS_XML.to_string()
    } else {
        DOCUMENT_RELS_XML.replace("</Relationships>", &format!("{}\n</Relationships>", extra))
    }
}

fn build_header_xml(text: &str) -> String {
    let mut paras = String::new();
    for line in text.replace("\r\n", "\n").lines().map(str::trim).filter(|l| !l.is_empty()) {
        paras.push_str(&format!(
            concat!(
                "  <w:p>\n",
                "    <w:pPr>\n",
                "      <w:pBdr><w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"4\" w:color=\"E2E8F0\"/></w:pBdr>\n",
                "      <w:jc w:val=\"right\"/>\n",
                "      <w:spacing w:before=\"0\" w:after=\"60\"/>\n",
                "    </w:pPr>\n",
                "    <w:r><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"PingFang SC\"/><w:color w:val=\"64748B\"/><w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/></w:rPr><w:t xml:space=\"preserve\">{text}</w:t></w:r>\n",
                "  </w:p>\n"
            ),
            text = escape_xml_text(line)
        ));
    }
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
            "<w:hdr xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\n",
            "{paras}",
            "</w:hdr>"
        ),
        paras = paras
    )
}

fn build_footer_xml(text: &str) -> String {
    let mut paras = String::new();
    for line in text.replace("\r\n", "\n").lines().map(str::trim).filter(|l| !l.is_empty()) {
        paras.push_str(&format!(
            concat!(
                "  <w:p>\n",
                "    <w:pPr>\n",
                "      <w:pBdr><w:top w:val=\"single\" w:sz=\"4\" w:space=\"4\" w:color=\"E2E8F0\"/></w:pBdr>\n",
                "      <w:jc w:val=\"center\"/>\n",
                "      <w:spacing w:before=\"60\" w:after=\"0\"/>\n",
                "    </w:pPr>\n",
                "    <w:r><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"PingFang SC\"/><w:color w:val=\"64748B\"/><w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/></w:rPr><w:t xml:space=\"preserve\">{text}</w:t></w:r>\n",
                "  </w:p>\n"
            ),
            text = escape_xml_text(line)
        ));
    }
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
            "<w:ftr xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\n",
            "{paras}",
            "</w:ftr>"
        ),
        paras = paras
    )
}

/// 清理内部 HTML 注释标记（如 Mote 纪要区块标记），避免泄漏到对外文档
fn strip_internal_markers(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace(SUMMARY_START_MARKER, "")
        .replace(SUMMARY_END_MARKER, "")
}

#[cfg_attr(not(test), allow(dead_code))]
fn build_document_xml(title: &str, markdown_body: &str) -> String {
    build_document_xml_with_refs(title, markdown_body, false, false)
}

fn build_document_xml_with_refs(
    title: &str,
    markdown_body: &str,
    has_header: bool,
    has_footer: bool,
) -> String {
    let cleaned = strip_internal_markers(markdown_body);
    let lines: Vec<&str> = cleaned.lines().collect();

    let mut body = String::with_capacity(cleaned.len() * 3 + 1024);

    // 若笔记有非空标题，且正文首个非空行不是同名的 `# 标题`，自动输出文档主标题
    let trimmed_title = title.trim();
    let first_non_empty = lines.iter().map(|l| l.trim()).find(|l| !l.is_empty());
    let body_already_has_same_h1 = first_non_empty
        .and_then(|l| l.strip_prefix("# "))
        .map(|h| h.trim() == trimmed_title)
        .unwrap_or(false);

    if !trimmed_title.is_empty() && !body_already_has_same_h1 {
        body.push_str("<w:p><w:pPr><w:pStyle w:val=\"DocTitle\"/></w:pPr>");
        body.push_str(&render_run(trimmed_title, &RunStyle::default()));
        body.push_str("</w:p>\n");
    }

    let mut i = 0usize;
    let mut rendered_any_block = !trimmed_title.is_empty() && !body_already_has_same_h1;

    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();

        // 跳过空行与纯 HTML 注释行
        if trimmed.is_empty() || (trimmed.starts_with("<!--") && trimmed.ends_with("-->")) {
            i += 1;
            continue;
        }

        // 1. 围栏代码块 ```
        if trimmed.starts_with("```") {
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1; // 跳过结束 ```
            }
            body.push_str(&render_code_block(&code_lines));
            rendered_any_block = true;
            continue;
        }

        // 2. 水平分隔线 --- / *** / ___
        if is_horizontal_rule(trimmed) {
            body.push_str(
                "<w:p><w:pPr><w:pBdr><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"4\" w:color=\"CBD5E1\"/></w:pBdr><w:spacing w:before=\"100\" w:after=\"160\"/></w:pPr></w:p>\n",
            );
            rendered_any_block = true;
            i += 1;
            continue;
        }

        // 3. 标题 # ~ ####
        if let Some((level, heading_text)) = parse_heading(trimmed) {
            let style = match level {
                1 => "Heading1",
                2 => "Heading2",
                3 => "Heading3",
                _ => "Heading4",
            };
            body.push_str(&render_styled_paragraph(style, heading_text, None));
            rendered_any_block = true;
            i += 1;
            continue;
        }

        // 4. Markdown 表格
        if looks_like_table_row(trimmed)
            && i + 1 < lines.len()
            && is_table_delimiter_row(lines[i + 1].trim())
        {
            let header = split_table_cells(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() && looks_like_table_row(lines[i].trim()) {
                rows.push(split_table_cells(lines[i].trim()));
                i += 1;
            }
            body.push_str(&render_table(&header, &rows));
            rendered_any_block = true;
            continue;
        }

        // 5. 引用块 >
        if trimmed.starts_with('>') {
            let mut quote_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(rest) = t.strip_prefix('>') {
                    quote_lines.push(rest.trim_start());
                    i += 1;
                } else {
                    break;
                }
            }
            for ql in quote_lines {
                if !ql.is_empty() {
                    body.push_str(&render_styled_paragraph("Quote", ql, None));
                    rendered_any_block = true;
                }
            }
            continue;
        }

        // 6. 任务列表项 - [ ] / - [x]
        if let Some((indent_level, checked, content)) = parse_task_item(raw_line) {
            body.push_str(&render_task_item(indent_level, checked, content));
            rendered_any_block = true;
            i += 1;
            continue;
        }

        // 7. 无序列表项 - / * / +
        if let Some((indent_level, content)) = parse_unordered_item(raw_line) {
            body.push_str(&render_list_item(1, indent_level, content));
            rendered_any_block = true;
            i += 1;
            continue;
        }

        // 8. 有序列表项 1. / 2.
        if let Some((indent_level, content)) = parse_ordered_item(raw_line) {
            body.push_str(&render_list_item(2, indent_level, content));
            rendered_any_block = true;
            i += 1;
            continue;
        }

        // 9. 普通段落（合并连续非特殊文本行）
        let mut para_lines = vec![trimmed];
        i += 1;
        while i < lines.len() {
            let next_raw = lines[i];
            let next = next_raw.trim();
            if next.is_empty()
                || next.starts_with("```")
                || next.starts_with('>')
                || is_horizontal_rule(next)
                || parse_heading(next).is_some()
                || parse_task_item(next_raw).is_some()
                || parse_unordered_item(next_raw).is_some()
                || parse_ordered_item(next_raw).is_some()
                || (looks_like_table_row(next)
                    && i + 1 < lines.len()
                    && is_table_delimiter_row(lines[i + 1].trim()))
            {
                break;
            }
            para_lines.push(next);
            i += 1;
        }
        let merged = para_lines.join(" ");
        body.push_str(&render_styled_paragraph("Normal", &merged, None));
        rendered_any_block = true;
    }

    if !rendered_any_block {
        body.push_str("<w:p/>\n");
    }

    let mut sect_refs = String::new();
    if has_header {
        sect_refs.push_str("      <w:headerReference w:type=\"default\" r:id=\"rId3\"/>\n");
    }
    if has_footer {
        sect_refs.push_str("      <w:footerReference w:type=\"default\" r:id=\"rId4\"/>\n");
    }

    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
            "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\n",
            "  <w:body>\n",
            "{body}",
            "    <w:sectPr>\n",
            "{sect_refs}",
            "      <w:pgSz w:w=\"11906\" w:h=\"16838\"/>\n",
            "      <w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\" w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/>\n",
            "    </w:sectPr>\n",
            "  </w:body>\n",
            "</w:document>"
        ),
        body = body,
        sect_refs = sect_refs
    )
}

fn leading_indent_level(raw_line: &str) -> u8 {
    let mut spaces = 0usize;
    for ch in raw_line.chars() {
        match ch {
            ' ' => spaces += 1,
            '\t' => spaces += 2,
            _ => break,
        }
    }
    ((spaces / 2).min(2)) as u8
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let non_space: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if non_space.len() < 3 {
        return false;
    }
    let first = non_space[0];
    matches!(first, '-' | '*' | '_') && non_space.iter().all(|&c| c == first)
}

fn parse_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        return None;
    }
    Some((hashes, text))
}

fn parse_task_item(raw_line: &str) -> Option<(u8, bool, &str)> {
    let level = leading_indent_level(raw_line);
    let trimmed = raw_line.trim_start();
    let after_marker = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    if let Some(rest) = after_marker.strip_prefix("[ ] ") {
        return Some((level, false, rest.trim()));
    }
    if let Some(rest) = after_marker
        .strip_prefix("[x] ")
        .or_else(|| after_marker.strip_prefix("[X] "))
    {
        return Some((level, true, rest.trim()));
    }
    if after_marker == "[ ]" {
        return Some((level, false, ""));
    }
    if after_marker == "[x]" || after_marker == "[X]" {
        return Some((level, true, ""));
    }
    None
}

fn parse_unordered_item(raw_line: &str) -> Option<(u8, &str)> {
    let level = leading_indent_level(raw_line);
    let trimmed = raw_line.trim_start();
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    Some((level, rest.trim()))
}

fn parse_ordered_item(raw_line: &str) -> Option<(u8, &str)> {
    let level = leading_indent_level(raw_line);
    let trimmed = raw_line.trim_start();
    let digit_len = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_len == 0 || digit_len > 6 {
        return None;
    }
    let after_digits = &trimmed[digit_len..];
    let rest = after_digits
        .strip_prefix(". ")
        .or_else(|| after_digits.strip_prefix(") "))?;
    Some((level, rest.trim()))
}

fn looks_like_table_row(trimmed: &str) -> bool {
    count_unescaped_pipes(trimmed) >= 2
}

fn count_unescaped_pipes(s: &str) -> usize {
    let mut count = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let _ = chars.next();
            continue;
        }
        if ch == '|' {
            count += 1;
        }
    }
    count
}

fn is_table_delimiter_row(trimmed: &str) -> bool {
    if !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    let cells = split_table_cells(trimmed);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let c = cell.trim();
            !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')) && c.contains('-')
        })
}

/// 按字符扫描拆分 Markdown 表格单元格，正确保留单元格内转义管道符 `\|` 而不致列错位。
pub(crate) fn split_unescaped_pipes(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix('|') {
        s = rest;
    }
    // 仅当末尾 `|` 未被奇数个反斜杠转义时，才视作行尾定界符剥离
    if s.ends_with('|') {
        let before_pipe = &s[..s.len() - 1];
        let trailing_backslashes = before_pipe
            .chars()
            .rev()
            .take_while(|&c| c == '\\')
            .count();
        if trailing_backslashes % 2 == 0 {
            s = before_pipe;
        }
    }

    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('|') => current.push('|'),
                Some('\\') => current.push('\\'),
                Some(other) => {
                    current.push('\\');
                    current.push(other);
                }
                None => current.push('\\'),
            }
        } else if ch == '|' {
            cells.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_string());
    cells
}

fn split_table_cells(trimmed: &str) -> Vec<String> {
    split_unescaped_pipes(trimmed)
}

fn render_styled_paragraph(style_id: &str, markdown_text: &str, base_style: Option<&RunStyle>) -> String {
    let mut out = String::new();
    out.push_str("<w:p><w:pPr><w:pStyle w:val=\"");
    out.push_str(style_id);
    out.push_str("\"/></w:pPr>");
    let runs = parse_inline_markdown(markdown_text, base_style.cloned().unwrap_or_default());
    for run in runs {
        out.push_str(&render_run(&run.text, &run.style));
    }
    out.push_str("</w:p>\n");
    out
}

fn render_list_item(num_id: u8, indent_level: u8, markdown_text: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "<w:p><w:pPr><w:numPr><w:ilvl w:val=\"{}\"/><w:numId w:val=\"{}\"/></w:numPr><w:spacing w:after=\"80\" w:line=\"336\" w:lineRule=\"auto\"/></w:pPr>",
        indent_level, num_id
    ));
    for run in parse_inline_markdown(markdown_text, RunStyle::default()) {
        out.push_str(&render_run(&run.text, &run.style));
    }
    out.push_str("</w:p>\n");
    out
}

fn render_task_item(indent_level: u8, checked: bool, markdown_text: &str) -> String {
    let left_twips = 420 + (indent_level as u32) * 360;
    let mut out = String::new();
    out.push_str(&format!(
        "<w:p><w:pPr><w:ind w:left=\"{}\" w:hanging=\"260\"/><w:spacing w:after=\"80\" w:line=\"336\" w:lineRule=\"auto\"/></w:pPr>",
        left_twips
    ));
    let checkbox = if checked { "☑ " } else { "☐ " };
    let box_style = RunStyle {
        muted: checked,
        ..Default::default()
    };
    out.push_str(&render_run(checkbox, &box_style));

    let text_base = RunStyle {
        strike: checked,
        muted: checked,
        ..Default::default()
    };
    for run in parse_inline_markdown(markdown_text, text_base) {
        out.push_str(&render_run(&run.text, &run.style));
    }
    out.push_str("</w:p>\n");
    out
}

fn render_code_block(code_lines: &[&str]) -> String {
    let mut out = String::new();
    out.push_str("<w:p><w:pPr><w:pStyle w:val=\"CodeBlock\"/></w:pPr>");
    let mono = RunStyle {
        code: false,
        ..Default::default()
    };
    for (idx, line) in code_lines.iter().enumerate() {
        if idx > 0 {
            out.push_str("<w:r><w:br/></w:r>");
        }
        out.push_str(&render_run(line, &mono));
    }
    out.push_str("</w:p>\n");
    out
}

fn render_table(header: &[String], rows: &[Vec<String>]) -> String {
    let col_count = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(1))
        .max(1);
    let total_width: usize = 9026; // A4 (11906) - 2 * 1440 margin
    let col_width = (total_width / col_count).max(120);

    let mut out = String::new();
    out.push_str("<w:tbl>\n");
    out.push_str(&format!(
        concat!(
            "  <w:tblPr>\n",
            "    <w:tblW w:w=\"{total}\" w:type=\"dxa\"/>\n",
            "    <w:tblBorders>\n",
            "      <w:top w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\n",
            "      <w:left w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\n",
            "      <w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\n",
            "      <w:right w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\n",
            "      <w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"E2E8F0\"/>\n",
            "      <w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"E2E8F0\"/>\n",
            "    </w:tblBorders>\n",
            "    <w:tblCellMar>\n",
            "      <w:top w:w=\"90\" w:type=\"dxa\"/>\n",
            "      <w:left w:w=\"130\" w:type=\"dxa\"/>\n",
            "      <w:bottom w:w=\"90\" w:type=\"dxa\"/>\n",
            "      <w:right w:w=\"130\" w:type=\"dxa\"/>\n",
            "    </w:tblCellMar>\n",
            "  </w:tblPr>\n"
        ),
        total = total_width
    ));
    out.push_str("  <w:tblGrid>");
    for _ in 0..col_count {
        out.push_str(&format!("<w:gridCol w:w=\"{}\"/>", col_width));
    }
    out.push_str("</w:tblGrid>\n");

    // 表头行
    out.push_str("  <w:tr><w:trPr><w:tblHeader/></w:trPr>");
    for idx in 0..col_count {
        let cell_text = header.get(idx).map(String::as_str).unwrap_or("");
        out.push_str(&format!(
            "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F1F5F9\"/></w:tcPr><w:p><w:pPr><w:spacing w:after=\"0\" w:line=\"280\" w:lineRule=\"auto\"/></w:pPr>",
            col_width
        ));
        let header_style = RunStyle {
            bold: true,
            ..Default::default()
        };
        for run in parse_inline_markdown(cell_text, header_style) {
            out.push_str(&render_run(&run.text, &run.style));
        }
        out.push_str("</w:p></w:tc>");
    }
    out.push_str("</w:tr>\n");

    // 数据行
    for row in rows {
        out.push_str("  <w:tr>");
        for idx in 0..col_count {
            let cell_text = row.get(idx).map(String::as_str).unwrap_or("");
            out.push_str(&format!(
                "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/></w:tcPr><w:p><w:pPr><w:spacing w:after=\"0\" w:line=\"280\" w:lineRule=\"auto\"/></w:pPr>",
                col_width
            ));
            for run in parse_inline_markdown(cell_text, RunStyle::default()) {
                out.push_str(&render_run(&run.text, &run.style));
            }
            out.push_str("</w:p></w:tc>");
        }
        out.push_str("</w:tr>\n");
    }

    out.push_str("</w:tbl>\n");
    // 表格后留一段轻微呼吸间距
    out.push_str("<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"80\"/></w:pPr></w:p>\n");
    out
}

const MAX_INLINE_DEPTH: usize = 16;

/// 解析轻量行内 Markdown：`code`、**bold**、__bold__、~~strike~~、*italic*、[label](url)
fn parse_inline_markdown(input: &str, base: RunStyle) -> Vec<InlineRun> {
    parse_inline_markdown_depth(input, base, 0)
}

fn parse_inline_markdown_depth(input: &str, base: RunStyle, depth: usize) -> Vec<InlineRun> {
    if depth >= MAX_INLINE_DEPTH {
        return if input.is_empty() {
            Vec::new()
        } else {
            vec![InlineRun {
                text: input.to_string(),
                style: base,
            }]
        };
    }
    let mut runs = Vec::new();
    let mut plain = String::new();
    let bytes = input.as_bytes();
    let mut idx = 0usize;

    let flush_plain = |plain: &mut String, runs: &mut Vec<InlineRun>, base: &RunStyle| {
        if !plain.is_empty() {
            runs.push(InlineRun {
                text: std::mem::take(plain),
                style: base.clone(),
            });
        }
    };

    while idx < bytes.len() {
        let rest = &input[idx..];

        // 1. 行内代码 `...`
        if rest.starts_with('`') {
            if let Some(end) = rest[1..].find('`') {
                flush_plain(&mut plain, &mut runs, &base);
                let inner = &rest[1..1 + end];
                let mut st = base.clone();
                st.code = true;
                runs.push(InlineRun {
                    text: inner.to_string(),
                    style: st,
                });
                idx += 2 + end;
                continue;
            }
        }

        // 2. 加粗 **...** 或 __...__
        if rest.starts_with("**") || rest.starts_with("__") {
            let marker = &rest[..2];
            if let Some(end) = rest[2..].find(marker) {
                if end > 0 {
                    flush_plain(&mut plain, &mut runs, &base);
                    let inner = &rest[2..2 + end];
                    let mut st = base.clone();
                    st.bold = true;
                    runs.extend(parse_inline_markdown_depth(inner, st, depth + 1));
                    idx += 4 + end;
                    continue;
                }
            }
        }

        // 3. 删除线 ~~...~~
        if rest.starts_with("~~") {
            if let Some(end) = rest[2..].find("~~") {
                if end > 0 {
                    flush_plain(&mut plain, &mut runs, &base);
                    let inner = &rest[2..2 + end];
                    let mut st = base.clone();
                    st.strike = true;
                    runs.extend(parse_inline_markdown_depth(inner, st, depth + 1));
                    idx += 4 + end;
                    continue;
                }
            }
        }

        // 4. Markdown 链接 [text](url)（忽略图片 ![alt](url) 的 `!` 已自动在纯文本或按文字展示）
        if rest.starts_with('[') {
            if let Some(close_bracket) = rest[1..].find(']') {
                let after_bracket = &rest[1 + close_bracket + 1..];
                if let Some(after_open_paren) = after_bracket.strip_prefix('(') {
                    if let Some(close_paren) = after_open_paren.find(')') {
                        let label = &rest[1..1 + close_bracket];
                        let url = &after_open_paren[..close_paren];
                        if !label.is_empty() && !url.is_empty() {
                            flush_plain(&mut plain, &mut runs, &base);
                            let mut st = base.clone();
                            st.link = true;
                            runs.push(InlineRun {
                                text: label.to_string(),
                                style: st,
                            });
                            idx += 1 + close_bracket + 1 + 1 + close_paren + 1;
                            continue;
                        }
                    }
                }
            }
        }

        // 5. 斜体 *...*（避免匹配 `**` 或前后紧贴空格的列表星号）
        if rest.starts_with('*') && !rest.starts_with("**") {
            if let Some(end) = rest[1..].find('*') {
                let inner = &rest[1..1 + end];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    flush_plain(&mut plain, &mut runs, &base);
                    let mut st = base.clone();
                    st.italic = true;
                    runs.extend(parse_inline_markdown_depth(inner, st, depth + 1));
                    idx += 2 + end;
                    continue;
                }
            }
        }

        let ch = rest.chars().next().unwrap();
        plain.push(ch);
        idx += ch.len_utf8();
    }

    flush_plain(&mut plain, &mut runs, &base);
    runs
}

fn render_run(text: &str, style: &RunStyle) -> String {
    let escaped = escape_xml_text(text);
    let mut rpr = String::new();
    if style.bold {
        rpr.push_str("<w:b/>");
    }
    if style.italic {
        rpr.push_str("<w:i/>");
    }
    if style.strike {
        rpr.push_str("<w:strike/>");
    }
    if style.code {
        rpr.push_str(
            "<w:rFonts w:ascii=\"Menlo\" w:hAnsi=\"Menlo\" w:eastAsia=\"PingFang SC\"/><w:sz w:val=\"19\"/><w:szCs w:val=\"19\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F1F5F9\"/>",
        );
    }
    if style.link {
        rpr.push_str("<w:color w:val=\"1D4ED8\"/><w:u w:val=\"single\"/>");
    } else if style.muted {
        rpr.push_str("<w:color w:val=\"64748B\"/>");
    }

    if rpr.is_empty() {
        format!("<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>", escaped)
    } else {
        format!(
            "<w:r><w:rPr>{}</w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
            rpr, escaped
        )
    }
}

/// 严格 XML 1.0 文本转义，并过滤会导致 Word 报文件损坏的非法控制字符
pub(crate) fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(ch),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            other => out.push(other),
        }
    }
    out
}

/// 标准 IEEE 802.3 CRC-32（PKZIP 规范要求）
pub(crate) fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// 构造标准 PKZIP 2.0 (Stored, Method 0) 字节流，兼容所有 OOXML 办公软件
fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = Vec::new();
    let mut central_dir = Vec::new();

    // 固定合法 DOS 日期时间（2026-12-19 12:00:00）
    let dos_time: u16 = (12 << 11) | (0 << 5);
    let dos_date: u16 = ((2026 - 1980) << 9) | (12 << 5) | 19;

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let size = data.len() as u32;
        let local_header_offset = archive.len() as u32;

        // Local file header (30 bytes + filename)
        archive.extend_from_slice(&0x0403_4b50u32.to_le_bytes()); // signature
        archive.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        archive.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 filename
        archive.extend_from_slice(&0u16.to_le_bytes()); // compression method: Stored
        archive.extend_from_slice(&dos_time.to_le_bytes());
        archive.extend_from_slice(&dos_date.to_le_bytes());
        archive.extend_from_slice(&crc.to_le_bytes());
        archive.extend_from_slice(&size.to_le_bytes()); // compressed size
        archive.extend_from_slice(&size.to_le_bytes()); // uncompressed size
        archive.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // extra field len
        archive.extend_from_slice(name_bytes);
        archive.extend_from_slice(data);

        // Central directory header (46 bytes + filename)
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes()); // signature
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // method: Stored
        central_dir.extend_from_slice(&dos_time.to_le_bytes());
        central_dir.extend_from_slice(&dos_date.to_le_bytes());
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_header_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = archive.len() as u32;
    let cd_size = central_dir.len() as u32;
    let entry_count = entries.len() as u16;

    archive.extend_from_slice(&central_dir);

    // End of central directory record (22 bytes)
    archive.extend_from_slice(&0x0605_4b50u32.to_le_bytes()); // signature
    archive.extend_from_slice(&0u16.to_le_bytes()); // disk number
    archive.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    archive.extend_from_slice(&entry_count.to_le_bytes()); // entries on disk
    archive.extend_from_slice(&entry_count.to_le_bytes()); // total entries
    archive.extend_from_slice(&cd_size.to_le_bytes());
    archive.extend_from_slice(&cd_offset.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes()); // comment len

    archive
}

/// 从 Word OOXML `word/document.xml` 中提取结构化 Markdown（保留标题层级、列表、表格与段落），
/// 用于「蒸馏模板」场景下精准还原原文档的版式骨架。
pub fn extract_markdown_from_docx_xml(xml: &str) -> String {
    let body = find_tag_inner_range(xml, "w:body")
        .map(|(start, end)| &xml[start..end])
        .unwrap_or(xml);
    let mut blocks: Vec<String> = Vec::new();
    let mut pos = 0usize;

    while pos < body.len() {
        let rest = &body[pos..];
        let next_p = find_tag_start(rest, "w:p");
        let next_tbl = find_tag_start(rest, "w:tbl");

        match (next_p, next_tbl) {
            (Some(pi), Some(ti)) if ti < pi => {
                let abs_start = pos + ti;
                if let Some((tbl_xml, next_pos)) = consume_balanced_tag(body, abs_start, "w:tbl") {
                    let md_tbl = parse_docx_table_xml(tbl_xml);
                    if !md_tbl.is_empty() {
                        blocks.push(md_tbl);
                    }
                    pos = next_pos;
                } else {
                    break;
                }
            }
            (None, Some(ti)) => {
                let abs_start = pos + ti;
                if let Some((tbl_xml, next_pos)) = consume_balanced_tag(body, abs_start, "w:tbl") {
                    let md_tbl = parse_docx_table_xml(tbl_xml);
                    if !md_tbl.is_empty() {
                        blocks.push(md_tbl);
                    }
                    pos = next_pos;
                } else {
                    break;
                }
            }
            (Some(pi), _) => {
                let abs_start = pos + pi;
                if let Some((p_xml, next_pos)) = consume_balanced_tag(body, abs_start, "w:p") {
                    if let Some(line) = parse_docx_paragraph_xml(p_xml) {
                        blocks.push(line);
                    }
                    pos = next_pos;
                } else {
                    break;
                }
            }
            (None, None) => break,
        }
    }

    blocks.join("\n\n")
}

/// 从 `.docx` 文档中提取出的结构化正文 Markdown 与原生页眉/页脚文本
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedDocxContent {
    pub body_markdown: String,
    pub header_text: Option<String>,
    pub footer_text: Option<String>,
}

/// 直接从内存 `.docx` 字节流中按需解压提取正文 Markdown、页眉与页脚（零临时文件、零外部 `unzip` 进程）。
pub fn extract_docx_content_from_bytes(bytes: &[u8]) -> crate::error::Result<ExtractedDocxContent> {
    let entries = crate::docx_template::read_zip_entries_filtered(bytes, |name| {
        matches!(
            name,
            "word/document.xml"
                | "word/header1.xml"
                | "word/header2.xml"
                | "word/header3.xml"
                | "word/footer1.xml"
                | "word/footer2.xml"
                | "word/footer3.xml"
        )
    })?;

    let parts: std::collections::HashMap<String, String> = entries
        .into_iter()
        .map(|(k, v)| (k, String::from_utf8_lossy(&v).into_owned()))
        .collect();

    let read_part = |part: &str| -> Option<String> { parts.get(part).cloned() };
    let header_text = collect_chrome_parts(
        &read_part,
        &["word/header1.xml", "word/header2.xml", "word/header3.xml"],
    );
    let footer_text = collect_chrome_parts(
        &read_part,
        &["word/footer1.xml", "word/footer2.xml", "word/footer3.xml"],
    );

    if let Some(doc_xml) = parts.get("word/document.xml") {
        let extracted = extract_markdown_from_docx_xml(doc_xml);
        if !extracted.trim().is_empty() {
            return Ok(ExtractedDocxContent {
                body_markdown: extracted,
                header_text,
                footer_text,
            });
        }
    }

    Err(crate::error::MoteError::Config(
        "无法解析该 Word 文档（请确认文件未加密且为标准 .docx 格式）".to_string(),
    ))
}

/// 从磁盘 `.docx` 文件中提取结构化 Markdown（优先纯 Rust 内存按需解压，非标准文件兜底 macOS `textutil`）。
pub fn extract_docx_content_from_path(
    path: &std::path::Path,
) -> crate::error::Result<ExtractedDocxContent> {
    if let Ok(bytes) = std::fs::read(path) {
        if let Ok(content) = extract_docx_content_from_bytes(&bytes) {
            return Ok(content);
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/bin/textutil")
            .args(["-convert", "txt", "-stdout"])
            .arg(path)
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !text.is_empty() {
                    return Ok(ExtractedDocxContent {
                        body_markdown: text,
                        header_text: None,
                        footer_text: None,
                    });
                }
            }
        }
    }

    Err(crate::error::MoteError::Config(
        "无法解析该 Word 文档（请确认文件未加密且为标准 .docx 格式）".to_string(),
    ))
}

/// 兼容接口：仅提取正文 Markdown
pub fn extract_docx_text_from_path(path: &std::path::Path) -> crate::error::Result<String> {
    extract_docx_content_from_path(path).map(|c| c.body_markdown)
}

fn collect_chrome_parts(
    read_part: &dyn Fn(&str) -> Option<String>,
    candidates: &[&str],
) -> Option<String> {
    let mut collected: Vec<String> = Vec::new();
    for part in candidates {
        let Some(xml) = read_part(part) else {
            continue;
        };
        let mut lines: Vec<String> = Vec::new();
        let mut pos = 0usize;
        while pos < xml.len() {
            let Some(rel_p) = find_tag_start(&xml[pos..], "w:p") else {
                break;
            };
            let abs_p = pos + rel_p;
            let Some((p_xml, next_p)) = consume_balanced_tag(&xml, abs_p, "w:p") else {
                break;
            };
            pos = next_p;
            let text = extract_docx_runs_text(p_xml);
            let cleaned = text.trim();
            if is_meaningful_chrome_line(cleaned) && !lines.iter().any(|l| l == cleaned) {
                lines.push(cleaned.to_string());
            }
        }
        let joined = lines.join("\n").trim().to_string();
        if !joined.is_empty() && !collected.iter().any(|c| c == &joined) {
            collected.push(joined);
        }
    }
    if collected.is_empty() {
        None
    } else {
        Some(collected.join("\n"))
    }
}

pub(crate) fn is_meaningful_chrome_line(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    // 过滤纯数字页码或常见页码占位（如 "1"、"1 / 3"、"Page 1 of 3"、"第 1 页"）
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.chars().all(|c| c.is_ascii_digit() || c == '/' || c == '-') {
        return false;
    }
    let lower = compact.to_lowercase();
    if lower.starts_with("page") && lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '/') {
        return false;
    }
    true
}

/// 定位 `<tag ...>...</tag>` 的内部字节区间 `(content_start, content_end)`，兼容带属性的起始标签。
/// 若标签为自闭合或未闭合则返回 `None`。
pub(crate) fn find_tag_inner_range(s: &str, tag: &str) -> Option<(usize, usize)> {
    let open_start = find_tag_start(s, tag)?;
    let open_end_rel = s[open_start..].find('>')?;
    let open_end = open_start + open_end_rel;
    if s[open_start..open_end].ends_with('/') {
        return None;
    }
    let content_start = open_end + 1;
    let close_tag = format!("</{}>", tag);
    let close_rel = s[content_start..].rfind(&close_tag)?;
    Some((content_start, content_start + close_rel))
}

pub(crate) fn find_tag_start(s: &str, tag: &str) -> Option<usize> {
    let needle = format!("<{}", tag);
    let mut offset = 0usize;
    while let Some(idx) = s[offset..].find(&needle) {
        let abs = offset + idx;
        let after = abs + needle.len();
        if let Some(next_ch) = s[after..].chars().next() {
            if matches!(next_ch, '>' | ' ' | '\t' | '\n' | '\r' | '/') {
                return Some(abs);
            }
        }
        offset = after;
    }
    None
}

pub(crate) fn consume_balanced_tag<'a>(s: &'a str, start: usize, tag: &str) -> Option<(&'a str, usize)> {
    let open_prefix = format!("<{}", tag);
    let close_tag = format!("</{}>", tag);
    let mut depth = 0usize;
    let mut cursor = start;

    while cursor < s.len() {
        let rest = &s[cursor..];
        let next_open = find_tag_start(rest, tag);
        let next_close = rest.find(&close_tag);

        match (next_open, next_close) {
            (Some(oi), ci_opt) if ci_opt.map_or(true, |ci| oi < ci) => {
                let abs_open = cursor + oi;
                let tag_end = s[abs_open..].find('>')? + abs_open;
                let is_self_closing = s[abs_open..tag_end].ends_with('/');
                if !is_self_closing {
                    depth += 1;
                } else if depth == 0 {
                    return Some((&s[start..=tag_end], tag_end + 1));
                }
                cursor = tag_end + 1;
            }
            (_, Some(ci)) => {
                let abs_close = cursor + ci;
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                let end = abs_close + close_tag.len();
                if depth == 0 {
                    return Some((&s[start..end], end));
                }
                cursor = end;
            }
            _ => {
                let _ = &open_prefix;
                return None;
            }
        }
    }
    None
}

fn parse_docx_paragraph_xml(p_xml: &str) -> Option<String> {
    let text = extract_docx_runs_text(p_xml);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let style_val = extract_attr_value(p_xml, "<w:pStyle", "w:val")
        .unwrap_or_default()
        .to_lowercase();
    let is_list = p_xml.contains("<w:numPr>");

    if style_val == "title"
        || style_val == "doctitle"
        || style_val == "heading1"
        || style_val == "1"
    {
        Some(format!("# {}", trimmed))
    } else if style_val == "heading2" || style_val == "2" {
        Some(format!("## {}", trimmed))
    } else if style_val == "heading3" || style_val == "3" {
        Some(format!("### {}", trimmed))
    } else if style_val == "heading4" || style_val == "4" {
        Some(format!("#### {}", trimmed))
    } else if style_val == "quote" || style_val == "intensequote" {
        Some(format!("> {}", trimmed))
    } else if is_list {
        let stripped = trimmed
            .trim_start_matches(['•', '·', '-', '*', ' '])
            .trim();
        Some(format!("- {}", stripped))
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_docx_table_xml(tbl_xml: &str) -> String {
    // 每行保留单元格列表与每个单元格内的分段文本，智能识别「表单外框大表」vs「规整明细表」
    let mut raw_rows: Vec<Vec<Vec<String>>> = Vec::new();
    let mut pos = 0usize;
    while pos < tbl_xml.len() {
        let Some(rel_tr) = find_tag_start(&tbl_xml[pos..], "w:tr") else {
            break;
        };
        let abs_tr = pos + rel_tr;
        let Some((tr_xml, next_tr)) = consume_balanced_tag(tbl_xml, abs_tr, "w:tr") else {
            break;
        };
        pos = next_tr;

        let mut cells: Vec<Vec<String>> = Vec::new();
        let mut cpos = 0usize;
        while cpos < tr_xml.len() {
            let Some(rel_tc) = find_tag_start(&tr_xml[cpos..], "w:tc") else {
                break;
            };
            let abs_tc = cpos + rel_tc;
            let Some((tc_xml, next_tc)) = consume_balanced_tag(tr_xml, abs_tc, "w:tc") else {
                break;
            };
            cpos = next_tc;

            let mut parts: Vec<String> = Vec::new();
            let mut ppos = 0usize;
            while ppos < tc_xml.len() {
                let Some(rel_p) = find_tag_start(&tc_xml[ppos..], "w:p") else {
                    break;
                };
                let abs_p = ppos + rel_p;
                let Some((p_xml, next_p)) = consume_balanced_tag(tc_xml, abs_p, "w:p") else {
                    break;
                };
                ppos = next_p;
                let t = extract_docx_runs_text(p_xml);
                let t = t.trim();
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            }
            cells.push(parts);
        }

        // 彻底丢弃全空表格行（杜绝 `| | | | |` 垃圾输出）
        if cells.iter().any(|c| !c.is_empty()) {
            raw_rows.push(cells);
        }
    }

    if raw_rows.is_empty() {
        return String::new();
    }

    // 判断是否为「整页 Word 表单外框大表」（存在跨列单单元格长正文、或行间列数混杂）
    let first_cols = raw_rows[0].len();
    let has_mixed_col_counts = raw_rows.iter().any(|r| r.len() != first_cols);
    let has_long_single_cell = raw_rows.iter().any(|r| {
        let non_empty: Vec<&Vec<String>> = r.iter().filter(|c| !c.is_empty()).collect();
        non_empty.len() == 1
            && (non_empty[0].len() >= 3 || non_empty[0].join(" ").chars().count() >= 120)
    });

    if !has_mixed_col_counts && !has_long_single_cell && first_cols >= 2 {
        return render_clean_md_table(&raw_rows);
    }

    // 表单外框大表拆解：把单单元格横幅/长正文自然展开为标题与分段，把连续多列明细区块保留为干净标准表格
    let mut output_blocks: Vec<String> = Vec::new();
    let mut pending_table: Vec<Vec<Vec<String>>> = Vec::new();

    let flush_table = |pending: &mut Vec<Vec<Vec<String>>>, out: &mut Vec<String>| {
        if pending.is_empty() {
            return;
        }
        if pending.len() >= 2 && pending[0].len() >= 2 {
            out.push(render_clean_md_table(pending));
        } else {
            for row in pending.iter() {
                let non_empty: Vec<String> = row
                    .iter()
                    .filter(|c| !c.is_empty())
                    .map(|c| c.join(" "))
                    .collect();
                if non_empty.len() == 2 {
                    out.push(format!("- **{}**：{}", non_empty[0], non_empty[1]));
                } else if !non_empty.is_empty() {
                    out.push(non_empty.join(" | "));
                }
            }
        }
        pending.clear();
    };

    for row in raw_rows {
        let non_empty: Vec<&Vec<String>> = row.iter().filter(|c| !c.is_empty()).collect();
        let is_single_banner = non_empty.len() == 1;
        let is_kv_pair_row = row.len() == 4
            && !row[0].is_empty()
            && !row[1].is_empty()
            && !row[2].is_empty()
            && !row[3].is_empty()
            && pending_table.is_empty()
            && row[0].join("").chars().count() <= 14
            && row[2].join("").chars().count() <= 14
            && !row[0].join("").contains('#')
            && !row[0].join("").to_lowercase().contains("no");

        if is_single_banner {
            flush_table(&mut pending_table, &mut output_blocks);
            let lines = non_empty[0];
            if lines.len() == 1 && lines[0].chars().count() <= 40 {
                let heading_prefix = if output_blocks.is_empty() { "#" } else { "##" };
                output_blocks.push(format!("{} {}", heading_prefix, lines[0]));
            } else {
                output_blocks.push(lines.join("\n"));
            }
            continue;
        }

        if is_kv_pair_row {
            flush_table(&mut pending_table, &mut output_blocks);
            output_blocks.push(format!(
                "- **{}**：{}\n- **{}**：{}",
                row[0].join(" "),
                row[1].join(" "),
                row[2].join(" "),
                row[3].join(" ")
            ));
            continue;
        }

        if non_empty.len() == 2 && row.len() == 2 && pending_table.is_empty() {
            let k = non_empty[0].join(" ");
            let v = non_empty[1].join("\n");
            if k.chars().count() <= 18 {
                output_blocks.push(format!("- **{}**：{}", k, v));
                continue;
            }
        }

        if let Some(prev) = pending_table.last() {
            if prev.len() != row.len() {
                flush_table(&mut pending_table, &mut output_blocks);
            }
        }
        pending_table.push(row);
    }

    flush_table(&mut pending_table, &mut output_blocks);
    output_blocks.join("\n\n")
}

fn render_clean_md_table(rows: &[Vec<Vec<String>>]) -> String {
    let col_count = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if col_count == 0 {
        return String::new();
    }
    let mut md_lines: Vec<String> = Vec::with_capacity(rows.len() + 1);
    for (idx, row) in rows.iter().enumerate() {
        let mut cells: Vec<String> = row
            .iter()
            .map(|parts| parts.join(" ").replace('|', "\\|"))
            .collect();
        cells.resize(col_count, String::new());
        md_lines.push(format!("| {} |", cells.join(" | ")));
        if idx == 0 {
            let sep = vec!["---"; col_count].join(" | ");
            md_lines.push(format!("| {} |", sep));
        }
    }
    md_lines.join("\n")
}

pub(crate) fn extract_docx_runs_text(xml: &str) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    while pos < xml.len() {
        let rest = &xml[pos..];
        let next_t = find_tag_start(rest, "w:t");
        let next_br = find_tag_start(rest, "w:br");
        let next_tab = find_tag_start(rest, "w:tab");

        let min_pos = [next_t, next_br, next_tab].into_iter().flatten().min();
        let Some(rel) = min_pos else {
            break;
        };
        let abs = pos + rel;

        if next_t == Some(rel) {
            if let Some(gt) = xml[abs..].find('>') {
                let tag_open = &xml[abs..abs + gt + 1];
                if tag_open.ends_with("/>") {
                    pos = abs + gt + 1;
                    continue;
                }
                let content_start = abs + gt + 1;
                if let Some(end_rel) = xml[content_start..].find("</w:t>") {
                    out.push_str(&unescape_xml_entities(&xml[content_start..content_start + end_rel]));
                    pos = content_start + end_rel + "</w:t>".len();
                    continue;
                }
            }
            break;
        } else if next_br == Some(rel) {
            out.push('\n');
            if let Some(gt) = xml[abs..].find('>') {
                pos = abs + gt + 1;
            } else {
                break;
            }
        } else {
            out.push('\t');
            if let Some(gt) = xml[abs..].find('>') {
                pos = abs + gt + 1;
            } else {
                break;
            }
        }
    }
    out
}

pub(crate) fn extract_attr_value<'a>(xml: &'a str, tag_prefix: &str, attr_name: &str) -> Option<&'a str> {
    let tag_start = xml.find(tag_prefix)?;
    let tag_end = xml[tag_start..].find('>')? + tag_start;
    let tag = &xml[tag_start..=tag_end];
    let attr_needle = format!("{}=\"", attr_name);
    let val_start = tag.find(&attr_needle)? + attr_needle.len();
    let val_end = tag[val_start..].find('"')? + val_start;
    Some(&tag[val_start..val_end])
}

/// 单趟扫描反转义 XML 命名与数字实体，杜绝 `&amp;lt;` 双重反转义为 `<`。
fn unescape_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        if let Some(semi_idx) = after_amp.find(';') {
            let entity = &after_amp[..semi_idx];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with('#') => {
                    let num_part = &entity[1..];
                    let code = if let Some(hex) =
                        num_part.strip_prefix('x').or_else(|| num_part.strip_prefix('X'))
                    {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num_part.parse::<u32>().ok()
                    };
                    code.and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after_amp[semi_idx + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_markdown_from_docx_xml_preserves_headings_and_tables() {
        let md = concat!(
            "## 会议概览\n",
            "- **参与人**：张三、李四\n\n",
            "| 事项 | 负责人 | 截止日期 |\n",
            "| --- | --- | --- |\n",
            "| 联调验收 | 王五 | 周五 |\n"
        );
        let xml = build_document_xml("项目同步会", md);
        let extracted = extract_markdown_from_docx_xml(&xml);
        assert!(extracted.contains("# 项目同步会"));
        assert!(extracted.contains("## 会议概览"));
        assert!(extracted.contains("| 事项 | 负责人 | 截止日期 |"));
        assert!(extracted.contains("| 联调验收 | 王五 | 周五 |"));
    }

    #[test]
    fn sanitize_docx_filename_handles_special_chars_and_empty() {
        assert_eq!(
            sanitize_docx_filename("Q4 客户需求/评审: 方案*确认?"),
            "Q4 客户需求-评审- 方案-确认.docx"
        );
        assert!(sanitize_docx_filename("   ").starts_with("Mote-笔记-"));
        assert!(sanitize_docx_filename("报告.docx").ends_with(".docx"));
        assert!(!sanitize_docx_filename("报告.docx").ends_with(".docx.docx"));
    }

    #[test]
    fn render_markdown_to_docx_produces_valid_ooxml_package() {
        let md = concat!(
            "<!-- mote:summary:start -->\n",
            "## 会议概览\n",
            "- **会议主题**：Q4 客户交付方案确认\n",
            "- **会议时间**：2026-12-19\n",
            "- **参与人**：张三、李四（客户方）\n\n",
            "## 核心结论\n",
            "1. 采用 **混合部署** 与 `TLS 1.3` 加密传输\n",
            "2. 验收标准以 [产品文档](https://example.com) 为准\n\n",
            "## 行动项与负责人\n",
            "- [ ] **张三** 本周五前发送报价单 & 排期表\n",
            "- [x] **李四** 确认测试环境 <staging>\n\n",
            "> 客户原话：「希望下周二能看到最终版 Word 纪要」\n\n",
            "| 事项 | 负责人 | 状态 |\n",
            "| --- | --- | --- |\n",
            "| 方案定稿 | 张三 | 进行中 |\n\n",
            "```json\n",
            "{\"ok\": true}\n",
            "```\n",
            "<!-- mote:summary:end -->\n"
        );

        let bytes = render_markdown_to_docx("Q4 客户交付同步会", md);
        // ZIP magic header PK\x03\x04
        assert_eq!(&bytes[0..4], b"PK\x03\x04");
        // EOCD signature PK\x05\x06 at the end (no comment -> last 22 bytes)
        assert_eq!(&bytes[bytes.len() - 22..bytes.len() - 18], b"PK\x05\x06");

        let xml = build_document_xml("Q4 客户交付同步会", md);
        assert!(!xml.contains("mote:summary:start"));
        assert!(!xml.contains("mote:summary:end"));
        assert!(xml.contains("Q4 客户交付同步会"));
        assert!(xml.contains("会议时间"));
        assert!(xml.contains("张三、李四（客户方）"));
        assert!(xml.contains("☐ "));
        assert!(xml.contains("☑ "));
        assert!(xml.contains("&amp;"));
        assert!(xml.contains("&lt;staging&gt;"));
        assert!(xml.contains("<w:tbl>"));
        assert!(xml.contains("Heading2"));
        assert!(xml.contains("Quote"));
        assert!(xml.contains("CodeBlock"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_textutil_can_parse_generated_docx() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meeting-summary.docx");
        let bytes = render_markdown_to_docx(
            "客户同步会议纪要",
            "## 会议概览\n- **会议时间**：2026-12-19\n- **参与人**：王总、我\n\n## 核心结论\n- 确认一期交付范围与验收节点\n\n- [ ] 发送正式报价单",
        );
        std::fs::write(&path, &bytes).unwrap();

        // 1. 验证 ZIP 完整性
        let unzip_status = std::process::Command::new("/usr/bin/unzip")
            .args(["-t", "-q"])
            .arg(&path)
            .status()
            .expect("unzip should exist on macOS");
        assert!(unzip_status.success(), "generated docx failed unzip -t");

        // 2. 验证 macOS 原生 Office/OOXML 转换器 textutil 可无错读取全部正文
        let out = std::process::Command::new("/usr/bin/textutil")
            .args(["-convert", "txt", "-stdout"])
            .arg(&path)
            .output()
            .expect("textutil should exist on macOS");
        assert!(
            out.status.success(),
            "textutil failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("客户同步会议纪要"));
        assert!(text.contains("2026-12-19"));
        assert!(text.contains("王总、我"));
        assert!(text.contains("确认一期交付范围与验收节点"));
        assert!(text.contains("发送正式报价单"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn docx_header_footer_roundtrip_and_zip_validity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("with-chrome.docx");
        let bytes = render_markdown_to_docx_with_chrome(
            "AI 交流会议纪要",
            "## 后续跟进\n| #No | 后续跟进 | 负责人 |\n| --- | --- | --- |\n| 1 | 开通体验账号 | 张三 |",
            Some("星辰科技 · 客户交流会议纪要"),
            Some("内部保密 · 仅供参会双方使用"),
        );
        std::fs::write(&path, &bytes).unwrap();

        let unzip_status = std::process::Command::new("/usr/bin/unzip")
            .args(["-t", "-q"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(unzip_status.success());

        let extracted = extract_docx_content_from_path(&path).unwrap();
        assert_eq!(
            extracted.header_text.as_deref(),
            Some("星辰科技 · 客户交流会议纪要")
        );
        assert_eq!(
            extracted.footer_text.as_deref(),
            Some("内部保密 · 仅供参会双方使用")
        );
        assert!(extracted.body_markdown.contains("后续跟进"));
        assert!(extracted.body_markdown.contains("开通体验账号"));
    }

    #[test]
    fn split_unescaped_pipes_preserves_escaped_pipes_without_column_shift() {
        assert_eq!(
            split_unescaped_pipes(r"| 方案 A \| B | 张三 | 进行中 |"),
            vec!["方案 A | B", "张三", "进行中"]
        );
        assert_eq!(
            split_unescaped_pipes(r"| 路径 C:\\| 备注 |"),
            vec![r"路径 C:\", "备注"]
        );
        let xml = build_document_xml(
            "转义管道测试",
            "| 选项 | 说明 |\n| --- | --- |\n| A \\| B | 仅两列 |\n",
        );
        assert!(xml.contains("A | B"));
        assert!(xml.contains("仅两列"));
        // 确认表头 2 列，没有因为 `\|` 错位出第 3 列
        assert_eq!(xml.matches("<w:gridCol").count(), 2);
    }

    #[test]
    fn extract_markdown_from_docx_xml_supports_attributed_body_tag() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body w:rsidR="00AB12"><w:p><w:r><w:t>带属性的正文内容</w:t></w:r></w:p></w:body></w:document>"#;
        let md = extract_markdown_from_docx_xml(xml);
        assert_eq!(md.trim(), "带属性的正文内容");
    }

    #[test]
    fn extract_docx_content_from_bytes_and_xml_unescape_and_depth_guard() {
        let bytes = render_markdown_to_docx_with_chrome(
            "内存直读测试",
            "## 章节\n- 包含 &lt;标签&gt; 与普通内容\n",
            Some("页眉文本"),
            Some("页脚文本"),
        );
        let extracted = extract_docx_content_from_bytes(&bytes).unwrap();
        assert_eq!(extracted.header_text.as_deref(), Some("页眉文本"));
        assert_eq!(extracted.footer_text.as_deref(), Some("页脚文本"));
        assert!(extracted.body_markdown.contains("内存直读测试"));
        assert!(extracted.body_markdown.contains("&lt;标签&gt;"));

        // 单趟反转义不触发 `&amp;lt;` 双重反转义，并支持十进制与十六进制数字实体
        assert_eq!(unescape_xml_entities("&amp;lt;&lt;&gt;&#65;&#x42;&#X4E2D;"), "&lt;<>AB中");

        // 极深嵌套行内 Markdown 不栈溢出
        let deep = format!("{}text{}", "**~~".repeat(64), "~~**".repeat(64));
        let runs = parse_inline_markdown(&deep, RunStyle::default());
        assert!(!runs.is_empty());

        // 超多列表格列宽兜底 >= 120
        let many_cols: Vec<String> = (0..100).map(|i| format!("C{}", i)).collect();
        let tbl_xml = render_table(&many_cols, &[]);
        assert!(tbl_xml.contains(r#"<w:gridCol w:w="120"/>"#));
    }
}
