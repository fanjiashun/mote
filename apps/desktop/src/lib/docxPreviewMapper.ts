import type {
  DocxCellLayout,
  DocxDynamicTableGroup,
  DocxTemplateLayout,
} from "@/types/mote";

interface ParsedSection {
  heading: string;
  normHeading: string;
  body: string;
  bodyWithoutKv: string;
}

interface ParsedMdTable {
  sectionHeading: string;
  normHeading: string;
  headers: string[];
  normHeaders: string[];
  rows: string[][];
}

interface ParsedMarkdownDoc {
  kvMap: Map<string, string>;
  sections: ParsedSection[];
  tables: ParsedMdTable[];
}

export interface MappedDocxPreviewData {
  /** key: `${tableIndex}:${rowIndex}:${cellIndex}` -> value text (null 表示骨架未匹配到该字段) */
  fieldValues: Map<string, string | null>;
  /** key: `${tableIndex}:${rowIndex}:${cellIndex}` -> markdown body to render inside rich cell */
  richBlocks: Map<string, string>;
  /** key: `${tableIndex}:${templateRowIndex}` -> dynamic rows aligned to columns */
  dynamicRows: Map<string, string[][]>;
  /** 用户在编辑骨架后未匹配到原 Word 表格的字段清单（温和提醒用） */
  unmatchedFieldKeys: string[];
}

const DYNAMIC_HEADER_KWS = [
  "#no",
  "no.",
  "序号",
  "编号",
  "后续跟进",
  "follow up",
  "行动项",
  "待办",
  "负责人",
  "owner",
  "责任人",
  "计划完成",
  "scheduled",
  "截止日期",
  "deadline",
  "交付物",
  "里程碑",
  "风险",
  "状态",
  "status",
  "优先级",
  "备注",
];

const GENERIC_META_HEADERS = new Set([
  "项目",
  "字段",
  "信息",
  "键",
  "属性",
  "field",
]);

function normalizeSlotKey(key: string): string {
  const base = (key.split("/")[0] ?? key)
    .trim()
    .replace(/[:：\s]+$/g, "")
    .toLowerCase();
  return base.replace(/[\s*#]/g, "");
}

function isDynamicHeaderKeyword(text: string): boolean {
  const lower = text.trim().toLowerCase();
  return (
    DYNAMIC_HEADER_KWS.some((k) => lower.includes(k)) ||
    lower === "no" ||
    lower === "#"
  );
}

function isDocumentTitleBanner(text: string): boolean {
  const lower = text.trim().toLowerCase();
  return (
    lower.includes("会议纪要") ||
    lower.includes("meeting minutes") ||
    lower.includes("报告")
  );
}

function looksLikeFieldLabel(s: string): boolean {
  const t = s.trim();
  if (!t || t.length > 20) return false;
  if (/[。；，]$/.test(t)) return false;
  if (/^[\d\-/: ]+$/.test(t)) return false;
  return true;
}

function cleanCellKey(raw: string): string {
  return raw
    .trim()
    .replace(/^\*+|\*+$/g, "")
    .replace(/[:：\s]+$/g, "")
    .trim();
}

function splitMdTableCells(line: string): string[] {
  let s = line.trim();
  if (s.startsWith("|")) s = s.slice(1);
  if (s.endsWith("|")) {
    let bs = 0;
    for (let k = s.length - 2; k >= 0 && s[k] === "\\"; k--) bs++;
    if (bs % 2 === 0) {
      s = s.slice(0, -1);
    }
  }
  const cells: string[] = [];
  let cur = "";
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (ch === "\\" && i + 1 < s.length && s[i + 1] === "|") {
      cur += "|";
      i += 1;
    } else if (ch === "|") {
      cells.push(cur.trim());
      cur = "";
    } else {
      cur += ch;
    }
  }
  cells.push(cur.trim());
  return cells;
}

function isMdTableSeparator(line: string): boolean {
  const t = line.trim();
  if (!t.startsWith("|") || !t.endsWith("|")) return false;
  const cells = splitMdTableCells(t);
  return (
    cells.length > 0 &&
    cells.every((c) => c.trim().length > 0 && /^[-:\s]+$/.test(c.trim()))
  );
}

function extractMarkdownKv(line: string): [string, string] | null {
  let s = line.trim();
  if (s.startsWith("- ") || s.startsWith("* ")) {
    s = s.slice(2).trim();
  }
  if (!s || s.startsWith("[") || s.startsWith("#") || s.startsWith(">")) {
    return null;
  }

  let rawKey = "";
  let rawVal = "";
  if (s.startsWith("**")) {
    const close = s.indexOf("**", 2);
    if (close < 0) return null;
    const keyPart = s.slice(2, close);
    const after = s.slice(close + 2).trim();
    if (after.startsWith("：") || after.startsWith(":")) {
      rawKey = keyPart;
      rawVal = after.slice(1).trim();
    } else if (keyPart.endsWith("：") || keyPart.endsWith(":")) {
      rawKey = keyPart.slice(0, -1);
      rawVal = after;
    } else {
      return null;
    }
  } else {
    if (/^\d{1,2}:\d{2}/.test(s)) return null;
    const zhIdx = s.indexOf("：");
    const enIdx = s.indexOf(":");
    const sepIdx =
      zhIdx >= 0 && enIdx >= 0
        ? Math.min(zhIdx, enIdx)
        : zhIdx >= 0
          ? zhIdx
          : enIdx;
    if (sepIdx < 0) return null;
    if (s[sepIdx] === ":" && s.slice(sepIdx, sepIdx + 3) === "://") {
      return null;
    }
    rawKey = s.slice(0, sepIdx).trim();
    rawVal = s.slice(sepIdx + 1).trim();
  }

  const key = rawKey.replace(/^\*+|\*+$/g, "").trim();
  if (!key || key.length > 22) return null;
  return [key, rawVal];
}

function insertKv(map: Map<string, string>, key: string, val: string) {
  const trimmedVal = val.trim();
  const norm = normalizeSlotKey(key);
  if (norm && !map.has(norm)) {
    map.set(norm, trimmedVal);
  }
  const fullNorm = key.trim().toLowerCase();
  if (fullNorm && !map.has(fullNorm)) {
    map.set(fullNorm, trimmedVal);
  }
}

function fieldKeyAliases(slotKey: string): string[] {
  const norm = normalizeSlotKey(slotKey);
  const list = [norm, slotKey.trim().toLowerCase()];
  const aliasMap: Record<string, string[]> = {
    会议名称: ["会议名称", "会议主题", "主题", "标题"],
    会议主题: ["会议名称", "会议主题", "主题", "标题"],
    主题: ["会议名称", "会议主题", "主题", "标题"],
    会议时间: ["会议时间", "会议日期", "日期", "时间"],
    会议日期: ["会议时间", "会议日期", "日期", "时间"],
    日期: ["会议时间", "会议日期", "日期", "时间"],
    参会人员: ["参会人员", "参与人", "参会人", "与会人员", "参与人员"],
    参与人: ["参会人员", "参与人", "参会人", "与会人员", "参与人员"],
    会议主持: ["会议主持", "主持人", "主持"],
    主持人: ["会议主持", "主持人", "主持"],
    会议记录: ["会议记录", "记录人", "记录"],
    记录人: ["会议记录", "记录人", "记录"],
    会议地点: ["会议地点", "地点"],
    主办方: ["主办方", "发起方", "组织方"],
    议题: ["议题", "会议议题", "核心议题", "主题"],
  };
  for (const extra of aliasMap[norm] ?? []) {
    if (!list.includes(extra)) list.push(extra);
  }
  return list;
}

function parseStructuredMarkdown(md: string): ParsedMarkdownDoc {
  const kvMap = new Map<string, string>();
  const sections: ParsedSection[] = [];
  const tables: ParsedMdTable[] = [];

  const lines = md.replace(/\r\n/g, "\n").split("\n");
  let currentHeading = "";
  let currentLines: string[] = [];
  let currentNonKvLines: string[] = [];

  const flushSection = () => {
    const body = currentLines.join("\n").trim();
    const bodyWithoutKv = currentNonKvLines.join("\n").trim();
    const trimmedHeading = currentHeading.trim();
    if (trimmedHeading || body) {
      sections.push({
        heading: trimmedHeading,
        normHeading: normalizeSlotKey(trimmedHeading),
        body,
        bodyWithoutKv,
      });
    }
    currentHeading = "";
    currentLines = [];
    currentNonKvLines = [];
  };

  let fence: { char: "`" | "~"; len: number } | null = null;
  let i = 0;
  while (i < lines.length) {
    const rawLine = lines[i];
    const trimmed = rawLine.trim();

    if (fence === null) {
      const openMatch = rawLine.match(/^[ ]{0,3}(`{3,}|~{3,})(.*)$/);
      if (openMatch) {
        const ch = openMatch[1][0] as "`" | "~";
        if (!(ch === "`" && openMatch[2].includes("`"))) {
          fence = { char: ch, len: openMatch[1].length };
          currentLines.push(rawLine);
          currentNonKvLines.push(rawLine);
          i += 1;
          continue;
        }
      }
    } else {
      const closeMatch = rawLine.match(/^[ ]{0,3}(`{3,}|~{3,})[ \t]*$/);
      if (
        closeMatch &&
        closeMatch[1][0] === fence.char &&
        closeMatch[1].length >= fence.len
      ) {
        fence = null;
      }
      currentLines.push(rawLine);
      currentNonKvLines.push(rawLine);
      i += 1;
      continue;
    }

    if (
      trimmed.startsWith("## ") ||
      (trimmed.startsWith("# ") && !trimmed.startsWith("### "))
    ) {
      flushSection();
      currentHeading = trimmed.replace(/^#+/, "").trim();
      i += 1;
      continue;
    }

    if (
      trimmed.startsWith("|") &&
      trimmed.endsWith("|") &&
      i + 1 < lines.length &&
      isMdTableSeparator(lines[i + 1])
    ) {
      const headers = splitMdTableCells(trimmed);
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length) {
        const rowLine = lines[i].trim();
        if (rowLine.startsWith("|") && rowLine.endsWith("|")) {
          const cells = splitMdTableCells(rowLine);
          if (!cells.every((c) => !c)) rows.push(cells);
          i += 1;
        } else {
          break;
        }
      }

      let consumedAsMeta = false;
      if (
        headers.length === 4 &&
        !headers.some((h) => isDynamicHeaderKeyword(h))
      ) {
        const h0 = cleanCellKey(headers[0]);
        const h2 = cleanCellKey(headers[2]);
        const isGeneric =
          GENERIC_META_HEADERS.has(h0.toLowerCase()) &&
          GENERIC_META_HEADERS.has(h2.toLowerCase());
        const rowsLookKv =
          rows.length > 0 &&
          rows.every(
            (r) =>
              r.length === 4 &&
              looksLikeFieldLabel(cleanCellKey(r[0])) &&
              looksLikeFieldLabel(cleanCellKey(r[2])),
          );
        if (isGeneric || rowsLookKv) {
          if (
            !isGeneric &&
            looksLikeFieldLabel(h0) &&
            looksLikeFieldLabel(h2)
          ) {
            insertKv(kvMap, h0, headers[1]);
            insertKv(kvMap, h2, headers[3]);
          }
          for (const r of rows) {
            if (r.length >= 4) {
              const k1 = cleanCellKey(r[0]);
              const k2 = cleanCellKey(r[2]);
              if (looksLikeFieldLabel(k1)) insertKv(kvMap, k1, r[1]);
              if (looksLikeFieldLabel(k2)) insertKv(kvMap, k2, r[3]);
            }
          }
          consumedAsMeta = true;
        }
      } else if (
        headers.length === 2 &&
        !isDynamicHeaderKeyword(headers[0])
      ) {
        const h0 = cleanCellKey(headers[0]);
        const isGeneric = GENERIC_META_HEADERS.has(h0.toLowerCase());
        const rowsLookKv =
          rows.length > 0 &&
          rows.every(
            (r) => r.length >= 2 && looksLikeFieldLabel(cleanCellKey(r[0])),
          );
        if (isGeneric || rowsLookKv) {
          if (!isGeneric && looksLikeFieldLabel(h0)) {
            insertKv(kvMap, h0, headers[1]);
          }
          for (const r of rows) {
            if (r.length >= 2) {
              const k = cleanCellKey(r[0]);
              if (looksLikeFieldLabel(k)) insertKv(kvMap, k, r[1]);
            }
          }
          consumedAsMeta = true;
        }
      }

      if (!consumedAsMeta) {
        tables.push({
          sectionHeading: currentHeading,
          normHeading: normalizeSlotKey(currentHeading),
          headers,
          normHeaders: headers.map((h) => normalizeSlotKey(h)),
          rows,
        });
      }
      continue;
    }

    const kv = extractMarkdownKv(trimmed);
    if (kv) {
      insertKv(kvMap, kv[0], kv[1]);
      currentLines.push(rawLine);
      i += 1;
      continue;
    }

    currentLines.push(rawLine);
    currentNonKvLines.push(rawLine);
    i += 1;
  }

  flushSection();
  return { kvMap, sections, tables };
}

function lookupFieldValue(
  slotKey: string,
  parsed: ParsedMarkdownDoc,
): string | null {
  const aliases = fieldKeyAliases(slotKey);
  for (const cand of aliases) {
    const val = parsed.kvMap.get(cand);
    if (val !== undefined && val.trim().length > 0) {
      return val;
    }
  }
  for (const sec of parsed.sections) {
    if (aliases.includes(sec.normHeading) && sec.body.trim().length > 0) {
      return sec.body;
    }
  }
  return null;
}

function matchDynamicRows(
  grp: DocxDynamicTableGroup,
  parsed: ParsedMarkdownDoc,
  usedTables: Set<number>,
  usedSections: Set<number>,
): string[][] {
  const targetCols = grp.columns.length;
  const grpNorm = normalizeSlotKey(grp.section_key);
  const normGrpCols = grp.columns
    .map((col) => normalizeSlotKey(col))
    .filter(Boolean);
  let bestIdx: number | null = null;
  let bestScore = 0;

  parsed.tables.forEach((tbl, idx) => {
    if (usedTables.has(idx) || tbl.rows.length === 0) return;
    let score = 1;
    if (tbl.headers.length === targetCols) score += 4;
    const secNorm = tbl.normHeading;
    if (
      secNorm &&
      grpNorm &&
      (secNorm.includes(grpNorm) || grpNorm.includes(secNorm))
    ) {
      score += 5;
    }
    for (const cn of normGrpCols) {
      if (
        tbl.normHeaders.some(
          (hn) => hn && (hn === cn || hn.includes(cn) || cn.includes(hn)),
        )
      ) {
        score += 2;
      }
    }
    if (score > bestScore) {
      bestScore = score;
      bestIdx = idx;
    }
  });

  if (bestIdx === null) return [];
  usedTables.add(bestIdx);
  const tbl = parsed.tables[bestIdx];
  parsed.sections.forEach((sec, sidx) => {
    if (sec.heading === tbl.sectionHeading && !sec.body.trim()) {
      usedSections.add(sidx);
    }
  });

  const firstColIsIndex = Boolean(
    grp.columns[0] &&
      /(^#$|no|序号|编号)/i.test(grp.columns[0].trim()),
  );

  return tbl.rows.map((row, rowIdx) => {
    const out = new Array<string>(targetCols).fill("");
    if (row.length === targetCols) {
      row.forEach((v, c) => {
        out[c] = v;
      });
    } else if (firstColIsIndex && row.length + 1 === targetCols) {
      out[0] = String(rowIdx + 1);
      row.forEach((v, c) => {
        out[c + 1] = v;
      });
    } else {
      row.slice(0, targetCols).forEach((v, c) => {
        out[c] = v;
      });
    }
    if (firstColIsIndex && !out[0].trim()) {
      out[0] = String(rowIdx + 1);
    }
    return out;
  });
}

function matchRichBlock(
  cell: DocxCellLayout,
  parsed: ParsedMarkdownDoc,
  usedSections: Set<number>,
): string {
  const slotKey = cell.slot_key || "主要内容";
  const targetNorm = normalizeSlotKey(slotKey);
  for (let idx = 0; idx < parsed.sections.length; idx++) {
    if (usedSections.has(idx)) continue;
    const sec = parsed.sections[idx];
    const secNorm = sec.normHeading;
    const matched =
      secNorm === targetNorm ||
      (secNorm && targetNorm && (secNorm.includes(targetNorm) || targetNorm.includes(secNorm))) ||
      (targetNorm === "主要内容" &&
        ["主要内容", "核心内容", "会议内容", "讨论内容", "主要沟通内容", "核心结论"].includes(
          secNorm,
        ));
    if (matched && sec.body.trim()) {
      usedSections.add(idx);
      return sec.body;
    }
  }
  return "";
}

/**
 * 将唯一事实源 `output_structure`（Markdown）实时映射回原 Word 表格布局的每个槽位，
 * 保证「Word 原表样式预览」「笔记分段预览」与最终导出 Word 100% 同源一致、实时联动。
 */
export function mapMarkdownToDocxLayout(
  layout: DocxTemplateLayout,
  markdownBody: string,
): MappedDocxPreviewData {
  const parsed = parseStructuredMarkdown(markdownBody);
  const fieldValues = new Map<string, string | null>();
  const richBlocks = new Map<string, string>();
  const dynamicRows = new Map<string, string[][]>();
  const unmatchedFieldKeys: string[] = [];

  const usedSections = new Set<number>();
  const usedTables = new Set<number>();

  let lastRichCoord: string | null = null;

  for (const table of layout.tables) {
    for (const grp of table.dynamic_groups) {
      const rows = matchDynamicRows(grp, parsed, usedTables, usedSections);
      dynamicRows.set(`${table.table_index}:${grp.template_row_index}`, rows);
    }

    for (const row of table.rows) {
      if (
        row.kind === "spacer" ||
        row.kind === "dynamic_header" ||
        row.kind === "dynamic_template_row" ||
        row.kind === "dropped_sample_row"
      ) {
        continue;
      }

      for (const cell of row.cells) {
        if (cell.vmerge_continue) continue;
        const coord = `${table.table_index}:${row.row_index}:${cell.cell_index}`;
        if (cell.role === "field_slot") {
          const key = cell.slot_key || "";
          const val = key ? lookupFieldValue(key, parsed) : null;
          fieldValues.set(coord, val);
          if (val === null && key && !unmatchedFieldKeys.includes(key)) {
            unmatchedFieldKeys.push(key);
          }
        } else if (cell.role === "rich_block_slot") {
          lastRichCoord = coord;
          const matched = matchRichBlock(cell, parsed, usedSections);
          richBlocks.set(coord, matched);
        }
      }
    }
  }

  // 将用户在骨架里新增/改名的额外章节同样合并到最后一个大段内容格，和后端导出兜底 100% 一致
  const leftoverParts: string[] = [];
  parsed.sections.forEach((sec, idx) => {
    if (usedSections.has(idx)) return;
    const normH = sec.normHeading;
    if (
      normH === "基本信息" ||
      normH === "会议概览" ||
      normH === "会议信息" ||
      normH === "基础信息" ||
      isDocumentTitleBanner(sec.heading)
    ) {
      if (sec.bodyWithoutKv.trim()) {
        leftoverParts.push(sec.bodyWithoutKv.trim());
      }
      return;
    }
    if (sec.body.trim()) {
      leftoverParts.push(
        sec.heading.trim()
          ? `### ${sec.heading.trim()}\n${sec.body.trim()}`
          : sec.body.trim(),
      );
    }
  });

  if (leftoverParts.length > 0 && lastRichCoord) {
    const existing = richBlocks.get(lastRichCoord) || "";
    richBlocks.set(
      lastRichCoord,
      [existing, ...leftoverParts].filter(Boolean).join("\n\n"),
    );
  }

  return {
    fieldValues,
    richBlocks,
    dynamicRows,
    unmatchedFieldKeys,
  };
}
