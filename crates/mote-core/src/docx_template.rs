//! Word (.docx) 原版表格母版保真解析、清洗、预览结构提取与回填引擎。
//!
//! 设计目标：
//! 1. 上传历史 `.docx` 蒸馏模板时，完整解析原 Word 的表格结构（含横向/纵向合并单元格、
//!    双线外框、底色填充、列宽比例、字体对齐、页眉/页脚文本及图片 Logo 存在性）；
//! 2. 自动区分「固定表头/字段标签」「单值字段槽位」「跨列大段内容槽位」「动态重复明细表」，
//!    将样例中的具体人名、客户名、业务事实和多余示例行彻底清空，保存为干净的原版 `.docx` 母版；
//! 3. 平时在 Mote 笔记中仍沿用清爽的分段 Markdown 阅读与编辑（字段名与原 Word 槽位一一对齐）；
//! 4. 点击「导出 Word」时，直接把定稿 Markdown 精准回填进原版 `.docx` 母版中（动态克隆明细表行、
//!    无损保留原 ZIP 内全部样式、主题、页眉、页脚与公司 Logo 图片），实现 100% 原样式交付。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use crate::docx::{
    consume_balanced_tag, crc32_ieee, escape_xml_text, extract_attr_value, extract_docx_runs_text,
    find_tag_inner_range, find_tag_start, is_meaningful_chrome_line, split_unescaped_pipes,
};
use crate::error::{MoteError, Result};
use crate::templates::{SUMMARY_END_MARKER, SUMMARY_START_MARKER};

/// 解析并清洗后的 Word 表格母版结构（既用于前端高保真表格预览，也用于导出 `.docx` 精准回填）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocxTemplateLayout {
    pub has_tables: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer_text: Option<String>,
    #[serde(default)]
    pub has_header_media: bool,
    #[serde(default)]
    pub has_footer_media: bool,
    #[serde(default)]
    pub tables: Vec<DocxTableLayout>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocxTableLayout {
    pub table_index: usize,
    pub col_count: usize,
    /// 各网格列宽百分比（供前端还原原表列宽比例）
    #[serde(default)]
    pub col_width_percents: Vec<f32>,
    #[serde(default)]
    pub has_double_border: bool,
    pub rows: Vec<DocxRowLayout>,
    #[serde(default)]
    pub dynamic_groups: Vec<DocxDynamicTableGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocxRowKind {
    Normal,
    Spacer,
    DynamicHeader,
    DynamicTemplateRow,
    DroppedSampleRow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocxRowLayout {
    pub row_index: usize,
    pub kind: DocxRowKind,
    pub cells: Vec<DocxCellLayout>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocxCellRole {
    StaticLabel,
    FieldSlot,
    RichBlockSlot,
    DynamicCell,
    Spacer,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocxCellLayout {
    pub cell_index: usize,
    pub colspan: usize,
    pub rowspan: usize,
    #[serde(default)]
    pub vmerge_continue: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    #[serde(default)]
    pub bold: bool,
    pub role: DocxCellRole,
    /// 静态单元格保留的原文（如「会议名称」「主要内容/Contents」「#No」）
    #[serde(default)]
    pub label_text: String,
    /// 动态槽位的语义字段名（如 `会议名称`、`主办方`、`参会人员`、`主要内容/Contents`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_key: Option<String>,
    /// 同一单元格内保留在正文前的短标签前缀（如 `议题/Topic`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserve_prefix: Option<String>,
    /// 清洗后用于空模板预览与母版占位的干净提示文案
    #[serde(default)]
    pub placeholder: String,
    /// 大段正文格内探测到的子小节标题（如 `主要沟通内容`、`参会方提问及关注点`、`下一步计划`）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sub_headings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocxDynamicTableGroup {
    pub section_key: String,
    pub header_row_index: usize,
    pub template_row_index: usize,
    pub drop_row_indices: Vec<usize>,
    pub columns: Vec<String>,
}

/// 内部原始解析态（保留样例原文以便分析角色，但绝不序列化持久化）
#[derive(Debug, Clone)]
struct RawCell {
    cell_index: usize,
    colspan: usize,
    rowspan: usize,
    vmerge_continue: bool,
    bg_color: Option<String>,
    align: Option<String>,
    bold: bool,
    paragraphs: Vec<String>,
}

impl RawCell {
    fn full_text(&self) -> String {
        self.paragraphs.join("\n").trim().to_string()
    }
    fn inline_text(&self) -> String {
        self.paragraphs
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
    fn is_empty(&self) -> bool {
        self.paragraphs.iter().all(|p| p.trim().is_empty())
    }
}

#[derive(Debug, Clone)]
struct RawRow {
    row_index: usize,
    cells: Vec<RawCell>,
}

/// 从原始 `.docx` 字节流解析出高保真表格母版结构（含页眉/页脚文本与图片检测）
pub fn analyze_docx_template_bytes(docx_bytes: &[u8]) -> Result<DocxTemplateLayout> {
    let entries = read_zip_entries(docx_bytes)?;
    let find_text = |name: &str| -> Option<String> {
        entries
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, data)| String::from_utf8_lossy(data).into_owned())
    };

    let doc_xml = find_text("word/document.xml")
        .ok_or_else(|| MoteError::Config("Word 文档缺少 word/document.xml，无法解析".to_string()))?;

    let header_parts = ["word/header1.xml", "word/header2.xml", "word/header3.xml"];
    let footer_parts = ["word/footer1.xml", "word/footer2.xml", "word/footer3.xml"];
    let (header_text, has_header_media) = inspect_chrome_xmls(&entries, &header_parts);
    let (footer_text, has_footer_media) = inspect_chrome_xmls(&entries, &footer_parts);

    let tables = parse_all_tables_layout(&doc_xml);
    let has_tables = !tables.is_empty();

    Ok(DocxTemplateLayout {
        has_tables,
        header_text,
        footer_text,
        has_header_media,
        has_footer_media,
        tables,
    })
}

const HEADER_TITLE_PLACEHOLDER: &str = "{{MOTE_DOC_TITLE}}";

/// 清洗原 `.docx` 字节流为可安全保存的空白样式母版，并同步返回行号紧缩后的 `DocxTemplateLayout`：
/// - 100% 保留原 ZIP 内全部样式、字体、主题、页眉、页脚与公司 Logo 图片；
/// - 彻底清除 `word/document.xml` 中的样例具体人名、客户名、日期与业务事实，替换为干净占位；
/// - 同步清洗 `word/header*.xml` 中的旧文档标题文字为 `{{MOTE_DOC_TITLE}}`（完整保留 Logo 图片与对齐空格）；
/// - 删除动态明细表的第 2..N 条样例数据行，仅保留 1 行作为样式克隆模板，并重排后续行索引避免错位。
pub fn sanitize_docx_master_bytes(
    docx_bytes: &[u8],
    layout: &DocxTemplateLayout,
) -> Result<(Vec<u8>, DocxTemplateLayout)> {
    let mut entries = read_zip_entries(docx_bytes)?;
    let Some((_, doc_bytes)) = entries.iter_mut().find(|(n, _)| n == "word/document.xml") else {
        return Err(MoteError::Config(
            "Word 母版缺少 word/document.xml".to_string(),
        ));
    };

    let doc_xml = String::from_utf8_lossy(doc_bytes).into_owned();
    let cleaned_xml = rewrite_document_xml_for_sanitize(&doc_xml, layout);
    *doc_bytes = cleaned_xml.into_bytes();

    // 同步清洗页眉中的旧文档/会议标题文字，保留公司 Logo 图片与原有对齐空格
    for (name, data) in entries.iter_mut() {
        if name.starts_with("word/header") && name.ends_with(".xml") {
            let hdr_xml = String::from_utf8_lossy(data).into_owned();
            let cleaned_hdr = rewrite_header_xml_title(&hdr_xml, HEADER_TITLE_PLACEHOLDER);
            *data = cleaned_hdr.into_bytes();
        }
    }

    let mut compacted_layout = compact_layout_after_sanitize(layout);
    // 旧页眉标题已被清洗为动态占位，避免在模板预览中继续回显历史客户名
    if compacted_layout.header_text.is_some() {
        compacted_layout.header_text = Some("【当前文档标题（导出时自动填入）】".to_string());
    }
    Ok((write_zip_entries(&entries), compacted_layout))
}

fn compact_layout_after_sanitize(layout: &DocxTemplateLayout) -> DocxTemplateLayout {
    let mut next = layout.clone();
    for table in &mut next.tables {
        let mut old_to_new: HashMap<usize, usize> = HashMap::new();
        let mut new_rows = Vec::with_capacity(table.rows.len());
        for row in &table.rows {
            if row.kind == DocxRowKind::DroppedSampleRow {
                continue;
            }
            let new_idx = new_rows.len();
            old_to_new.insert(row.row_index, new_idx);
            let mut r = row.clone();
            r.row_index = new_idx;
            new_rows.push(r);
        }
        table.rows = new_rows;
        for grp in &mut table.dynamic_groups {
            if let Some(&nh) = old_to_new.get(&grp.header_row_index) {
                grp.header_row_index = nh;
            }
            if let Some(&nt) = old_to_new.get(&grp.template_row_index) {
                grp.template_row_index = nt;
            }
            grp.drop_row_indices.clear();
        }
    }
    next
}

/// 将用户清爽分段编辑定稿后的 Markdown 精准回填进原版 `.docx` 表格母版：
/// - 原样保留双线外框、浅蓝表头底色、合并单元格、列宽、字体、页眉/页脚与 Logo 图片；
/// - 动态明细表按实际条数克隆原 `<w:tr>` 行样式自动增减行数；
/// - 若用户在笔记里新增了母版之外的章节，自动兜底并入大段内容格或表尾，确保绝不丢失文字。
pub fn fill_docx_template_from_markdown(
    master_docx_bytes: &[u8],
    layout: &DocxTemplateLayout,
    title: &str,
    markdown_body: &str,
) -> Result<Vec<u8>> {
    let mut entries = read_zip_entries(master_docx_bytes)?;
    let Some((_, doc_bytes)) = entries.iter_mut().find(|(n, _)| n == "word/document.xml") else {
        return Err(MoteError::Config(
            "Word 母版缺少 word/document.xml".to_string(),
        ));
    };

    let clean_md = strip_summary_markers_only(markdown_body);
    let parsed = parse_structured_markdown(title, &clean_md);
    let doc_xml = String::from_utf8_lossy(doc_bytes).into_owned();
    let filled_xml = rewrite_document_xml_with_content(&doc_xml, layout, &parsed);
    *doc_bytes = filled_xml.into_bytes();

    // 同步动态回填页眉标题（兼容已清洗的 `{{MOTE_DOC_TITLE}}` 母版，以及历史旧母版残留标题），
    // 100% 保留原有公司 Logo 图片、字体字号与对齐空格。
    let resolved_header_title = resolve_export_header_title(&parsed, title);
    for (name, data) in entries.iter_mut() {
        if name.starts_with("word/header") && name.ends_with(".xml") {
            let hdr_xml = String::from_utf8_lossy(data).into_owned();
            let updated_hdr = if hdr_xml.contains(HEADER_TITLE_PLACEHOLDER) {
                hdr_xml.replace(
                    HEADER_TITLE_PLACEHOLDER,
                    &escape_xml_text(&resolved_header_title),
                )
            } else {
                rewrite_header_xml_title(&hdr_xml, &resolved_header_title)
            };
            *data = updated_hdr.into_bytes();
        }
    }

    Ok(write_zip_entries(&entries))
}

/// 从已解析的正文元信息或笔记标题中提炼页眉应显示的干净文档标题
fn resolve_export_header_title(parsed: &ParsedMarkdownDoc, fallback_title: &str) -> String {
    let is_usable = |s: &str| -> bool {
        let t = s.trim();
        !t.is_empty()
            && !t.contains('【')
            && !t.contains('】')
            && t != "待补充"
            && t != "未命名"
    };

    for key in [
        "会议名称",
        "会议主题",
        "评审主题",
        "沟通主题",
        "访谈主题",
        "文档名称",
        "文档标题",
        "主题",
        "标题",
    ] {
        if let Some(val) = parsed.kv_map.get(key) {
            if is_usable(val) {
                return val.trim().to_string();
            }
        }
    }
    if is_usable(&parsed.title) {
        return parsed.title.trim().to_string();
    }
    if is_usable(fallback_title) {
        return fallback_title.trim().to_string();
    }
    String::new()
}

/// 安全重写 `word/header*.xml` 中的可见标题文字，同时 100% 保留 Logo 图片（`<w:drawing>`/`<w:pict>`）、
/// 域代码（页码等）、原有字体样式 `<w:rPr>` 与居中/右对齐用的纯空格 run。
fn rewrite_header_xml_title(xml: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(xml.len() + 64);
    let mut pos = 0usize;
    let mut replaced_any = false;

    while pos < xml.len() {
        let Some(rel_p) = find_tag_start(&xml[pos..], "w:p") else {
            out.push_str(&xml[pos..]);
            break;
        };
        let abs_p = pos + rel_p;
        out.push_str(&xml[pos..abs_p]);
        let Some((p_xml, next_p)) = consume_balanced_tag(xml, abs_p, "w:p") else {
            out.push_str(&xml[abs_p..]);
            break;
        };
        pos = next_p;

        let p_text = extract_docx_runs_text(p_xml);
        if replaced_any || !is_meaningful_chrome_line(p_text.trim()) {
            out.push_str(p_xml);
            continue;
        }

        // 在当前段落内定位包含非空白文本的 `<w:r>`，首个替换为目标文本，后续同类文本 run 仅留尾随空格
        let mut new_p = String::with_capacity(p_xml.len() + 32);
        let mut r_pos = 0usize;
        let mut wrote_title_run = false;

        while r_pos < p_xml.len() {
            let Some(rel_r) = find_tag_start(&p_xml[r_pos..], "w:r") else {
                new_p.push_str(&p_xml[r_pos..]);
                break;
            };
            let abs_r = r_pos + rel_r;
            new_p.push_str(&p_xml[r_pos..abs_r]);
            let Some((r_xml, next_r)) = consume_balanced_tag(p_xml, abs_r, "w:r") else {
                new_p.push_str(&p_xml[abs_r..]);
                break;
            };
            r_pos = next_r;

            // 包含图片、对象或域代码（页码）的 run 绝对原样保留
            if r_xml.contains("<w:drawing")
                || r_xml.contains("<w:pict")
                || r_xml.contains("<w:object")
                || r_xml.contains("<w:fldChar")
                || r_xml.contains("<w:instrText")
                || r_xml.contains("<v:imagedata")
                || r_xml.contains("<a:blip")
            {
                new_p.push_str(r_xml);
                continue;
            }

            let r_text = extract_docx_runs_text(r_xml);
            if r_text.trim().is_empty() {
                // 纯空白对齐 run 完整保留
                new_p.push_str(r_xml);
                continue;
            }

            let leading_ws: String = r_text.chars().take_while(|c| c.is_whitespace()).collect();
            let trailing_ws: String = r_text
                .chars()
                .rev()
                .take_while(|c| c.is_whitespace())
                .collect::<String>()
                .chars()
                .rev()
                .collect();

            let rpr = extract_first_rpr(r_xml);
            if !wrote_title_run {
                wrote_title_run = true;
                replaced_any = true;
                let final_text = format!("{}{}{}", leading_ws, replacement, trailing_ws);
                if !final_text.is_empty() {
                    new_p.push_str("<w:r>");
                    if let Some(rp) = rpr {
                        new_p.push_str(rp);
                    }
                    new_p.push_str("<w:t xml:space=\"preserve\">");
                    new_p.push_str(&escape_xml_text(&final_text));
                    new_p.push_str("</w:t></w:r>");
                }
            } else if !trailing_ws.is_empty() {
                new_p.push_str("<w:r>");
                if let Some(rp) = rpr {
                    new_p.push_str(rp);
                }
                new_p.push_str("<w:t xml:space=\"preserve\">");
                new_p.push_str(&escape_xml_text(&trailing_ws));
                new_p.push_str("</w:t></w:r>");
            }
        }
        out.push_str(&new_p);
    }

    out
}

fn extract_first_rpr(r_xml: &str) -> Option<&str> {
    let start = find_tag_start(r_xml, "w:rPr")?;
    let (rpr_xml, _) = consume_balanced_tag(r_xml, start, "w:rPr")?;
    Some(rpr_xml)
}

/// 根据已识别的 `DocxTemplateLayout` 生成与原 Word 表格槽位 100% 对齐、且高度保留原文档代入感的清爽 Markdown 骨架
/// （供平时在 Mote 笔记内生成、编辑与搜索使用）
pub fn build_markdown_structure_from_docx_layout(layout: &DocxTemplateLayout) -> String {
    let mut blocks: Vec<String> = Vec::new();
    let mut seen_meta: HashSet<String> = HashSet::new();
    let mut paired_meta_rows: Vec<(String, String, String, String)> = Vec::new();
    let mut single_meta_lines: Vec<String> = Vec::new();

    let flush_meta = |paired: &mut Vec<(String, String, String, String)>,
                      singles: &mut Vec<String>,
                      out: &mut Vec<String>| {
        if !paired.is_empty() {
            let mut tbl_lines = Vec::with_capacity(paired.len() + 2);
            tbl_lines.push("| 项目 | 内容 | 项目 | 内容 |".to_string());
            tbl_lines.push("| --- | --- | --- | --- |".to_string());
            for (k1, v1, k2, v2) in paired.drain(..) {
                tbl_lines.push(format!("| **{}** | {} | **{}** | {} |", k1, v1, k2, v2));
            }
            out.push(tbl_lines.join("\n"));
        }
        if !singles.is_empty() {
            out.push(singles.join("\n"));
            singles.clear();
        }
    };

    for table in &layout.tables {
        for row in &table.rows {
            if matches!(
                row.kind,
                DocxRowKind::Spacer
                    | DocxRowKind::DynamicHeader
                    | DocxRowKind::DynamicTemplateRow
                    | DocxRowKind::DroppedSampleRow
            ) {
                continue;
            }

            // 识别整行文档顶栏标题（如 `会议纪要/Meeting Minutes`）
            let visible_cells: Vec<&DocxCellLayout> =
                row.cells.iter().filter(|c| !c.vmerge_continue).collect();
            if visible_cells.len() == 1
                && visible_cells[0].role == DocxCellRole::StaticLabel
                && is_document_title_banner(&visible_cells[0].label_text)
                && blocks.is_empty()
            {
                blocks.push(format!("# {}", visible_cells[0].label_text.trim()));
                continue;
            }

            // 识别 4 列成对键值对行（如 `会议名称 | 值 | 主办方 | 值`），用规整 4 列 Markdown 表格保留原表单代入感
            let field_slots: Vec<&DocxCellLayout> = visible_cells
                .iter()
                .copied()
                .filter(|c| c.role == DocxCellRole::FieldSlot)
                .collect();
            if visible_cells.len() == 4 && field_slots.len() == 2 {
                let k1 = field_slots[0]
                    .slot_key
                    .as_deref()
                    .unwrap_or("字段")
                    .trim()
                    .to_string();
                let k2 = field_slots[1]
                    .slot_key
                    .as_deref()
                    .unwrap_or("字段")
                    .trim()
                    .to_string();
                let v1 = non_empty_placeholder(field_slots[0], &k1);
                let v2 = non_empty_placeholder(field_slots[1], &k2);
                if seen_meta.insert(normalize_slot_key(&k1)) | seen_meta.insert(normalize_slot_key(&k2)) {
                    paired_meta_rows.push((k1, v1, k2, v2));
                }
                continue;
            }

            for cell in visible_cells {
                match cell.role {
                    DocxCellRole::FieldSlot => {
                        let key = cell
                            .slot_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("字段");
                        if seen_meta.insert(normalize_slot_key(key)) {
                            let hint = non_empty_placeholder(cell, key);
                            single_meta_lines.push(format!("- **{}**：{}", key, hint));
                        }
                    }
                    DocxCellRole::RichBlockSlot => {
                        flush_meta(&mut paired_meta_rows, &mut single_meta_lines, &mut blocks);
                        let heading = cell
                            .slot_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("主要内容");
                        let hint = if !cell.placeholder.trim().is_empty() {
                            cell.placeholder.trim().to_string()
                        } else {
                            format!("【按实际讨论内容分点整理{}】", heading)
                        };
                        blocks.push(format!("## {}\n- {}", heading, hint));
                    }
                    _ => {}
                }
            }
        }

        flush_meta(&mut paired_meta_rows, &mut single_meta_lines, &mut blocks);

        for grp in &table.dynamic_groups {
            if grp.columns.is_empty() {
                continue;
            }
            let header_row = format!("| {} |", grp.columns.join(" | "));
            let sep_row = format!("| {} |", vec!["---"; grp.columns.len()].join(" | "));
            let sample_cells: Vec<String> = grp
                .columns
                .iter()
                .enumerate()
                .map(|(i, col)| dynamic_cell_placeholder(col, i))
                .collect();
            let sample_row = format!("| {} |", sample_cells.join(" | "));
            blocks.push(format!(
                "## {}\n{}\n{}\n{}",
                grp.section_key, header_row, sep_row, sample_row
            ));
        }
    }

    flush_meta(&mut paired_meta_rows, &mut single_meta_lines, &mut blocks);
    blocks.join("\n\n")
}

fn non_empty_placeholder(cell: &DocxCellLayout, key: &str) -> String {
    let trimmed = cell.placeholder.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        default_placeholder_for_key(key)
    }
}

/// 生成给 LLM 蒸馏模板时使用的「原 Word 表格槽位对齐约束提示」
pub fn build_docx_slot_alignment_prompt(layout: &DocxTemplateLayout) -> String {
    if !layout.has_tables {
        return String::new();
    }
    let mut doc_banner: Option<String> = None;
    let mut paired_fields: Vec<(String, String)> = Vec::new();
    let mut single_fields: Vec<String> = Vec::new();
    let mut blocks = Vec::new();
    let mut tables = Vec::new();

    for table in &layout.tables {
        for row in &table.rows {
            if matches!(
                row.kind,
                DocxRowKind::DynamicHeader
                    | DocxRowKind::DynamicTemplateRow
                    | DocxRowKind::DroppedSampleRow
                    | DocxRowKind::Spacer
            ) {
                continue;
            }
            let visible: Vec<&DocxCellLayout> =
                row.cells.iter().filter(|c| !c.vmerge_continue).collect();
            if doc_banner.is_none()
                && visible.len() == 1
                && visible[0].role == DocxCellRole::StaticLabel
                && is_document_title_banner(&visible[0].label_text)
            {
                doc_banner = Some(visible[0].label_text.trim().to_string());
                continue;
            }
            let row_fields: Vec<String> = visible
                .iter()
                .filter(|c| c.role == DocxCellRole::FieldSlot)
                .filter_map(|c| c.slot_key.clone())
                .collect();
            if visible.len() == 4 && row_fields.len() == 2 {
                paired_fields.push((row_fields[0].clone(), row_fields[1].clone()));
                continue;
            }
            for cell in visible {
                match cell.role {
                    DocxCellRole::FieldSlot => {
                        if let Some(k) = &cell.slot_key {
                            if !single_fields.contains(k) {
                                single_fields.push(k.clone());
                            }
                        }
                    }
                    DocxCellRole::RichBlockSlot => {
                        if let Some(k) = &cell.slot_key {
                            if !blocks.contains(k) {
                                blocks.push(k.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for grp in &table.dynamic_groups {
            tables.push(format!(
                "「{}」（表头列：{}）",
                grp.section_key,
                grp.columns.join(" | ")
            ));
        }
    }

    let mut lines = vec![
        "【重要：原 Word 表格母版已自动保留，导出 Word 时会自动按字段名与章节名回填进原表格！】".to_string(),
        "因此请你在输出 `output_structure`（平时在笔记里编辑用的清爽 Markdown 骨架）时，既要尽量保留原 Word 的区块顺序、中英双语标题与视觉代入感，又要让每个字段名和章节名与下方原 Word 表格槽位 100% 严格对齐：".to_string(),
    ];
    if let Some(banner) = doc_banner {
        lines.push(format!("- 文档顶部主标题保持原样：`# {}`", banner));
    }
    if !paired_fields.is_empty() {
        let pairs_str = paired_fields
            .iter()
            .map(|(a, b)| format!("{} / {}", a, b))
            .collect::<Vec<_>>()
            .join("；");
        lines.push(format!(
            "- 成对元信息字段（推荐用规整的 4 列 Markdown 表格 `| **字段1** | 【占位】 | **字段2** | 【占位】 |` 保留原表单代入感，不要产生空列）：{}",
            pairs_str
        ));
    }
    if !single_fields.is_empty() {
        lines.push(format!(
            "- 整行元信息字段（用 `- **字段名**：【占位】` 按原顺序列出）：{}",
            single_fields.join("、")
        ));
    }
    if !blocks.is_empty() {
        lines.push(format!(
            "- 主体内容章节（用 `## 原章节名` + `### 通用子小节` 清爽分段组织；子小节标题必须彻底通用化，严禁残留样例里的具体客户名或发言人姓名）：{}",
            blocks.join("；")
        ));
    }
    if !tables.is_empty() {
        lines.push(format!(
            "- 动态明细表（用 `## 原表名` + 原列头标准 Markdown 表格，仅写 1 行动态示例行，严禁写死固定多行）：{}",
            tables.join("；")
        ));
    }
    lines.join("\n")
}

// ============================================================================
// 一、Word 表格布局与槽位智能识别
// ============================================================================

fn inspect_chrome_xmls(
    entries: &[(String, Vec<u8>)],
    candidates: &[&str],
) -> (Option<String>, bool) {
    let mut collected: Vec<String> = Vec::new();
    let mut has_media = false;
    for part in candidates {
        let Some((_, data)) = entries.iter().find(|(n, _)| n == part) else {
            continue;
        };
        let xml = String::from_utf8_lossy(data);
        if xml.contains("<w:drawing")
            || xml.contains("<v:imagedata")
            || xml.contains("<a:blip")
            || xml.contains("<w:pict")
        {
            has_media = true;
        }
        let mut lines = Vec::new();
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
    let text = if collected.is_empty() {
        None
    } else {
        Some(collected.join("\n"))
    };
    (text, has_media)
}

fn parse_all_tables_layout(doc_xml: &str) -> Vec<DocxTableLayout> {
    let body = find_tag_inner_range(doc_xml, "w:body")
        .map(|(start, end)| &doc_xml[start..end])
        .unwrap_or(doc_xml);
    let mut layouts = Vec::new();
    let mut pos = 0usize;
    let mut table_index = 0usize;

    while pos < body.len() {
        let Some(rel_tbl) = find_tag_start(&body[pos..], "w:tbl") else {
            break;
        };
        let abs_tbl = pos + rel_tbl;
        let Some((tbl_xml, next_pos)) = consume_balanced_tag(body, abs_tbl, "w:tbl") else {
            break;
        };
        pos = next_pos;

        if let Some(layout) = analyze_single_table(table_index, tbl_xml) {
            layouts.push(layout);
        }
        table_index += 1;
    }

    layouts
}

fn analyze_single_table(table_index: usize, tbl_xml: &str) -> Option<DocxTableLayout> {
    let (grid_widths, has_double_border) = parse_table_props(tbl_xml);
    let raw_rows = parse_raw_table_rows(tbl_xml);
    if raw_rows.is_empty() {
        return None;
    }

    let max_span_cols = raw_rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.colspan).sum::<usize>())
        .max()
        .unwrap_or(1);
    let col_count = grid_widths.len().max(max_span_cols).max(1);

    let col_width_percents = if !grid_widths.is_empty() {
        let sum: f32 = grid_widths.iter().sum();
        if sum > 0.0 {
            grid_widths
                .iter()
                .map(|w| ((w / sum) * 1000.0).round() / 10.0)
                .collect()
        } else {
            vec![(1000.0 / col_count as f32).round() / 10.0; col_count]
        }
    } else {
        vec![(1000.0 / col_count as f32).round() / 10.0; col_count]
    };

    // Pass 1: 识别所有「动态重复明细表区块」（如 `#No | 后续跟进 | 负责人 | 计划完成日期` + 1..N 数据行）
    let dynamic_groups = detect_dynamic_groups(&raw_rows);
    let mut header_rows: HashSet<usize> = HashSet::new();
    let mut template_rows: HashMap<usize, &DocxDynamicTableGroup> = HashMap::new();
    let mut dropped_rows: HashSet<usize> = HashSet::new();

    for grp in &dynamic_groups {
        header_rows.insert(grp.header_row_index);
        template_rows.insert(grp.template_row_index, grp);
        for &d in &grp.drop_row_indices {
            dropped_rows.insert(d);
        }
    }

    // Pass 2: 逐行分类单元格角色
    let mut rows_layout: Vec<DocxRowLayout> = Vec::with_capacity(raw_rows.len());
    let mut last_section_title: Option<String> = None;

    for raw_row in &raw_rows {
        let ridx = raw_row.row_index;

        if dropped_rows.contains(&ridx) {
            rows_layout.push(DocxRowLayout {
                row_index: ridx,
                kind: DocxRowKind::DroppedSampleRow,
                cells: raw_row
                    .cells
                    .iter()
                    .map(|c| make_cell_layout(c, DocxCellRole::Spacer, String::new(), None, None, String::new(), Vec::new()))
                    .collect(),
            });
            continue;
        }

        if header_rows.contains(&ridx) {
            let cells = raw_row
                .cells
                .iter()
                .map(|c| {
                    make_cell_layout(
                        c,
                        DocxCellRole::StaticLabel,
                        c.inline_text(),
                        None,
                        None,
                        String::new(),
                        Vec::new(),
                    )
                })
                .collect();
            rows_layout.push(DocxRowLayout {
                row_index: ridx,
                kind: DocxRowKind::DynamicHeader,
                cells,
            });
            continue;
        }

        if let Some(grp) = template_rows.get(&ridx) {
            let cells = raw_row
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let col_name = grp.columns.get(i).cloned().unwrap_or_else(|| format!("列{}", i + 1));
                    let ph = dynamic_cell_placeholder(&col_name, i);
                    make_cell_layout(
                        c,
                        DocxCellRole::DynamicCell,
                        String::new(),
                        Some(col_name),
                        None,
                        ph,
                        Vec::new(),
                    )
                })
                .collect();
            rows_layout.push(DocxRowLayout {
                row_index: ridx,
                kind: DocxRowKind::DynamicTemplateRow,
                cells,
            });
            continue;
        }

        // 空隔断行
        if raw_row.cells.iter().all(|c| c.is_empty()) {
            let cells = raw_row
                .cells
                .iter()
                .map(|c| make_cell_layout(c, DocxCellRole::Spacer, String::new(), None, None, String::new(), Vec::new()))
                .collect();
            rows_layout.push(DocxRowLayout {
                row_index: ridx,
                kind: DocxRowKind::Spacer,
                cells,
            });
            continue;
        }

        // 单单元格行（或仅 1 个非空格横跨整行）
        let non_empty_indices: Vec<usize> = raw_row
            .cells
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.is_empty() && !c.vmerge_continue)
            .map(|(i, _)| i)
            .collect();

        if raw_row.cells.len() == 1 || (non_empty_indices.len() == 1 && raw_row.cells[non_empty_indices[0]].colspan >= col_count.saturating_sub(1).max(1)) {
            let target_idx = non_empty_indices.first().copied().unwrap_or(0);
            let cell = &raw_row.cells[target_idx];
            let full = cell.full_text();
            let char_count = full.chars().count();

            // 1) 检查是否为「单格内：短前缀标签 + 正文」（例如 `议题/Topic\n探讨 AI 能力落地`）
            if let Some((prefix, _rest)) = split_inline_label_prefix(&cell.paragraphs) {
                let mut cells = Vec::with_capacity(raw_row.cells.len());
                for (i, c) in raw_row.cells.iter().enumerate() {
                    if i == target_idx {
                        let ph = default_placeholder_for_key(&prefix);
                        cells.push(make_cell_layout(
                            c,
                            DocxCellRole::FieldSlot,
                            prefix.clone(),
                            Some(prefix.clone()),
                            Some(prefix.clone()),
                            ph,
                            Vec::new(),
                        ));
                    } else {
                        cells.push(make_cell_layout(
                            c,
                            DocxCellRole::Spacer,
                            String::new(),
                            None,
                            None,
                            String::new(),
                            Vec::new(),
                        ));
                    }
                }
                rows_layout.push(DocxRowLayout {
                    row_index: ridx,
                    kind: DocxRowKind::Normal,
                    cells,
                });
                continue;
            }

            // 2) 短单行横幅/分节标题（如 `会议纪要/Meeting Minutes`、`主要内容/Contents`）
            let looks_like_banner = cell.paragraphs.len() <= 1
                && char_count <= 36
                && !looks_like_content_sentence(&full)
                && (cell.bg_color.is_some()
                    || cell.bold
                    || cell.align.as_deref() == Some("center")
                    || full.contains('/')
                    || char_count <= 18);

            if looks_like_banner {
                last_section_title = Some(full.clone());
                let cells = raw_row
                    .cells
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        if i == target_idx {
                            make_cell_layout(
                                c,
                                DocxCellRole::StaticLabel,
                                full.clone(),
                                None,
                                None,
                                String::new(),
                                Vec::new(),
                            )
                        } else {
                            make_cell_layout(
                                c,
                                DocxCellRole::Spacer,
                                String::new(),
                                None,
                                None,
                                String::new(),
                                Vec::new(),
                            )
                        }
                    })
                    .collect();
                rows_layout.push(DocxRowLayout {
                    row_index: ridx,
                    kind: DocxRowKind::Normal,
                    cells,
                });
                continue;
            }

            // 3) 跨列大段内容格（如 `主要内容/Contents` 下的多段讨论内容大格）
            //    严禁在此用启发式从原样例抓取短行当子标题，避免把客户名/发言人姓名误写成固定模板小节；
            //    内部子小节与占位文案统一以蒸馏后的唯一事实源 `output_structure` 为准！
            let section_key = last_section_title
                .clone()
                .filter(|t| !is_document_title_banner(t))
                .unwrap_or_else(|| "主要内容".to_string());
            let placeholder = format!("【按实际讨论内容分点整理{}】", section_key);

            let cells = raw_row
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    if i == target_idx {
                        make_cell_layout(
                            c,
                            DocxCellRole::RichBlockSlot,
                            String::new(),
                            Some(section_key.clone()),
                            None,
                            placeholder.clone(),
                            Vec::new(),
                        )
                    } else {
                        make_cell_layout(
                            c,
                            DocxCellRole::Spacer,
                            String::new(),
                            None,
                            None,
                            String::new(),
                            Vec::new(),
                        )
                    }
                })
                .collect();
            rows_layout.push(DocxRowLayout {
                row_index: ridx,
                kind: DocxRowKind::Normal,
                cells,
            });
            continue;
        }

        // 多列键值对行（支持 2 列 `[Label | Value]`、4 列 `[L1 | V1 | L2 | V2]`、6 列 `[L1 | V1 | L2 | V2 | L3 | V3]`，
        // 以及「第 0 格为标签 + 第 1 格为值 + 后续为空」的未合并写法）
        let mut cells_layout: Vec<DocxCellLayout> = Vec::with_capacity(raw_row.cells.len());
        let mut idx = 0usize;
        while idx < raw_row.cells.len() {
            let c = &raw_row.cells[idx];
            if c.vmerge_continue {
                cells_layout.push(make_cell_layout(
                    c,
                    DocxCellRole::Spacer,
                    String::new(),
                    None,
                    None,
                    String::new(),
                    Vec::new(),
                ));
                idx += 1;
                continue;
            }

            let label_candidate = c.inline_text();
            let has_next = idx + 1 < raw_row.cells.len() && !raw_row.cells[idx + 1].vmerge_continue;
            if has_next && looks_like_field_label(&label_candidate) {
                let clean_key = label_candidate
                    .trim_end_matches([':', '：', ' '])
                    .trim()
                    .to_string();
                cells_layout.push(make_cell_layout(
                    c,
                    DocxCellRole::StaticLabel,
                    label_candidate,
                    None,
                    None,
                    String::new(),
                    Vec::new(),
                ));

                let val_cell = &raw_row.cells[idx + 1];
                let ph = default_placeholder_for_key(&clean_key);
                let is_large_rich = val_cell.paragraphs.len() >= 4
                    || val_cell.full_text().chars().count() >= 180;
                if is_large_rich && !is_people_field(&clean_key) {
                    cells_layout.push(make_cell_layout(
                        val_cell,
                        DocxCellRole::RichBlockSlot,
                        String::new(),
                        Some(clean_key),
                        None,
                        ph,
                        Vec::new(),
                    ));
                } else {
                    cells_layout.push(make_cell_layout(
                        val_cell,
                        DocxCellRole::FieldSlot,
                        String::new(),
                        Some(clean_key),
                        None,
                        ph,
                        Vec::new(),
                    ));
                }
                idx += 2;
                continue;
            }

            // 兜底：若不是键值对，保留静态标签或空格
            if c.is_empty() {
                cells_layout.push(make_cell_layout(
                    c,
                    DocxCellRole::Spacer,
                    String::new(),
                    None,
                    None,
                    String::new(),
                    Vec::new(),
                ));
            } else {
                cells_layout.push(make_cell_layout(
                    c,
                    DocxCellRole::StaticLabel,
                    c.full_text(),
                    None,
                    None,
                    String::new(),
                    Vec::new(),
                ));
            }
            idx += 1;
        }

        rows_layout.push(DocxRowLayout {
            row_index: ridx,
            kind: DocxRowKind::Normal,
            cells: cells_layout,
        });
    }

    Some(DocxTableLayout {
        table_index,
        col_count,
        col_width_percents,
        has_double_border,
        rows: rows_layout,
        dynamic_groups,
    })
}

fn make_cell_layout(
    raw: &RawCell,
    role: DocxCellRole,
    label_text: String,
    slot_key: Option<String>,
    preserve_prefix: Option<String>,
    placeholder: String,
    sub_headings: Vec<String>,
) -> DocxCellLayout {
    DocxCellLayout {
        cell_index: raw.cell_index,
        colspan: raw.colspan,
        rowspan: raw.rowspan,
        vmerge_continue: raw.vmerge_continue,
        bg_color: raw.bg_color.clone(),
        align: raw.align.clone(),
        bold: raw.bold,
        role,
        label_text,
        slot_key,
        preserve_prefix,
        placeholder,
        sub_headings,
    }
}

fn parse_table_props(tbl_xml: &str) -> (Vec<f32>, bool) {
    let mut widths = Vec::new();
    let mut has_double_border = false;

    if let Some(rel_pr) = find_tag_start(tbl_xml, "w:tblPr") {
        if let Some((pr_xml, _)) = consume_balanced_tag(tbl_xml, rel_pr, "w:tblPr") {
            if pr_xml.contains("w:val=\"double\"")
                || pr_xml.contains("w:val=\"thinThick")
                || pr_xml.contains("w:val=\"thickThin")
                || pr_xml.contains("w:val=\"triple\"")
            {
                has_double_border = true;
            }
        }
    }

    if let Some(rel_grid) = find_tag_start(tbl_xml, "w:tblGrid") {
        if let Some((grid_xml, _)) = consume_balanced_tag(tbl_xml, rel_grid, "w:tblGrid") {
            let mut pos = 0usize;
            while pos < grid_xml.len() {
                let Some(rel_col) = find_tag_start(&grid_xml[pos..], "w:gridCol") else {
                    break;
                };
                let abs = pos + rel_col;
                let Some(gt) = grid_xml[abs..].find('>') else {
                    break;
                };
                let tag = &grid_xml[abs..=abs + gt];
                if let Some(w_str) = extract_attr_value(tag, "<w:gridCol", "w:w") {
                    if let Ok(w) = w_str.parse::<f32>() {
                        if w > 0.0 {
                            widths.push(w);
                        }
                    }
                }
                pos = abs + gt + 1;
            }
        }
    }

    (widths, has_double_border)
}

fn parse_raw_table_rows(tbl_xml: &str) -> Vec<RawRow> {
    let mut rows: Vec<RawRow> = Vec::new();
    let mut pos = 0usize;
    let mut row_index = 0usize;

    // 跳过 tblPr / tblGrid 之前的部分，逐个消费直接子级 <w:tr>
    while pos < tbl_xml.len() {
        let Some(rel_tr) = find_tag_start(&tbl_xml[pos..], "w:tr") else {
            break;
        };
        let abs_tr = pos + rel_tr;
        let Some((tr_xml, next_tr)) = consume_balanced_tag(tbl_xml, abs_tr, "w:tr") else {
            break;
        };
        pos = next_tr;

        let mut cells = Vec::new();
        let mut cpos = 0usize;
        let mut cell_index = 0usize;
        while cpos < tr_xml.len() {
            let Some(rel_tc) = find_tag_start(&tr_xml[cpos..], "w:tc") else {
                break;
            };
            let abs_tc = cpos + rel_tc;
            let Some((tc_xml, next_tc)) = consume_balanced_tag(tr_xml, abs_tc, "w:tc") else {
                break;
            };
            cpos = next_tc;
            cells.push(parse_raw_cell(cell_index, tc_xml));
            cell_index += 1;
        }

        rows.push(RawRow { row_index, cells });
        row_index += 1;
    }

    // 计算纵向合并（vMerge）的 rowspan
    let mut active_vmerge: HashMap<usize, (usize, usize)> = HashMap::new();
    for r in 0..rows.len() {
        let mut col_cursor = 0usize;
        let cell_count = rows[r].cells.len();
        for c in 0..cell_count {
            let span = rows[r].cells[c].colspan.max(1);
            let is_cont = rows[r].cells[c].vmerge_continue;
            if is_cont {
                if let Some(&(start_r, start_c)) = active_vmerge.get(&col_cursor) {
                    rows[start_r].cells[start_c].rowspan += 1;
                }
            } else {
                // 检查该格是否开启新的 vMerge（我们用 rowspan == 0 临时标记 restart，或直接下面检测）
                for k in col_cursor..col_cursor + span {
                    active_vmerge.insert(k, (r, c));
                }
            }
            col_cursor += span;
        }
    }

    rows
}

fn parse_raw_cell(cell_index: usize, tc_xml: &str) -> RawCell {
    let mut colspan = 1usize;
    let mut vmerge_continue = false;
    let mut bg_color: Option<String> = None;

    if let Some(rel_pr) = find_tag_start(tc_xml, "w:tcPr") {
        if let Some((pr_xml, _)) = consume_balanced_tag(tc_xml, rel_pr, "w:tcPr") {
            if let Some(span_str) = extract_attr_value(pr_xml, "<w:gridSpan", "w:val") {
                if let Ok(v) = span_str.parse::<usize>() {
                    colspan = v.max(1);
                }
            }
            if let Some(vm_rel) = find_tag_start(pr_xml, "w:vMerge") {
                if let Some(gt) = pr_xml[vm_rel..].find('>') {
                    let tag = &pr_xml[vm_rel..=vm_rel + gt];
                    let val = extract_attr_value(tag, "<w:vMerge", "w:val").unwrap_or("");
                    if !val.eq_ignore_ascii_case("restart") {
                        vmerge_continue = true;
                    }
                }
            }
            if let Some(fill) = extract_attr_value(pr_xml, "<w:shd", "w:fill") {
                let f = fill.trim();
                if f.len() == 6
                    && f.chars().all(|ch| ch.is_ascii_hexdigit())
                    && !f.eq_ignore_ascii_case("ffffff")
                {
                    bg_color = Some(format!("#{}", f.to_uppercase()));
                }
            }
        }
    }

    let mut paragraphs = Vec::new();
    let mut align: Option<String> = None;
    let mut bold_paragraphs = 0usize;
    let mut total_non_empty_p = 0usize;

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

        if align.is_none() {
            if let Some(jc) = extract_attr_value(p_xml, "<w:jc", "w:val") {
                let mapped = match jc.to_ascii_lowercase().as_str() {
                    "center" => Some("center"),
                    "right" | "end" => Some("right"),
                    "left" | "start" => Some("left"),
                    _ => None,
                };
                if let Some(m) = mapped {
                    align = Some(m.to_string());
                }
            }
        }

        let text = extract_docx_runs_text(p_xml);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            total_non_empty_p += 1;
            if paragraph_looks_bold(p_xml) {
                bold_paragraphs += 1;
            }
            for line in trimmed.lines() {
                let l = line.trim();
                if !l.is_empty() {
                    paragraphs.push(l.to_string());
                }
            }
        }
    }

    let bold = total_non_empty_p > 0 && bold_paragraphs == total_non_empty_p;

    RawCell {
        cell_index,
        colspan,
        rowspan: 1,
        vmerge_continue,
        bg_color,
        align,
        bold,
        paragraphs,
    }
}

fn paragraph_looks_bold(p_xml: &str) -> bool {
    let mut pos = 0usize;
    while let Some(rel) = find_tag_start(&p_xml[pos..], "w:b") {
        let abs = pos + rel;
        if let Some(gt) = p_xml[abs..].find('>') {
            let tag = &p_xml[abs..=abs + gt];
            // 仅匹配 `<w:b/>`、`<w:b ...>`，不匹配 `<w:bdr>` / `<w:between>` / `<w:bCs>`
            let after_name = &tag["<w:b".len()..];
            let exact_b = after_name.starts_with('>')
                || after_name.starts_with('/')
                || after_name.starts_with(' ');
            if exact_b {
                let val = extract_attr_value(tag, "<w:b", "w:val").unwrap_or("1");
                if val != "0" && !val.eq_ignore_ascii_case("false") {
                    return true;
                }
            }
            pos = abs + gt + 1;
        } else {
            break;
        }
    }
    false
}

fn detect_dynamic_groups(raw_rows: &[RawRow]) -> Vec<DocxDynamicTableGroup> {
    let mut groups = Vec::new();
    let mut i = 0usize;

    while i + 1 < raw_rows.len() {
        let header = &raw_rows[i];
        let cols_len = header.cells.len();
        if cols_len < 2 {
            i += 1;
            continue;
        }

        // 所有列都非空且为短标题（≤ 30 字）
        let all_short_labels = header.cells.iter().all(|c| {
            let t = c.inline_text();
            !t.is_empty() && t.chars().count() <= 32 && c.paragraphs.len() <= 2
        });
        if !all_short_labels {
            i += 1;
            continue;
        }

        // 排除 4 列元数据键值行（如 `会议名称 | 北科生物 | 主办方 | 北科生物`）
        if is_metadata_kv_row(header) {
            i += 1;
            continue;
        }

        let col_texts: Vec<String> = header.cells.iter().map(|c| c.inline_text()).collect();
        let has_header_bg = header.cells.iter().filter(|c| c.bg_color.is_some()).count() >= cols_len.saturating_sub(1);
        let all_bold = header.cells.iter().all(|c| c.bold);
        let has_table_header_keyword = col_texts.iter().any(|t| is_dynamic_table_header_keyword(t));

        let next = &raw_rows[i + 1];
        let next_same_shape = next.cells.len() == cols_len
            && !next.cells.iter().all(|c| c.is_empty())
            && !is_metadata_kv_row(next)
            && header
                .cells
                .iter()
                .zip(next.cells.iter())
                .all(|(a, b)| a.colspan == b.colspan);
        let next_has_no_header_bg = next.cells.iter().all(|c| c.bg_color.is_none());

        if next_same_shape && (has_table_header_keyword || ((has_header_bg || all_bold) && next_has_no_header_bg)) {
            let mut end = i + 1;
            while end + 1 < raw_rows.len() {
                let cand = &raw_rows[end + 1];
                let cand_same_shape = cand.cells.len() == cols_len
                    && !cand.cells.iter().all(|c| c.is_empty())
                    && !is_metadata_kv_row(cand)
                    && cand.cells.iter().all(|c| c.bg_color.is_none())
                    && header
                        .cells
                        .iter()
                        .zip(cand.cells.iter())
                        .all(|(a, b)| a.colspan == b.colspan);
                if cand_same_shape {
                    end += 1;
                } else {
                    break;
                }
            }

            let section_key = infer_dynamic_section_name(&col_texts);
            let drop_row_indices: Vec<usize> = ((i + 2)..=end).map(|idx| raw_rows[idx].row_index).collect();
            groups.push(DocxDynamicTableGroup {
                section_key,
                header_row_index: header.row_index,
                template_row_index: raw_rows[i + 1].row_index,
                drop_row_indices,
                columns: col_texts,
            });
            i = end + 1;
            continue;
        }

        i += 1;
    }

    groups
}

fn is_metadata_kv_row(row: &RawRow) -> bool {
    let kws = [
        "会议名称", "会议主题", "主办方", "会议时间", "会议日期", "会议地点", "会议主持",
        "主持人", "会议记录", "记录人", "参会人员", "参与人", "项目名称", "客户名称", "部门",
    ];
    if row.cells.len() == 4 {
        let c0 = row.cells[0].inline_text();
        let c2 = row.cells[2].inline_text();
        if kws.iter().any(|k| c0.contains(k)) || kws.iter().any(|k| c2.contains(k)) {
            return true;
        }
    }
    if row.cells.len() == 2 {
        let c0 = row.cells[0].inline_text();
        if kws.iter().any(|k| c0.contains(k)) {
            return true;
        }
    }
    false
}

fn is_dynamic_table_header_keyword(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let kws = [
        "#no", "no.", "序号", "编号", "后续跟进", "follow up", "行动项", "待办",
        "负责人", "owner", "责任人", "计划完成", "scheduled", "截止日期", "deadline",
        "交付物", "里程碑", "风险", "状态", "status", "优先级", "备注",
    ];
    kws.iter().any(|k| lower.contains(k)) || lower == "no" || lower == "#"
}

fn infer_dynamic_section_name(columns: &[String]) -> String {
    // 跳过序号列，优先取第一个业务主体列的列名（如 `后续跟进/Follow Up`）
    for col in columns {
        let l = col.trim().to_ascii_lowercase();
        if l == "#no" || l == "no" || l == "no." || l == "#" || l == "序号" || l == "编号" || l == "id" {
            continue;
        }
        return col.trim().to_string();
    }
    "明细清单".to_string()
}

fn split_inline_label_prefix(paragraphs: &[String]) -> Option<(String, String)> {
    if paragraphs.is_empty() {
        return None;
    }
    let first = paragraphs[0].trim();
    // 情形 A：第一段是极短字段标签（如 `议题/Topic`），后续还有 1~2 段正文（排除整篇大段讨论）
    if paragraphs.len() >= 2 && paragraphs.len() <= 3 && looks_like_field_label(first) {
        let rest = paragraphs[1..].join("\n").trim().to_string();
        if !rest.is_empty() && rest.chars().count() <= 160 {
            return Some((first.trim_end_matches([':', '：', ' ']).to_string(), rest));
        }
    }
    // 情形 B：单段内以 `议题/Topic`、`会议议题：` 等短前缀开头并紧跟具体内容
    let inline_prefixes = ["议题/Topic", "议题/topic", "会议议题", "主题/Topic", "议题：", "议题:"];
    for p in inline_prefixes {
        if let Some(rest) = first.strip_prefix(p) {
            let clean_rest = rest.trim_start_matches([':', '：', ' ', '\t']).trim();
            if !clean_rest.is_empty() || paragraphs.len() > 1 {
                let key = p.trim_end_matches([':', '：', ' ']).to_string();
                return Some((key, clean_rest.to_string()));
            }
        }
    }
    None
}

fn looks_like_field_label(s: &str) -> bool {
    let trimmed = s.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > 20 {
        return false;
    }
    if trimmed.ends_with('。') || trimmed.ends_with('；') || trimmed.ends_with('，') {
        return false;
    }
    // 排除纯数字或明显日期
    if trimmed.chars().all(|c| c.is_ascii_digit() || c == '-' || c == '/' || c == ':' || c == ' ') {
        return false;
    }
    true
}

fn looks_like_content_sentence(s: &str) -> bool {
    s.contains('。') || s.contains('；') || s.chars().count() > 36
}

fn is_document_title_banner(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("会议纪要") || lower.contains("meeting minutes") || lower.contains("报告")
}

fn is_people_field(key: &str) -> bool {
    key.contains("参会") || key.contains("参与") || key.contains("人员") || key.contains("出席")
}

fn default_placeholder_for_key(key: &str) -> String {
    let k = key.trim();
    if k.contains("时间") || k.contains("日期") {
        "YYYY-MM-DD".to_string()
    } else if is_people_field(k) {
        "【按单位或角色列出参会人】".to_string()
    } else if k.contains("议题") || k.contains("Topic") || k.contains("主题") {
        "【概括本次会议的核心议题】".to_string()
    } else {
        format!("【填写{}】", k)
    }
}

fn dynamic_cell_placeholder(col_name: &str, col_idx: usize) -> String {
    let lower = col_name.trim().to_ascii_lowercase();
    if col_idx == 0 && (lower.contains("no") || lower.contains("序号") || lower.contains("编号") || lower == "#") {
        "1".to_string()
    } else if lower.contains("日期") || lower.contains("时间") || lower.contains("time") || lower.contains("date") {
        "【YYYY-MM-DD 或待定】".to_string()
    } else if lower.contains("负责") || lower.contains("owner") || lower.contains("责任人") {
        "【负责人】".to_string()
    } else if lower.contains("跟进") || lower.contains("follow") || lower.contains("事项") || lower.contains("行动") {
        "【按实际内容动态整理跟进事项，按需增减行数】".to_string()
    } else {
        format!("【填写{}】", col_name.trim())
    }
}

// ============================================================================
// 二、XML 精准重写（母版清洗 & Markdown 回填）
// ============================================================================

#[derive(Debug, Clone)]
enum CellParagraphSpec {
    Heading(String),
    Body(String),
    Bullet(String),
}

fn rewrite_document_xml_for_sanitize(doc_xml: &str, layout: &DocxTemplateLayout) -> String {
    let table_map: HashMap<usize, &DocxTableLayout> = layout
        .tables
        .iter()
        .map(|t| (t.table_index, t))
        .collect();

    rewrite_top_level_tables(doc_xml, |table_index, tbl_xml| {
        let Some(t_layout) = table_map.get(&table_index) else {
            return tbl_xml.to_string();
        };
        let row_map: HashMap<usize, &DocxRowLayout> =
            t_layout.rows.iter().map(|r| (r.row_index, r)).collect();

        rewrite_table_rows(tbl_xml, |row_index, tr_xml| {
            let Some(r_layout) = row_map.get(&row_index) else {
                return Some(tr_xml.to_string());
            };
            if r_layout.kind == DocxRowKind::DroppedSampleRow {
                return None; // 删除样例多余数据行，仅留 1 行动态模板
            }
            if matches!(r_layout.kind, DocxRowKind::Spacer | DocxRowKind::DynamicHeader) {
                return Some(tr_xml.to_string());
            }

            let cell_map: HashMap<usize, &DocxCellLayout> =
                r_layout.cells.iter().map(|c| (c.cell_index, c)).collect();

            let rewritten = rewrite_row_cells(tr_xml, |cell_index, tc_xml| {
                let Some(c_layout) = cell_map.get(&cell_index) else {
                    return tc_xml.to_string();
                };
                if c_layout.vmerge_continue {
                    return tc_xml.to_string();
                }
                match c_layout.role {
                    DocxCellRole::StaticLabel | DocxCellRole::Spacer => tc_xml.to_string(),
                    DocxCellRole::FieldSlot | DocxCellRole::DynamicCell => {
                        let mut specs = Vec::new();
                        if let Some(prefix) = &c_layout.preserve_prefix {
                            specs.push(CellParagraphSpec::Heading(prefix.clone()));
                        }
                        specs.push(CellParagraphSpec::Body(c_layout.placeholder.clone()));
                        replace_tc_paragraphs(tc_xml, &specs)
                    }
                    DocxCellRole::RichBlockSlot => {
                        let mut specs = Vec::new();
                        if !c_layout.sub_headings.is_empty() {
                            for h in &c_layout.sub_headings {
                                specs.push(CellParagraphSpec::Heading(h.clone()));
                                specs.push(CellParagraphSpec::Body(format!(
                                    "【按实际讨论内容整理{}】",
                                    h
                                )));
                            }
                        } else {
                            specs.push(CellParagraphSpec::Body(c_layout.placeholder.clone()));
                        }
                        replace_tc_paragraphs(tc_xml, &specs)
                    }
                }
            });
            Some(rewritten)
        })
    })
}

fn rewrite_document_xml_with_content(
    doc_xml: &str,
    layout: &DocxTemplateLayout,
    parsed: &ParsedMarkdownDoc,
) -> String {
    let table_map: HashMap<usize, &DocxTableLayout> = layout
        .tables
        .iter()
        .map(|t| (t.table_index, t))
        .collect();

    // 记录已消费的章节与表格索引，用于最后把未匹配的用户新增章节安全兜底并入
    let mut used_sections: HashSet<usize> = HashSet::new();
    let mut used_tables: HashSet<usize> = HashSet::new();

    // 预扫描：找出最后一个 RichBlockSlot 坐标，以便将未匹配的额外章节归入其中
    let mut last_rich_coord: Option<(usize, usize, usize)> = None;
    for t in &layout.tables {
        for r in &t.rows {
            for c in &r.cells {
                if c.role == DocxCellRole::RichBlockSlot && !c.vmerge_continue {
                    last_rich_coord = Some((t.table_index, r.row_index, c.cell_index));
                }
            }
        }
    }

    // 第一遍：先计算每个 RichBlockSlot 与 DynamicGroup 匹配了哪些章节/表格
    let mut rich_slot_contents: HashMap<(usize, usize, usize), Vec<CellParagraphSpec>> = HashMap::new();
    let mut dynamic_row_values: HashMap<(usize, usize), Vec<Vec<String>>> = HashMap::new();

    for t in &layout.tables {
        for grp in &t.dynamic_groups {
            let rows = match_dynamic_table_rows(grp, parsed, &mut used_tables, &mut used_sections);
            dynamic_row_values.insert((t.table_index, grp.template_row_index), rows);
        }
    }

    for t in &layout.tables {
        for r in &t.rows {
            if matches!(
                r.kind,
                DocxRowKind::Spacer
                    | DocxRowKind::DynamicHeader
                    | DocxRowKind::DynamicTemplateRow
                    | DocxRowKind::DroppedSampleRow
            ) {
                continue;
            }
            for c in &r.cells {
                if c.role == DocxCellRole::RichBlockSlot && !c.vmerge_continue {
                    let specs = match_rich_block_content(c, parsed, &mut used_sections);
                    rich_slot_contents.insert((t.table_index, r.row_index, c.cell_index), specs);
                }
            }
        }
    }

    // 收集所有未被消费、且非纯「基本信息」/顶栏文档标题的章节，安全并入最后一个大段内容格
    let mut leftover_specs: Vec<CellParagraphSpec> = Vec::new();
    for (idx, sec) in parsed.sections.iter().enumerate() {
        if used_sections.contains(&idx) {
            continue;
        }
        let norm_h = normalize_slot_key(&sec.heading);
        if norm_h == "基本信息"
            || norm_h == "会议概览"
            || norm_h == "会议信息"
            || norm_h == "基础信息"
            || is_document_title_banner(&sec.heading)
        {
            // 如果基本信息节里除键值对之外还有其他自由段落，仍然保留
            let extra = markdown_lines_to_cell_specs(&sec.body_without_kv);
            if !extra.is_empty() {
                leftover_specs.extend(extra);
            }
            continue;
        }
        let specs = markdown_lines_to_cell_specs(&sec.body);
        if !specs.is_empty() {
            if !sec.heading.trim().is_empty() {
                leftover_specs.push(CellParagraphSpec::Heading(sec.heading.trim().to_string()));
            }
            leftover_specs.extend(specs);
        }
    }

    if !leftover_specs.is_empty() {
        if let Some(coord) = last_rich_coord {
            rich_slot_contents
                .entry(coord)
                .or_default()
                .extend(leftover_specs.drain(..));
        }
    }

    let mut rewritten_doc = rewrite_top_level_tables(doc_xml, |table_index, tbl_xml| {
        let Some(t_layout) = table_map.get(&table_index) else {
            return tbl_xml.to_string();
        };
        let row_map: HashMap<usize, &DocxRowLayout> =
            t_layout.rows.iter().map(|r| (r.row_index, r)).collect();

        rewrite_table_rows(tbl_xml, |row_index, tr_xml| {
            let Some(r_layout) = row_map.get(&row_index) else {
                return Some(tr_xml.to_string());
            };
            if r_layout.kind == DocxRowKind::DroppedSampleRow {
                return None;
            }
            if matches!(r_layout.kind, DocxRowKind::Spacer | DocxRowKind::DynamicHeader) {
                return Some(tr_xml.to_string());
            }

            if r_layout.kind == DocxRowKind::DynamicTemplateRow {
                let data_rows = dynamic_row_values
                    .get(&(table_index, row_index))
                    .cloned()
                    .unwrap_or_default();
                let effective_rows = if data_rows.is_empty() {
                    let cols = r_layout.cells.len();
                    let mut empty_row = vec![String::new(); cols];
                    if cols >= 2 {
                        empty_row[0] = "1".to_string();
                        empty_row[1] = "无".to_string();
                    }
                    vec![empty_row]
                } else {
                    data_rows
                };

                let mut cloned_xml = String::new();
                for row_vals in &effective_rows {
                    let one_tr = rewrite_row_cells(tr_xml, |cell_index, tc_xml| {
                        let val = row_vals.get(cell_index).map(String::as_str).unwrap_or("");
                        let specs = markdown_lines_to_cell_specs(val);
                        replace_tc_paragraphs(tc_xml, &specs)
                    });
                    cloned_xml.push_str(&one_tr);
                }
                return Some(cloned_xml);
            }

            let cell_map: HashMap<usize, &DocxCellLayout> =
                r_layout.cells.iter().map(|c| (c.cell_index, c)).collect();

            let rewritten_tr = rewrite_row_cells(tr_xml, |cell_index, tc_xml| {
                let Some(c_layout) = cell_map.get(&cell_index) else {
                    return tc_xml.to_string();
                };
                if c_layout.vmerge_continue {
                    return tc_xml.to_string();
                }
                match c_layout.role {
                    DocxCellRole::StaticLabel | DocxCellRole::Spacer => tc_xml.to_string(),
                    DocxCellRole::FieldSlot => {
                        let key = c_layout.slot_key.as_deref().unwrap_or("");
                        let val = lookup_field_value(key, parsed).unwrap_or_default();
                        let mut specs = Vec::new();
                        if let Some(prefix) = &c_layout.preserve_prefix {
                            specs.push(CellParagraphSpec::Heading(prefix.clone()));
                        }
                        if !val.trim().is_empty() {
                            specs.extend(markdown_lines_to_cell_specs(&val));
                        }
                        replace_tc_paragraphs(tc_xml, &specs)
                    }
                    DocxCellRole::RichBlockSlot => {
                        let specs = rich_slot_contents
                            .get(&(table_index, row_index, cell_index))
                            .cloned()
                            .unwrap_or_default();
                        replace_tc_paragraphs(tc_xml, &specs)
                    }
                    DocxCellRole::DynamicCell => tc_xml.to_string(),
                }
            });
            Some(rewritten_tr)
        })
    });

    // 若整张母版里没有任何 RichBlockSlot 但存在用户新增章节，安全附加在顶层 <w:sectPr> 或 </w:body> 之前
    if !leftover_specs.is_empty() {
        let extra_xml = render_cell_specs_as_paragraphs(&leftover_specs, "", "");
        if let Some((body_start, body_end)) = find_tag_inner_range(&rewritten_doc, "w:body") {
            let insert_pos = find_top_level_body_sect_pr(&rewritten_doc, body_start, body_end)
                .unwrap_or(body_end);
            rewritten_doc.insert_str(insert_pos, &extra_xml);
        } else if let Some(body_end) = rewritten_doc.rfind("</w:body>") {
            rewritten_doc.insert_str(body_end, &extra_xml);
        }
    }

    rewritten_doc
}

/// 查找 `<w:body>` 末尾顶层 `<w:sectPr>` 的起始字节偏移，避开内嵌在段落 `<w:pPr>` 中的分节符。
fn find_top_level_body_sect_pr(doc_xml: &str, body_start: usize, body_end: usize) -> Option<usize> {
    let body = &doc_xml[body_start..body_end];
    let mut search_end = body.len();
    while let Some(rel) = body[..search_end].rfind("<w:sectPr") {
        let after = rel + "<w:sectPr".len();
        let valid_tag_boundary = body[after..]
            .chars()
            .next()
            .map(|c| matches!(c, '>' | ' ' | '\t' | '\n' | '\r' | '/'))
            .unwrap_or(false);
        if valid_tag_boundary {
            let abs_pos = body_start + rel;
            // 确认前文不在未闭合的 <w:pPr> 内，且闭合后直至 </w:body> 之间不再有其他顶层元素
            let before = &body[..rel];
            let inside_ppr = match (before.rfind("<w:pPr"), before.rfind("</w:pPr>")) {
                (Some(open_ppr), Some(close_ppr)) => open_ppr > close_ppr,
                (Some(_), None) => true,
                _ => false,
            };
            if !inside_ppr {
                if let Some((_, next_pos)) = consume_balanced_tag(doc_xml, abs_pos, "w:sectPr") {
                    if next_pos <= body_end && doc_xml[next_pos..body_end].trim().is_empty() {
                        return Some(abs_pos);
                    }
                }
            }
        }
        search_end = rel;
    }
    None
}

fn rewrite_top_level_tables<F>(doc_xml: &str, mut f: F) -> String
where
    F: FnMut(usize, &str) -> String,
{
    let Some((body_content_start, body_content_end)) = find_tag_inner_range(doc_xml, "w:body")
    else {
        return doc_xml.to_string();
    };
    let body = &doc_xml[body_content_start..body_content_end];

    let mut out_body = String::with_capacity(body.len() + 1024);
    let mut pos = 0usize;
    let mut table_index = 0usize;

    while pos < body.len() {
        let Some(rel_tbl) = find_tag_start(&body[pos..], "w:tbl") else {
            out_body.push_str(&body[pos..]);
            break;
        };
        let abs_tbl = pos + rel_tbl;
        out_body.push_str(&body[pos..abs_tbl]);
        let Some((tbl_xml, next_pos)) = consume_balanced_tag(body, abs_tbl, "w:tbl") else {
            out_body.push_str(&body[abs_tbl..]);
            break;
        };
        out_body.push_str(&f(table_index, tbl_xml));
        table_index += 1;
        pos = next_pos;
    }

    let mut result = String::with_capacity(doc_xml.len() + 1024);
    result.push_str(&doc_xml[..body_content_start]);
    result.push_str(&out_body);
    result.push_str(&doc_xml[body_content_end..]);
    result
}

fn rewrite_table_rows<F>(tbl_xml: &str, mut f: F) -> String
where
    F: FnMut(usize, &str) -> Option<String>,
{
    let mut out = String::with_capacity(tbl_xml.len() + 512);
    let mut pos = 0usize;
    let mut row_index = 0usize;

    while pos < tbl_xml.len() {
        let Some(rel_tr) = find_tag_start(&tbl_xml[pos..], "w:tr") else {
            out.push_str(&tbl_xml[pos..]);
            break;
        };
        let abs_tr = pos + rel_tr;
        out.push_str(&tbl_xml[pos..abs_tr]);
        let Some((tr_xml, next_pos)) = consume_balanced_tag(tbl_xml, abs_tr, "w:tr") else {
            out.push_str(&tbl_xml[abs_tr..]);
            break;
        };
        if let Some(replacement) = f(row_index, tr_xml) {
            out.push_str(&replacement);
        }
        row_index += 1;
        pos = next_pos;
    }
    out
}

fn rewrite_row_cells<F>(tr_xml: &str, mut f: F) -> String
where
    F: FnMut(usize, &str) -> String,
{
    let mut out = String::with_capacity(tr_xml.len() + 256);
    let mut pos = 0usize;
    let mut cell_index = 0usize;

    while pos < tr_xml.len() {
        let Some(rel_tc) = find_tag_start(&tr_xml[pos..], "w:tc") else {
            out.push_str(&tr_xml[pos..]);
            break;
        };
        let abs_tc = pos + rel_tc;
        out.push_str(&tr_xml[pos..abs_tc]);
        let Some((tc_xml, next_pos)) = consume_balanced_tag(tr_xml, abs_tc, "w:tc") else {
            out.push_str(&tr_xml[abs_tc..]);
            break;
        };
        out.push_str(&f(cell_index, tc_xml));
        cell_index += 1;
        pos = next_pos;
    }
    out
}

/// 保留 `<w:tc>` 原本的 `<w:tcPr>`（合并、列宽、底色、边框、内边距）及首段 `<w:pPr>` / `<w:rPr>` 字体样式，
/// 用新的段落内容安全替换单元格正文（OOXML 保证每个 `<w:tc>` 至少保留 1 个 `<w:p>`）。
fn replace_tc_paragraphs(tc_xml: &str, specs: &[CellParagraphSpec]) -> String {
    let tc_pr = find_tag_start(tc_xml, "w:tcPr")
        .and_then(|rel| consume_balanced_tag(tc_xml, rel, "w:tcPr"))
        .map(|(xml, _)| xml)
        .unwrap_or("");

    let (sample_ppr, sample_rpr) = extract_cell_style_seed(tc_xml);
    let paragraphs_xml = if specs.is_empty() {
        format!("<w:p>{}</w:p>", sample_ppr)
    } else {
        render_cell_specs_as_paragraphs(specs, &sample_ppr, &sample_rpr)
    };

    format!("<w:tc>{}{}</w:tc>", tc_pr, paragraphs_xml)
}

fn extract_cell_style_seed(tc_xml: &str) -> (String, String) {
    let mut ppr = String::new();
    let mut rpr = String::new();

    if let Some(rel_p) = find_tag_start(tc_xml, "w:p") {
        if let Some((p_xml, _)) = consume_balanced_tag(tc_xml, rel_p, "w:p") {
            if let Some(rel_ppr) = find_tag_start(p_xml, "w:pPr") {
                if let Some((ppr_xml, _)) = consume_balanced_tag(p_xml, rel_ppr, "w:pPr") {
                    // 保留对齐/行距等段落属性，移除可能指向外部列表编号的 <w:numPr>
                    ppr = strip_tag_block(ppr_xml, "w:numPr");
                }
            }
            if let Some(rel_r) = find_tag_start(p_xml, "w:r") {
                if let Some((r_xml, _)) = consume_balanced_tag(p_xml, rel_r, "w:r") {
                    if let Some(rel_rpr) = find_tag_start(r_xml, "w:rPr") {
                        if let Some((rpr_xml, _)) = consume_balanced_tag(r_xml, rel_rpr, "w:rPr") {
                            rpr = strip_bold_from_rpr(rpr_xml);
                        }
                    }
                }
            }
        }
    }

    (ppr, rpr)
}

fn strip_tag_block(xml: &str, tag: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut pos = 0usize;
    while pos < xml.len() {
        let Some(rel) = find_tag_start(&xml[pos..], tag) else {
            out.push_str(&xml[pos..]);
            break;
        };
        let abs = pos + rel;
        out.push_str(&xml[pos..abs]);
        if let Some((_, next)) = consume_balanced_tag(xml, abs, tag) {
            pos = next;
        } else {
            out.push_str(&xml[abs..]);
            break;
        }
    }
    out
}

fn strip_bold_from_rpr(rpr_xml: &str) -> String {
    let Some((start, end)) = find_tag_inner_range(rpr_xml, "w:rPr") else {
        return String::new();
    };
    let inner = &rpr_xml[start..end];
    let without_b = strip_tag_block(inner, "w:b");
    strip_tag_block(&without_b, "w:bCs")
}

fn render_cell_specs_as_paragraphs(
    specs: &[CellParagraphSpec],
    base_ppr: &str,
    base_rpr_inner: &str,
) -> String {
    let mut out = String::new();
    for spec in specs {
        match spec {
            CellParagraphSpec::Heading(text) => {
                let runs = render_inline_runs_with_seed(text, base_rpr_inner, true);
                out.push_str(&format!("<w:p>{}{}</w:p>", base_ppr, runs));
            }
            CellParagraphSpec::Body(text) => {
                let runs = render_inline_runs_with_seed(text, base_rpr_inner, false);
                out.push_str(&format!("<w:p>{}{}</w:p>", base_ppr, runs));
            }
            CellParagraphSpec::Bullet(text) => {
                let prefixed = format!("• {}", text);
                let runs = render_inline_runs_with_seed(&prefixed, base_rpr_inner, false);
                out.push_str(&format!("<w:p>{}{}</w:p>", base_ppr, runs));
            }
        }
    }
    out
}

fn render_inline_runs_with_seed(text: &str, base_rpr_inner: &str, force_bold: bool) -> String {
    // 极简行内 **粗体** 切分，保留原单元格字体/字号/颜色
    let mut out = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(start) = rest.find("**") {
            let before = &rest[..start];
            if !before.is_empty() {
                out.push_str(&emit_seeded_run(before, base_rpr_inner, force_bold));
            }
            let after_open = &rest[start + 2..];
            if let Some(end) = after_open.find("**") {
                let bold_text = &after_open[..end];
                if !bold_text.is_empty() {
                    out.push_str(&emit_seeded_run(bold_text, base_rpr_inner, true));
                }
                rest = &after_open[end + 2..];
                continue;
            } else {
                out.push_str(&emit_seeded_run(&rest[start..], base_rpr_inner, force_bold));
                break;
            }
        }
        out.push_str(&emit_seeded_run(rest, base_rpr_inner, force_bold));
        break;
    }
    out
}

fn emit_seeded_run(text: &str, base_rpr_inner: &str, bold: bool) -> String {
    let escaped = escape_xml_text(text);
    let mut rpr_inner = base_rpr_inner.to_string();
    if bold {
        rpr_inner.push_str("<w:b/><w:bCs/>");
    }
    if rpr_inner.is_empty() {
        format!("<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>", escaped)
    } else {
        format!(
            "<w:r><w:rPr>{}</w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
            rpr_inner, escaped
        )
    }
}

// ============================================================================
// 三、清爽分段 Markdown 结构化解析与槽位匹配
// ============================================================================

#[derive(Debug, Clone)]
struct ParsedSection {
    heading: String,
    body: String,
    body_without_kv: String,
}

#[derive(Debug, Clone)]
struct ParsedMdTable {
    section_heading: String,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone)]
struct ParsedMarkdownDoc {
    title: String,
    kv_map: HashMap<String, String>,
    sections: Vec<ParsedSection>,
    tables: Vec<ParsedMdTable>,
    todos: Vec<String>,
}

fn strip_summary_markers_only(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace(SUMMARY_START_MARKER, "")
        .replace(SUMMARY_END_MARKER, "")
}

fn parse_structured_markdown(title: &str, md: &str) -> ParsedMarkdownDoc {
    let mut kv_map: HashMap<String, String> = HashMap::new();
    let mut sections: Vec<ParsedSection> = Vec::new();
    let mut tables: Vec<ParsedMdTable> = Vec::new();
    let mut todos: Vec<String> = Vec::new();

    let lines: Vec<&str> = md.lines().collect();
    let mut current_heading = String::new();
    let mut current_lines: Vec<String> = Vec::new();
    let mut current_non_kv_lines: Vec<String> = Vec::new();

    let flush_sec = |heading: &mut String,
                     body_lines: &mut Vec<String>,
                     non_kv_lines: &mut Vec<String>,
                     out: &mut Vec<ParsedSection>| {
        let body = body_lines.join("\n").trim().to_string();
        let body_without_kv = non_kv_lines.join("\n").trim().to_string();
        if !heading.trim().is_empty() || !body.is_empty() {
            out.push(ParsedSection {
                heading: heading.trim().to_string(),
                body,
                body_without_kv,
            });
        }
        heading.clear();
        body_lines.clear();
        non_kv_lines.clear();
    };

    let mut i = 0usize;
    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();

        // 一级/二级标题切分章节
        if trimmed.starts_with("## ") || (trimmed.starts_with("# ") && !trimmed.starts_with("### ")) {
            flush_sec(
                &mut current_heading,
                &mut current_lines,
                &mut current_non_kv_lines,
                &mut sections,
            );
            current_heading = trimmed.trim_start_matches('#').trim().to_string();
            i += 1;
            continue;
        }

        // Markdown 表格块
        if trimmed.starts_with('|')
            && trimmed.ends_with('|')
            && i + 1 < lines.len()
            && is_md_table_separator(lines[i + 1].trim())
        {
            let headers = split_md_table_cells(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_line = lines[i].trim();
                if row_line.starts_with('|') && row_line.ends_with('|') {
                    let cells = split_md_table_cells(row_line);
                    if !cells.iter().all(|c| c.is_empty()) {
                        rows.push(cells);
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            // 判断是否为 2 列或 4 列元信息键值对表格（如 `| **会议名称** | 值 | **主办方** | 值 |`）
            let mut consumed_as_meta_kv = false;
            let clean_cell_key = |raw: &str| -> String {
                raw.trim().trim_matches('*').trim_end_matches([':', '：', ' ']).trim().to_string()
            };
            if headers.len() == 4 && !headers.iter().any(|h| is_dynamic_table_header_keyword(h)) {
                // 检查表头本身是通用「项目|内容|项目|内容」还是直接第一行键值对
                let h0 = clean_cell_key(&headers[0]);
                let h2 = clean_cell_key(&headers[2]);
                let is_generic_meta_hdr = matches!(h0.as_str(), "项目" | "字段" | "信息" | "键" | "属性" | "Field")
                    && matches!(h2.as_str(), "项目" | "字段" | "信息" | "键" | "属性" | "Field");
                let rows_look_like_kv = !rows.is_empty()
                    && rows.iter().all(|r| {
                        r.len() == 4
                            && looks_like_field_label(&clean_cell_key(&r[0]))
                            && looks_like_field_label(&clean_cell_key(&r[2]))
                    });
                if is_generic_meta_hdr || rows_look_like_kv {
                    if !is_generic_meta_hdr && looks_like_field_label(&h0) && looks_like_field_label(&h2) {
                        insert_kv(&mut kv_map, &h0, &headers[1]);
                        insert_kv(&mut kv_map, &h2, &headers[3]);
                    }
                    for r in &rows {
                        if r.len() >= 4 {
                            let k1 = clean_cell_key(&r[0]);
                            let k2 = clean_cell_key(&r[2]);
                            if looks_like_field_label(&k1) {
                                insert_kv(&mut kv_map, &k1, &r[1]);
                            }
                            if looks_like_field_label(&k2) {
                                insert_kv(&mut kv_map, &k2, &r[3]);
                            }
                        }
                    }
                    consumed_as_meta_kv = true;
                }
            } else if headers.len() == 2 && !is_dynamic_table_header_keyword(&headers[0]) {
                let h0 = clean_cell_key(&headers[0]);
                let is_generic = matches!(h0.as_str(), "项目" | "字段" | "信息" | "键" | "属性" | "Field");
                let rows_look_like_kv = !rows.is_empty()
                    && rows.iter().all(|r| r.len() >= 2 && looks_like_field_label(&clean_cell_key(&r[0])));
                if is_generic || rows_look_like_kv {
                    if !is_generic && looks_like_field_label(&h0) {
                        insert_kv(&mut kv_map, &h0, &headers[1]);
                    }
                    for r in &rows {
                        if r.len() >= 2 {
                            let k = clean_cell_key(&r[0]);
                            if looks_like_field_label(&k) {
                                insert_kv(&mut kv_map, &k, &r[1]);
                            }
                        }
                    }
                    consumed_as_meta_kv = true;
                }
            }

            if !consumed_as_meta_kv {
                tables.push(ParsedMdTable {
                    section_heading: current_heading.clone(),
                    headers,
                    rows,
                });
            }
            continue;
        }

        // 复选框待办收集（用于没有显式表格时的兜底）
        if let Some(todo_text) = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("- [x] "))
            .or_else(|| trimmed.strip_prefix("- [X] "))
        {
            let clean = todo_text.trim();
            if !clean.is_empty() {
                todos.push(clean.to_string());
            }
        }

        // 键值对抽取（`- **会议名称**：xxx` 或 `会议名称：xxx`）
        if let Some((k, v)) = extract_markdown_kv(trimmed) {
            insert_kv(&mut kv_map, &k, &v);
            current_lines.push(raw_line.to_string());
            i += 1;
            continue;
        }

        current_lines.push(raw_line.to_string());
        current_non_kv_lines.push(raw_line.to_string());
        i += 1;
    }

    flush_sec(
        &mut current_heading,
        &mut current_lines,
        &mut current_non_kv_lines,
        &mut sections,
    );

    ParsedMarkdownDoc {
        title: title.trim().to_string(),
        kv_map,
        sections,
        tables,
        todos,
    }
}

fn is_md_table_separator(line: &str) -> bool {
    if !line.starts_with('|') || !line.ends_with('|') {
        return false;
    }
    let cells = split_md_table_cells(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
        })
}

fn split_md_table_cells(line: &str) -> Vec<String> {
    split_unescaped_pipes(line)
}

fn extract_markdown_kv(line: &str) -> Option<(String, String)> {
    let mut s = line.trim();
    if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
        s = rest.trim();
    }
    if s.starts_with('[') || s.starts_with('#') || s.starts_with('>') {
        return None;
    }
    // 支持 `**会议名称**：值` 或 `**会议名称：** 值` 或 `会议名称：值`
    let (raw_key, raw_val) = if let Some(rest) = s.strip_prefix("**") {
        let close = rest.find("**")?;
        let key_part = &rest[..close];
        let after = rest[close + 2..].trim();
        if let Some(val) = after.strip_prefix('：').or_else(|| after.strip_prefix(':')) {
            (key_part, val.trim())
        } else if let Some(k_trimmed) = key_part.strip_suffix('：').or_else(|| key_part.strip_suffix(':')) {
            (k_trimmed, after)
        } else {
            return None;
        }
    } else {
        let sep_pos = s.find('：').or_else(|| s.find(':'))?;
        let k = &s[..sep_pos];
        let sep_len = if s[sep_pos..].starts_with('：') { '：'.len_utf8() } else { 1 };
        (k.trim(), s[sep_pos + sep_len..].trim())
    };

    let key = raw_key.trim().trim_matches('*').trim();
    if key.is_empty() || key.chars().count() > 22 {
        return None;
    }
    Some((key.to_string(), raw_val.to_string()))
}

fn insert_kv(map: &mut HashMap<String, String>, key: &str, val: &str) {
    let clean_val = clean_placeholder_if_unfilled(val);
    let norm = normalize_slot_key(key);
    if !norm.is_empty() {
        map.entry(norm).or_insert(clean_val.clone());
    }
    let full_norm = key.trim().to_ascii_lowercase();
    if !full_norm.is_empty() {
        map.entry(full_norm).or_insert(clean_val);
    }
}

fn clean_placeholder_if_unfilled(val: &str) -> String {
    let t = val.trim();
    if t.starts_with('【') && t.ends_with('】') && t.chars().count() <= 30 {
        return String::new();
    }
    t.to_string()
}

fn normalize_slot_key(key: &str) -> String {
    let base = key
        .split('/')
        .next()
        .unwrap_or(key)
        .trim()
        .trim_end_matches([':', '：', ' '])
        .to_ascii_lowercase();
    base.chars()
        .filter(|c| !c.is_whitespace() && *c != '*' && *c != '#')
        .collect()
}

fn lookup_field_value(slot_key: &str, parsed: &ParsedMarkdownDoc) -> Option<String> {
    let candidates = field_key_aliases(slot_key);
    for cand in &candidates {
        if let Some(v) = parsed.kv_map.get(cand) {
            if !v.trim().is_empty() {
                return Some(v.clone());
            }
        }
    }
    // 兼容：有些字段（如 `议题/Topic` 或 `参会人员`）用户在 Markdown 里写成了独立 `## 议题` 章节
    for sec in &parsed.sections {
        let sec_norm = normalize_slot_key(&sec.heading);
        if candidates.iter().any(|c| c == &sec_norm) && !sec.body.trim().is_empty() {
            return Some(sec.body.clone());
        }
    }
    // 若是「会议名称 / 会议主题」且正文未单独列出，回退到笔记标题
    let norm = normalize_slot_key(slot_key);
    if matches!(norm.as_str(), "会议名称" | "会议主题" | "主题" | "文档标题" | "项目名称")
        && !parsed.title.is_empty()
    {
        return Some(parsed.title.clone());
    }
    None
}

fn field_key_aliases(slot_key: &str) -> Vec<String> {
    let norm = normalize_slot_key(slot_key);
    let mut list = vec![norm.clone(), slot_key.trim().to_ascii_lowercase()];
    let extra: &[&str] = match norm.as_str() {
        "会议名称" | "会议主题" | "主题" => &["会议名称", "会议主题", "主题", "标题"],
        "会议时间" | "会议日期" | "日期" | "时间" => &["会议时间", "会议日期", "日期", "时间"],
        "参会人员" | "参与人" | "参会人" | "与会人员" => &["参会人员", "参与人", "参会人", "与会人员", "参与人员"],
        "会议主持" | "主持人" => &["会议主持", "主持人", "主持"],
        "会议记录" | "记录人" => &["会议记录", "记录人", "记录"],
        "会议地点" | "地点" => &["会议地点", "地点"],
        "主办方" | "发起方" => &["主办方", "发起方", "组织方"],
        "议题" => &["议题", "会议议题", "核心议题", "主题"],
        _ => &[],
    };
    for e in extra {
        let s = e.to_string();
        if !list.contains(&s) {
            list.push(s);
        }
    }
    list
}

fn match_rich_block_content(
    cell: &DocxCellLayout,
    parsed: &ParsedMarkdownDoc,
    used_sections: &mut HashSet<usize>,
) -> Vec<CellParagraphSpec> {
    let slot_key = cell.slot_key.as_deref().unwrap_or("主要内容");
    let target_norm = normalize_slot_key(slot_key);

    // 1. 先按章节名精确/模糊匹配
    for (idx, sec) in parsed.sections.iter().enumerate() {
        if used_sections.contains(&idx) {
            continue;
        }
        let sec_norm = normalize_slot_key(&sec.heading);
        let matched = !sec_norm.is_empty()
            && !target_norm.is_empty()
            && (sec_norm == target_norm
                || sec_norm.contains(&target_norm)
                || target_norm.contains(&sec_norm)
                || (target_norm == "主要内容"
                    && matches!(
                        sec_norm.as_str(),
                        "主要内容" | "核心内容" | "会议内容" | "讨论内容" | "主要沟通内容" | "核心结论"
                    )));
        if matched && !sec.body.trim().is_empty() {
            used_sections.insert(idx);
            return markdown_lines_to_cell_specs(&sec.body);
        }
    }

    // 2. 如果该大格已知子小节（如 `主要沟通内容` / `参会方提问及关注点` / `下一步计划`），
    //    而用户在笔记中把它们直接写成了顶级 `## 主要沟通内容` 章节，自动聚合填入同一大格！
    if !cell.sub_headings.is_empty() {
        let mut combined = Vec::new();
        for sub in &cell.sub_headings {
            let sub_norm = normalize_slot_key(sub);
            if sub_norm.is_empty() {
                continue;
            }
            for (idx, sec) in parsed.sections.iter().enumerate() {
                if used_sections.contains(&idx) {
                    continue;
                }
                let sec_norm = normalize_slot_key(&sec.heading);
                if !sec_norm.is_empty()
                    && (sec_norm == sub_norm
                        || sec_norm.contains(&sub_norm)
                        || sub_norm.contains(&sec_norm))
                {
                    used_sections.insert(idx);
                    combined.push(CellParagraphSpec::Heading(sec.heading.clone()));
                    combined.extend(markdown_lines_to_cell_specs(&sec.body));
                }
            }
        }
        if !combined.is_empty() {
            return combined;
        }
    }

    Vec::new()
}

fn match_dynamic_table_rows(
    grp: &DocxDynamicTableGroup,
    parsed: &ParsedMarkdownDoc,
    used_tables: &mut HashSet<usize>,
    used_sections: &mut HashSet<usize>,
) -> Vec<Vec<String>> {
    let target_cols = grp.columns.len();
    let grp_norm = normalize_slot_key(&grp.section_key);

    // 优先找列数相同且表头/所属章节最匹配的 Markdown 表格
    let mut best_idx: Option<usize> = None;
    let mut best_score = 0usize;

    for (idx, tbl) in parsed.tables.iter().enumerate() {
        if used_tables.contains(&idx) || tbl.rows.is_empty() {
            continue;
        }
        let mut score = 1usize;
        if tbl.headers.len() == target_cols {
            score += 4;
        }
        let sec_norm = normalize_slot_key(&tbl.section_heading);
        if !sec_norm.is_empty() && (sec_norm.contains(&grp_norm) || grp_norm.contains(&sec_norm)) {
            score += 5;
        }
        for col in &grp.columns {
            let cn = normalize_slot_key(col);
            if tbl.headers.iter().any(|h| {
                let hn = normalize_slot_key(h);
                !cn.is_empty() && (hn == cn || hn.contains(&cn) || cn.contains(&hn))
            }) {
                score += 2;
            }
        }
        if score > best_score {
            best_score = score;
            best_idx = Some(idx);
        }
    }

    if let Some(tidx) = best_idx {
        used_tables.insert(tidx);
        let tbl = &parsed.tables[tidx];
        // 同时将同名纯表格章节标为已消费，避免重复塞进正文大格
        for (sidx, sec) in parsed.sections.iter().enumerate() {
            if sec.heading == tbl.section_heading && sec.body.trim().is_empty() {
                used_sections.insert(sidx);
            }
        }

        let first_col_is_index = grp
            .columns
            .first()
            .map(|c| {
                let l = c.trim().to_ascii_lowercase();
                l.contains("no") || l.contains("序号") || l.contains("编号") || l == "#"
            })
            .unwrap_or(false);

        return tbl
            .rows
            .iter()
            .enumerate()
            .map(|(row_i, row)| {
                let mut out = vec![String::new(); target_cols];
                if row.len() == target_cols {
                    for (c, val) in row.iter().enumerate() {
                        out[c] = clean_placeholder_if_unfilled(val);
                    }
                } else if first_col_is_index && row.len() + 1 == target_cols {
                    out[0] = (row_i + 1).to_string();
                    for (c, val) in row.iter().enumerate() {
                        out[c + 1] = clean_placeholder_if_unfilled(val);
                    }
                } else {
                    for (c, val) in row.iter().take(target_cols).enumerate() {
                        out[c] = clean_placeholder_if_unfilled(val);
                    }
                }
                if first_col_is_index && out[0].trim().is_empty() {
                    out[0] = (row_i + 1).to_string();
                }
                out
            })
            .filter(|r| r.iter().skip(usize::from(first_col_is_index)).any(|c| !c.trim().is_empty()))
            .collect();
    }

    // 兜底：若正文中没写 Markdown 表格但有 `- [ ]` 行动项待办，自动填充到动态跟进表
    if !parsed.todos.is_empty() && target_cols >= 2 {
        return parsed
            .todos
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let mut row = vec![String::new(); target_cols];
                row[0] = (idx + 1).to_string();
                row[1] = item.clone();
                if target_cols >= 3 {
                    row[2] = "待定".to_string();
                }
                if target_cols >= 4 {
                    row[3] = "待定".to_string();
                }
                row
            })
            .collect();
    }

    Vec::new()
}

fn markdown_lines_to_cell_specs(text: &str) -> Vec<CellParagraphSpec> {
    let mut specs = Vec::new();
    for raw in text.lines() {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("#### ") || t.starts_with("### ") || t.starts_with("## ") || t.starts_with("# ") {
            let h = t.trim_start_matches('#').trim();
            if !h.is_empty() {
                specs.push(CellParagraphSpec::Heading(h.to_string()));
            }
        } else if let Some(item) = t
            .strip_prefix("- [ ] ")
            .or_else(|| t.strip_prefix("- [x] "))
            .or_else(|| t.strip_prefix("- [X] "))
            .or_else(|| t.strip_prefix("- "))
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("• "))
        {
            let clean = item.trim();
            if !clean.is_empty() {
                specs.push(CellParagraphSpec::Bullet(clean.to_string()));
            }
        } else if let Some(quote) = t.strip_prefix("> ") {
            let clean = quote.trim();
            if !clean.is_empty() {
                specs.push(CellParagraphSpec::Body(clean.to_string()));
            }
        } else {
            specs.push(CellParagraphSpec::Body(t.to_string()));
        }
    }
    specs
}

// ============================================================================
// 四、纯 Rust PKZIP 无损读写器（完整保留 Word 内图片、样式、页眉、页脚与关系表）
// ============================================================================

const MAX_ZIP_ENTRIES: usize = 1024;
const MAX_SINGLE_ENTRY_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_UNCOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

fn validate_zip_entry_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(MoteError::Config("ZIP 包含空条目名".to_string()));
    }
    if name.contains('\0') {
        return Err(MoteError::Config(format!("ZIP 条目名包含非法空字符: {:?}", name)));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(MoteError::Config(format!("ZIP 条目名不能以路径分隔符开头: {}", name)));
    }
    if name.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(MoteError::Config(format!("ZIP 条目名包含非法上级目录段: {}", name)));
    }
    Ok(())
}

pub(crate) fn read_zip_entries(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    read_zip_entries_filtered(bytes, |_| true)
}

/// 按需过滤解压 ZIP 部件（复用全部安全限流、路径穿越与重复条目校验，避免读取无关媒体大文件）。
pub(crate) fn read_zip_entries_filtered<F>(
    bytes: &[u8],
    mut include: F,
) -> Result<Vec<(String, Vec<u8>)>>
where
    F: FnMut(&str) -> bool,
{
    if bytes.len() < 22 {
        return Err(MoteError::Config("无效的 .docx 文件（ZIP 体积过小）".to_string()));
    }

    // 从末尾向前查找 End of Central Directory (PK\x05\x06)
    let search_start = bytes.len().saturating_sub(22 + 65535);
    let mut eocd_pos = None;
    for pos in (search_start..=bytes.len() - 22).rev() {
        if bytes[pos..pos + 4] == [0x50, 0x4b, 0x05, 0x06] {
            let comment_len = u16::from_le_bytes([bytes[pos + 20], bytes[pos + 21]]) as usize;
            if pos
                .checked_add(22)
                .and_then(|v| v.checked_add(comment_len))
                == Some(bytes.len())
            {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| {
        MoteError::Config("无法解析 .docx（未找到有效 ZIP 目录尾）".to_string())
    })?;

    let total_entries = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
    if total_entries > MAX_ZIP_ENTRIES {
        return Err(MoteError::Config(format!(
            "无效的 .docx（ZIP 条目数 {} 超过安全上限 {}）",
            total_entries, MAX_ZIP_ENTRIES
        )));
    }
    let cd_size = u32::from_le_bytes([
        bytes[eocd + 12],
        bytes[eocd + 13],
        bytes[eocd + 14],
        bytes[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        bytes[eocd + 16],
        bytes[eocd + 17],
        bytes[eocd + 18],
        bytes[eocd + 19],
    ]) as usize;

    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| MoteError::Config("无效的 .docx（ZIP 中央目录越界）".to_string()))?;

    let mut entries = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::with_capacity(total_entries.min(MAX_ZIP_ENTRIES));
    let mut parsed_entries = 0usize;
    let mut total_uncompressed = 0usize;
    let mut cursor = cd_offset;

    while cursor.checked_add(46).map_or(false, |end| end <= cd_end) {
        if bytes[cursor..cursor + 4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        parsed_entries += 1;
        if parsed_entries > MAX_ZIP_ENTRIES {
            return Err(MoteError::Config(format!(
                "无效的 .docx（ZIP 中央目录条目数超过安全上限 {}）",
                MAX_ZIP_ENTRIES
            )));
        }

        let method = u16::from_le_bytes([bytes[cursor + 10], bytes[cursor + 11]]);
        let comp_size = u32::from_le_bytes([
            bytes[cursor + 20],
            bytes[cursor + 21],
            bytes[cursor + 22],
            bytes[cursor + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[cursor + 30], bytes[cursor + 31]]) as usize;
        let comment_len = u16::from_le_bytes([bytes[cursor + 32], bytes[cursor + 33]]) as usize;
        let local_offset = u32::from_le_bytes([
            bytes[cursor + 42],
            bytes[cursor + 43],
            bytes[cursor + 44],
            bytes[cursor + 45],
        ]) as usize;

        let name_start = cursor
            .checked_add(46)
            .ok_or_else(|| MoteError::Config("ZIP 目录项偏移溢出".to_string()))?;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| MoteError::Config("ZIP 目录项文件名越界".to_string()))?;
        let name = String::from_utf8_lossy(&bytes[name_start..name_end]).into_owned();
        cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| MoteError::Config("ZIP 中央目录项长度越界".to_string()))?;

        validate_zip_entry_name(&name)?;
        if !seen_names.insert(name.clone()) {
            return Err(MoteError::Config(format!("ZIP 存在重复条目名: {}", name)));
        }

        if name.ends_with('/') || !include(&name) {
            continue;
        }

        let local_hdr_end = local_offset
            .checked_add(30)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| MoteError::Config(format!("ZIP 本地文件头越界: {}", name)))?;
        if bytes[local_offset..local_offset + 4] != [0x50, 0x4b, 0x03, 0x04] {
            return Err(MoteError::Config(format!("ZIP 本地文件头损坏: {}", name)));
        }
        let local_name_len =
            u16::from_le_bytes([bytes[local_offset + 26], bytes[local_offset + 27]]) as usize;
        let local_extra_len =
            u16::from_le_bytes([bytes[local_offset + 28], bytes[local_offset + 29]]) as usize;
        let data_start = local_hdr_end
            .checked_add(local_name_len)
            .and_then(|v| v.checked_add(local_extra_len))
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| MoteError::Config(format!("ZIP 本地数据起始偏移越界: {}", name)))?;
        let data_end = data_start
            .checked_add(comp_size)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| MoteError::Config(format!("ZIP 数据区越界: {}", name)))?;
        let raw_slice = &bytes[data_start..data_end];
        let payload = match method {
            0 => {
                if raw_slice.len() > MAX_SINGLE_ENTRY_BYTES {
                    return Err(MoteError::Config(format!(
                        ".docx 部件 {} 体积超过单条目上限（{} 字节）",
                        name, MAX_SINGLE_ENTRY_BYTES
                    )));
                }
                total_uncompressed = total_uncompressed
                    .checked_add(raw_slice.len())
                    .filter(|&sum| sum <= MAX_TOTAL_UNCOMPRESSED_BYTES)
                    .ok_or_else(|| {
                        MoteError::Config(format!(
                            ".docx 解压总体积超过安全上限（{} 字节）",
                            MAX_TOTAL_UNCOMPRESSED_BYTES
                        ))
                    })?;
                raw_slice.to_vec()
            }
            8 => {
                let mut decoder =
                    DeflateDecoder::new(raw_slice).take(MAX_SINGLE_ENTRY_BYTES as u64 + 1);
                let mut out = Vec::new();
                decoder
                    .read_to_end(&mut out)
                    .map_err(|e| MoteError::Config(format!("解压 .docx 部件 {} 失败: {}", name, e)))?;
                if out.len() > MAX_SINGLE_ENTRY_BYTES {
                    return Err(MoteError::Config(format!(
                        ".docx 部件 {} 解压体积超过单条目上限（{} 字节）",
                        name, MAX_SINGLE_ENTRY_BYTES
                    )));
                }
                total_uncompressed = total_uncompressed
                    .checked_add(out.len())
                    .filter(|&sum| sum <= MAX_TOTAL_UNCOMPRESSED_BYTES)
                    .ok_or_else(|| {
                        MoteError::Config(format!(
                            ".docx 解压总体积超过安全上限（{} 字节）",
                            MAX_TOTAL_UNCOMPRESSED_BYTES
                        ))
                    })?;
                out
            }
            other => {
                return Err(MoteError::Config(format!(
                    "不支持的 .docx ZIP 压缩方式 {}（部件 {}）",
                    other, name
                )));
            }
        };
        entries.push((name, payload));
    }

    Ok(entries)
}

pub(crate) fn write_zip_entries(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut archive = Vec::new();
    let mut central_dir = Vec::new();
    let dos_time: u16 = (12 << 11) | (0 << 5);
    let dos_date: u16 = ((2026 - 1980) << 9) | (12 << 5) | 19;

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let uncompressed_size = data.len() as u32;
        let local_header_offset = archive.len() as u32;

        // 文本/XML 部件使用 Deflate 压缩减小体积；图片等已压缩媒体直接 Stored（Cow 借用免克隆）
        let should_deflate = data.len() > 128
            && (name.ends_with(".xml") || name.ends_with(".rels") || name.ends_with(".txt"));
        let (method, payload_bytes): (u16, Cow<'_, [u8]>) = if should_deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            if enc.write_all(data).is_ok() {
                if let Ok(compressed) = enc.finish() {
                    if compressed.len() < data.len() {
                        (8, Cow::Owned(compressed))
                    } else {
                        (0, Cow::Borrowed(data.as_slice()))
                    }
                } else {
                    (0, Cow::Borrowed(data.as_slice()))
                }
            } else {
                (0, Cow::Borrowed(data.as_slice()))
            }
        } else {
            (0, Cow::Borrowed(data.as_slice()))
        };
        let compressed_size = payload_bytes.len() as u32;

        // Local File Header
        archive.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        archive.extend_from_slice(&20u16.to_le_bytes());
        archive.extend_from_slice(&0x0800u16.to_le_bytes());
        archive.extend_from_slice(&method.to_le_bytes());
        archive.extend_from_slice(&dos_time.to_le_bytes());
        archive.extend_from_slice(&dos_date.to_le_bytes());
        archive.extend_from_slice(&crc.to_le_bytes());
        archive.extend_from_slice(&compressed_size.to_le_bytes());
        archive.extend_from_slice(&uncompressed_size.to_le_bytes());
        archive.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive.extend_from_slice(name_bytes);
        archive.extend_from_slice(&payload_bytes);

        // Central Directory Header
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&0x0800u16.to_le_bytes());
        central_dir.extend_from_slice(&method.to_le_bytes());
        central_dir.extend_from_slice(&dos_time.to_le_bytes());
        central_dir.extend_from_slice(&dos_date.to_le_bytes());
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&compressed_size.to_le_bytes());
        central_dir.extend_from_slice(&uncompressed_size.to_le_bytes());
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u32.to_le_bytes());
        central_dir.extend_from_slice(&local_header_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = archive.len() as u32;
    let cd_size = central_dir.len() as u32;
    let entry_count = entries.len() as u16;
    archive.extend_from_slice(&central_dir);

    // EOCD
    archive.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&entry_count.to_le_bytes());
    archive.extend_from_slice(&entry_count.to_le_bytes());
    archive.extend_from_slice(&cd_size.to_le_bytes());
    archive.extend_from_slice(&cd_offset.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_realistic_corporate_meeting_docx() -> Vec<u8> {
        let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
</Types>"#;

        let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

        let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;

        let header_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:drawing><w:inline/></w:drawing></w:r><w:r><w:t>星辰科技 · 客户交流会议纪要</w:t></w:r></w:p>
</w:hdr>"#;

        let footer_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>内部保密 · 仅供参会双方参考</w:t></w:r></w:p>
</w:ftr>"#;

        let document_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblBorders>
          <w:top w:val="double" w:sz="12" w:color="000000"/>
          <w:left w:val="double" w:sz="12" w:color="000000"/>
          <w:bottom w:val="double" w:sz="12" w:color="000000"/>
          <w:right w:val="double" w:sz="12" w:color="000000"/>
        </w:tblBorders>
      </w:tblPr>
      <w:tblGrid>
        <w:gridCol w:w="1200"/>
        <w:gridCol w:w="3800"/>
        <w:gridCol w:w="1800"/>
        <w:gridCol w:w="2400"/>
      </w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:gridSpan w:val="4"/><w:shd w:val="clear" w:fill="D9E2F3"/></w:tcPr>
          <w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>会议纪要/Meeting Minutes</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>会议名称</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>北科生物AI交流会议</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>主办方</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>北科生物</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>会议时间</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>2025-03-20 14:00~16:00</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>会议地点</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>深圳南山</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>参会人员</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:gridSpan w:val="3"/></w:tcPr><w:p><w:r><w:t>北科：郭丽君、张诗昆；我方：范家顺</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr><w:gridSpan w:val="4"/></w:tcPr>
          <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>议题/Topic</w:t></w:r></w:p>
          <w:p><w:r><w:t>围绕 AI 洞察与知识库能力进行深度交流</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr><w:gridSpan w:val="4"/><w:shd w:val="clear" w:fill="D9E2F3"/></w:tcPr>
          <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>主要内容/Contents</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr><w:gridSpan w:val="4"/></w:tcPr>
          <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>主要沟通内容</w:t></w:r></w:p>
          <w:p><w:r><w:t>介绍了 AI 洞察、企业知识库与大模型批量数据处理场景的核心方案与演示效果。</w:t></w:r></w:p>
          <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>参会方提问及关注点</w:t></w:r></w:p>
          <w:p><w:r><w:t>郭丽君提问 AI 洞察录音是否支持方言，张诗昆关注医疗检测报告上传解读的准确率。</w:t></w:r></w:p>
          <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>下一步计划</w:t></w:r></w:p>
          <w:p><w:r><w:t>开放体验环境给北科对应用户，并组织开展为期两周的 AI 场景体验与统一答疑。</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:gridSpan w:val="4"/></w:tcPr><w:p/></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:shd w:val="clear" w:fill="D9E2F3"/></w:tcPr><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>#No</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:shd w:val="clear" w:fill="D9E2F3"/></w:tcPr><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>后续跟进/Follow Up</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:shd w:val="clear" w:fill="D9E2F3"/></w:tcPr><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>负责人/Owner</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:shd w:val="clear" w:fill="D9E2F3"/></w:tcPr><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>计划完成日期/Scheduled Time</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>1</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>与产研沟通 AI 体验环境和对外开放问题</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>范家顺</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>2025-03-21</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>收集北科参与体验人员名单和角色</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>范家顺</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>2025-03-21</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>3</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>开通体验环境账号</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>范家顺</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>待定</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rId1"/>
      <w:footerReference w:type="default" r:id="rId2"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

        let fake_logo_png = b"\x89PNG\r\n\x1a\nFAKE_COMPANY_LOGO".to_vec();

        write_zip_entries(&[
            ("[Content_Types].xml".to_string(), content_types.as_bytes().to_vec()),
            ("_rels/.rels".to_string(), root_rels.as_bytes().to_vec()),
            ("word/_rels/document.xml.rels".to_string(), doc_rels.as_bytes().to_vec()),
            ("word/header1.xml".to_string(), header_xml.as_bytes().to_vec()),
            ("word/footer1.xml".to_string(), footer_xml.as_bytes().to_vec()),
            ("word/media/image1.png".to_string(), fake_logo_png),
            ("word/document.xml".to_string(), document_xml.as_bytes().to_vec()),
        ])
    }

    #[test]
    fn corporate_table_master_sanitize_and_dynamic_refill_preserves_original_format() {
        let raw_docx = build_realistic_corporate_meeting_docx();

        // 1. 解析原 Word 表格结构
        let layout = analyze_docx_template_bytes(&raw_docx).expect("analyze docx");
        assert!(layout.has_tables);
        assert!(layout.has_header_media);
        assert_eq!(layout.header_text.as_deref(), Some("星辰科技 · 客户交流会议纪要"));
        assert_eq!(layout.footer_text.as_deref(), Some("内部保密 · 仅供参会双方参考"));
        assert_eq!(layout.tables.len(), 1);
        let tbl = &layout.tables[0];
        assert!(tbl.has_double_border);
        assert_eq!(tbl.col_count, 4);
        assert_eq!(tbl.dynamic_groups.len(), 1);
        assert_eq!(tbl.dynamic_groups[0].drop_row_indices.len(), 2); // 剔除第 2、3 行样例数据

        // 确认生成出的清爽分段 Markdown 骨架与槽位对齐且保留原文档代入感（不含任何脏人名/客户名）
        let md_skeleton = build_markdown_structure_from_docx_layout(&layout);
        assert!(md_skeleton.contains("# 会议纪要/Meeting Minutes"));
        assert!(md_skeleton.contains("| **会议名称** |"));
        assert!(md_skeleton.contains("**参会人员**"));
        assert!(md_skeleton.contains("## 主要内容/Contents"));
        assert!(!md_skeleton.contains("郭丽君"));
        assert!(!md_skeleton.contains("北科"));
        assert!(md_skeleton.contains("| #No | 后续跟进/Follow Up | 负责人/Owner | 计划完成日期/Scheduled Time |"));

        // 2. 清洗母版：所有旧客户信息彻底清空，样式与 Logo 图片 100% 保留，且索引紧缩无漂移
        let (master, compacted_layout) =
            sanitize_docx_master_bytes(&raw_docx, &layout).expect("sanitize master");
        assert!(compacted_layout.tables[0].dynamic_groups[0]
            .drop_row_indices
            .is_empty());
        let master_entries = read_zip_entries(&master).unwrap();
        assert!(master_entries.iter().any(|(n, _)| n == "word/media/image1.png"));
        let master_doc = String::from_utf8_lossy(
            &master_entries.iter().find(|(n, _)| n == "word/document.xml").unwrap().1,
        )
        .into_owned();
        assert!(!master_doc.contains("北科生物"));
        assert!(!master_doc.contains("范家顺"));
        assert!(!master_doc.contains("郭丽君"));
        assert!(!master_doc.contains("张诗昆"));
        assert!(master_doc.contains("w:val=\"double\""));
        assert!(master_doc.contains("w:fill=\"D9E2F3\""));

        // 3. 用保留原文档代入感的 Markdown（含 4 列元信息表 + 清爽分段 + 5 行动态跟进表）回填新会议
        let new_note_md = concat!(
            "# 会议纪要/Meeting Minutes\n\n",
            "| 项目 | 内容 | 项目 | 内容 |\n",
            "| --- | --- | --- | --- |\n",
            "| **会议名称** | 华大基因 AI 私有化方案同步会 | **主办方** | 华大基因 |\n",
            "| **会议时间** | 2026-12-20 | **会议地点** | 线上腾讯会议 |\n\n",
            "- **参会人员**：王总、李工、我\n",
            "- **议题/Topic**：讨论私有化知识库与录音质检落地路径\n\n",
            "## 主要内容/Contents\n",
            "### 主要沟通内容\n",
            "- 确认首期采用 **单机私有化部署** 方案\n\n",
            "### 客户方提问及关注点\n",
            "- **王总**：关注内网离线语音识别的延迟与准确率\n\n",
            "### 下一步计划\n",
            "- 下周二提供离线演示包\n\n",
            "## 后续跟进/Follow Up\n",
            "| #No | 后续跟进/Follow Up | 负责人/Owner | 计划完成日期/Scheduled Time |\n",
            "| --- | --- | --- | --- |\n",
            "| 1 | 准备离线安装包与部署文档 | 张三 | 2026-12-22 |\n",
            "| 2 | 整理内网测试环境清单 | 李工 | 2026-12-23 |\n",
            "| 3 | 安排安全部门合规审查 | 王总 | 2026-12-25 |\n",
            "| 4 | 确认二期报价范围 | 张三 | 2026-12-28 |\n",
            "| 5 | 敲定正式上线排期 | 双方 | 待定 |\n"
        );

        let filled_docx = fill_docx_template_from_markdown(
            &master,
            &compacted_layout,
            "华大基因 AI 私有化方案同步会",
            new_note_md,
        )
        .expect("fill master");

        let filled_entries = read_zip_entries(&filled_docx).unwrap();
        assert!(filled_entries.iter().any(|(n, _)| n == "word/media/image1.png"));
        assert!(filled_entries.iter().any(|(n, _)| n == "word/header1.xml"));
        assert!(filled_entries.iter().any(|(n, _)| n == "word/footer1.xml"));
        let filled_doc = String::from_utf8_lossy(
            &filled_entries.iter().find(|(n, _)| n == "word/document.xml").unwrap().1,
        )
        .into_owned();
        let filled_hdr = String::from_utf8_lossy(
            &filled_entries.iter().find(|(n, _)| n == "word/header1.xml").unwrap().1,
        )
        .into_owned();

        // 原表格双线框、浅蓝表头、合并单元格完整保留
        assert!(filled_doc.contains("w:val=\"double\""));
        assert!(filled_doc.contains("w:fill=\"D9E2F3\""));
        assert!(filled_doc.contains("<w:gridSpan w:val=\"4\"/>"));
        assert!(filled_doc.contains("<w:gridSpan w:val=\"3\"/>"));
        // 新内容精准落位，旧内容零残留
        assert!(filled_doc.contains("华大基因 AI 私有化方案同步会"));
        assert!(filled_doc.contains("单机私有化部署"));
        assert!(filled_doc.contains("准备离线安装包与部署文档"));
        assert!(filled_doc.contains("敲定正式上线排期"));
        assert!(!filled_doc.contains("北科生物"));
        assert!(!filled_doc.contains("【填写"));
        // 页眉旧标题被动态替换为当前会议名称，且 Logo drawing 完整保留
        assert!(filled_hdr.contains("华大基因 AI 私有化方案同步会"));
        assert!(!filled_hdr.contains("北科生物"));
        assert!(filled_hdr.contains("<w:drawing>"));

        // 验证兼容历史未清洗页眉的旧母版：直接传入原始 raw_docx 也能正确替换页眉且保留 Logo
        let legacy_filled = fill_docx_template_from_markdown(
            &raw_docx,
            &layout,
            "新项目技术摸底会",
            new_note_md,
        )
        .expect("fill legacy master");
        let legacy_entries = read_zip_entries(&legacy_filled).unwrap();
        let legacy_hdr = String::from_utf8_lossy(
            &legacy_entries.iter().find(|(n, _)| n == "word/header1.xml").unwrap().1,
        )
        .into_owned();
        assert!(legacy_hdr.contains("华大基因 AI 私有化方案同步会"));
        assert!(!legacy_hdr.contains("北科生物"));
        assert!(legacy_hdr.contains("<w:drawing>"));

        // 验证 macOS unzip -t 完整性
        #[cfg(target_os = "macos")]
        {
            let dir = tempfile::tempdir().unwrap();
            let out_path = dir.path().join("filled-corporate.docx");
            std::fs::write(&out_path, &filled_docx).unwrap();
            let status = std::process::Command::new("/usr/bin/unzip")
                .args(["-t", "-q"])
                .arg(&out_path)
                .status()
                .unwrap();
            assert!(status.success(), "filled docx failed unzip -t");
        }
    }

    #[test]
    fn strip_bold_from_rpr_handles_attributed_non_self_closing_and_preserves_bdr() {
        let rpr = concat!(
            r#"<w:rPr w:rsidR="00AB12">"#,
            r#"<w:rFonts w:ascii="Calibri"/>"#,
            r#"<w:b w:val="1"></w:b>"#,
            r#"<w:b/>"#,
            r#"<w:bCs w:val="true"></w:bCs>"#,
            r#"<w:bCs/>"#,
            r#"<w:bdr w:val="single" w:sz="4"/>"#,
            r#"<w:sz w:val="22"/>"#,
            r#"</w:rPr>"#
        );
        let stripped = strip_bold_from_rpr(rpr);
        assert!(!stripped.contains("<w:b>"));
        assert!(!stripped.contains("<w:b "));
        assert!(!stripped.contains("</w:b>"));
        assert!(!stripped.contains("<w:b/>"));
        assert!(!stripped.contains("w:bCs"));
        assert!(stripped.contains(r#"<w:rFonts w:ascii="Calibri"/>"#));
        assert!(stripped.contains(r#"<w:bdr w:val="single" w:sz="4"/>"#));
        assert!(stripped.contains(r#"<w:sz w:val="22"/>"#));
    }

    #[test]
    fn read_zip_entries_rejects_zip_bomb_and_unsafe_paths_and_duplicates() {
        // 1. Deflate 单条目超 32 MiB 炸弹被限流拦截
        let bomb_bytes = vec![0u8; MAX_SINGLE_ENTRY_BYTES + 4096];
        let zip_bomb = write_zip_entries(&[("word/document.xml".to_string(), bomb_bytes)]);
        let err = read_zip_entries(&zip_bomb).expect_err("single entry > 32MiB must fail");
        assert!(err.to_string().contains("单条目上限"));

        // 2. 总解压体积超 64 MiB（3 x 24 MiB）被累计上限拦截
        let chunk = vec![b'X'; 24 * 1024 * 1024];
        let zip_total = write_zip_entries(&[
            ("a.bin".to_string(), chunk.clone()),
            ("b.bin".to_string(), chunk.clone()),
            ("c.bin".to_string(), chunk),
        ]);
        let err = read_zip_entries(&zip_total).expect_err("total > 64MiB must fail");
        assert!(err.to_string().contains("总体积超过安全上限"));

        // 3. 拒绝非法路径与重复条目名
        for bad_name in [
            "/etc/passwd",
            "word/../secret.xml",
            "word/doc\0.xml",
        ] {
            let bad_zip = write_zip_entries(&[(bad_name.to_string(), b"hi".to_vec())]);
            assert!(
                read_zip_entries(&bad_zip).is_err(),
                "must reject unsafe entry name: {:?}",
                bad_name
            );
        }

        let dup_zip = write_zip_entries(&[
            ("word/document.xml".to_string(), b"a".to_vec()),
            ("word/document.xml".to_string(), b"b".to_vec()),
        ]);
        let dup_err = read_zip_entries(&dup_zip).expect_err("duplicate entries must fail");
        assert!(dup_err.to_string().contains("重复条目名"));

        // 4. 超过 MAX_ZIP_ENTRIES 被拦截
        let many_entries: Vec<(String, Vec<u8>)> = (0..=MAX_ZIP_ENTRIES)
            .map(|i| (format!("f_{}.txt", i), b"x".to_vec()))
            .collect();
        let many_zip = write_zip_entries(&many_entries);
        let many_err = read_zip_entries(&many_zip).expect_err("> 1024 entries must fail");
        assert!(many_err.to_string().contains("条目数"));
    }

    #[test]
    fn attributed_body_tag_sanitizes_and_refills_and_empty_preface_does_not_steal_rich_slot() {
        // 把真实母版中的 <w:body> 改成带属性的 <w:body w:rsidR="0099AA">
        let raw = build_realistic_corporate_meeting_docx();
        let mut entries = read_zip_entries(&raw).unwrap();
        for (name, data) in &mut entries {
            if name == "word/document.xml" {
                let s = String::from_utf8_lossy(data)
                    .replace("<w:body>", r#"<w:body w:rsidR="0099AA">"#);
                *data = s.into_bytes();
            }
        }
        let attr_docx = write_zip_entries(&entries);

        let layout = analyze_docx_template_bytes(&attr_docx).unwrap();
        assert!(layout.has_tables);
        let (master, compacted) = sanitize_docx_master_bytes(&attr_docx, &layout).unwrap();
        let master_entries = read_zip_entries(&master).unwrap();
        let master_doc = String::from_utf8_lossy(
            &master_entries
                .iter()
                .find(|(n, _)| n == "word/document.xml")
                .unwrap()
                .1,
        )
        .into_owned();
        assert!(!master_doc.contains("北科生物"), "privacy leak when <w:body ...> has attrs");
        assert!(!master_doc.contains("郭丽君"));

        // 正文最前面带无标题前言，且跟进表含转义 `\|`
        let md_with_preface = concat!(
            "这是一段没有标题的引言前言，不应抢占主要内容大格。\n\n",
            "## 主要内容/Contents\n",
            "- 真正的核心讨论结论\n\n",
            "## 后续跟进/Follow Up\n",
            "| #No | 后续跟进/Follow Up | 负责人/Owner | 计划完成日期/Scheduled Time |\n",
            "| --- | --- | --- | --- |\n",
            "| 1 | 方案 A \\| B 二选一 | 李四 | 2026-12-30 |\n"
        );
        let filled = fill_docx_template_from_markdown(
            &master,
            &compacted,
            "属性Body与前言回归测试",
            md_with_preface,
        )
        .unwrap();
        let filled_entries = read_zip_entries(&filled).unwrap();
        let filled_doc = String::from_utf8_lossy(
            &filled_entries
                .iter()
                .find(|(n, _)| n == "word/document.xml")
                .unwrap()
                .1,
        )
        .into_owned();

        assert!(filled_doc.contains("真正的核心讨论结论"));
        assert!(filled_doc.contains("方案 A | B 二选一"));
        assert!(filled_doc.contains("李四"));
        assert!(filled_doc.contains("2026-12-30"));
    }

    #[test]
    fn find_top_level_body_sect_pr_ignores_paragraph_ppr_sect_pr() {
        let doc = concat!(
            r#"<w:document><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:r><w:t>第一页</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let (b_start, b_end) = find_tag_inner_range(doc, "w:body").unwrap();
        let pos = find_top_level_body_sect_pr(doc, b_start, b_end).unwrap();
        assert!(doc[pos..].starts_with(r#"<w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:body>"#));

        // 若无顶层 sectPr，仅有段落内嵌 <w:pPr><w:sectPr>，应返回 None（回退到 </w:body> 前）
        let doc_no_top = concat!(
            r#"<w:document><w:body>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:r><w:t>第一页</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let (b2_start, b2_end) = find_tag_inner_range(doc_no_top, "w:body").unwrap();
        assert!(find_top_level_body_sect_pr(doc_no_top, b2_start, b2_end).is_none());
    }
}
