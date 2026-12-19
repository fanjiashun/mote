/**
 * 单一 Markdown 文件双区无损拆分与合并工具：
 * - 利用 `<!-- mote:summary:start --> ... <!-- mote:summary:end -->` 边界，
 *   在不拆分磁盘文件、不破坏搜索与历史笔记的前提下，无损隔离「我的手记」与「AI 生成文档」。
 */

export const SUMMARY_START_MARKER = "<!-- mote:summary:start -->";
export const SUMMARY_END_MARKER = "<!-- mote:summary:end -->";

export type DocxExportScope = "generated" | "notes" | "all";

export interface ParsedNoteSections {
  /** 正文中是否存在成对的 AI 生成文档区块 */
  hasGenerated: boolean;
  /** AI 生成文档正文（不含起止注释标记） */
  generatedDoc: string;
  /** 用户手记正文（去除 AI 生成文档区块后的其余内容） */
  handNotes: string;
  /** AI 生成文档是否有非空实质内容 */
  hasGeneratedContent: boolean;
  /** 用户手记是否有非空实质内容 */
  hasHandNotes: boolean;
  /** 是否同时拥有实质性的 AI 文档与手记 */
  hasBoth: boolean;
}

interface FenceState {
  char: "`" | "~";
  len: number;
}

function updateFenceState(
  line: string,
  fence: FenceState | null,
): FenceState | null {
  if (fence === null) {
    const m = line.match(/^[ ]{0,3}(`{3,}|~{3,})(.*)$/);
    if (!m) return null;
    const ch = m[1][0] as "`" | "~";
    const rest = m[2];
    if (ch === "`" && rest.includes("`")) return null;
    return { char: ch, len: m[1].length };
  }
  const m = line.match(/^[ ]{0,3}(`{3,}|~{3,})[ \t]*$/);
  if (m && m[1][0] === fence.char && m[1].length >= fence.len) {
    return null;
  }
  return fence;
}

function isStandaloneSummaryMarker(line: string): boolean {
  const trimmed = line.trim();
  return trimmed === SUMMARY_START_MARKER || trimmed === SUMMARY_END_MARKER;
}

/**
 * 清理非 fenced code block 内部、独占一行的残留 summary 标记，
 * 避免用户手记中的残留标记在下一次解析时误将手记划为 AI 文档。
 */
function stripStandaloneSummaryMarkers(text: string): string {
  const normalized = (text ?? "").replace(/\r\n/g, "\n");
  if (
    !normalized.includes(SUMMARY_START_MARKER) &&
    !normalized.includes(SUMMARY_END_MARKER)
  ) {
    return normalized;
  }
  const lines = normalized.split("\n");
  const out: string[] = [];
  let fence: FenceState | null = null;
  for (const line of lines) {
    const nextFence = updateFenceState(line, fence);
    if (fence !== null || nextFence !== fence) {
      fence = nextFence;
      out.push(line);
      continue;
    }
    if (isStandaloneSummaryMarker(line)) {
      continue;
    }
    out.push(line);
  }
  return out.join("\n");
}

function collapseEdgeBlankLines(text: string): string {
  const trimmed = text.replace(/^\n+/, "").replace(/\n+$/, "");
  return trimmed.trim().length === 0 ? "" : trimmed;
}

/**
 * 将笔记完整 Markdown 正文无损拆分为「AI 生成文档」与「我的手记」两部分。
 * 采用代码块感知的行级扫描，跳过 fenced code block（``` / ~~~）内部内容，
 * 仅识别代码块外独占一行的成对起止标记。
 */
export function parseNoteSections(body: string): ParsedNoteSections {
  const normalized = (body ?? "").replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");

  let fence: FenceState | null = null;
  let startLineIdx = -1;
  let endLineIdx = -1;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const nextFence = updateFenceState(line, fence);
    if (fence !== null || nextFence !== fence) {
      fence = nextFence;
      continue;
    }
    const trimmed = line.trim();
    if (startLineIdx === -1) {
      if (trimmed === SUMMARY_START_MARKER) {
        startLineIdx = i;
      }
    } else if (trimmed === SUMMARY_END_MARKER) {
      endLineIdx = i;
      break;
    }
  }

  if (startLineIdx === -1 || endLineIdx === -1) {
    // 无起止标记或仅有孤立起始标记：保守退化为整篇手记，绝不丢字
    const handNotes = normalized;
    return {
      hasGenerated: false,
      generatedDoc: "",
      handNotes,
      hasGeneratedContent: false,
      hasHandNotes: handNotes.trim().length > 0,
      hasBoth: false,
    };
  }

  const generatedDoc = lines.slice(startLineIdx + 1, endLineIdx).join("\n");
  const before = lines.slice(0, startLineIdx).join("\n").replace(/\n+$/, "");
  const after = lines
    .slice(endLineIdx + 1)
    .join("\n")
    .replace(/^\n+/, "");

  let handNotes: string;
  if (before.trim() && after.trim()) {
    handNotes = `${before}\n\n${after}`;
  } else if (before.trim()) {
    handNotes = collapseEdgeBlankLines(before);
  } else {
    handNotes = collapseEdgeBlankLines(after);
  }

  const hasGeneratedContent = generatedDoc.trim().length > 0;
  const hasHandNotes = handNotes.trim().length > 0;

  return {
    hasGenerated: true,
    generatedDoc,
    handNotes,
    hasGeneratedContent,
    hasHandNotes,
    hasBoth: hasGeneratedContent && hasHandNotes,
  };
}

/**
 * 将「我的手记」与「AI 生成文档」无损合并为单一 Markdown 正文：
 * - `generatedDoc === null`：仅保留手记，清理手记中非代码块内独占一行的残留 summary 标记；
 * - `generatedDoc !== null`：用起止标记包裹 AI 文档置于顶部，下方完整保留经边界防护的手记。
 */
export function composeNoteBody(
  handNotes: string,
  generatedDoc: string | null,
): string {
  const safeHand = stripStandaloneSummaryMarkers(handNotes ?? "");
  if (generatedDoc === null) {
    return safeHand;
  }

  const cleanGenerated = stripStandaloneSummaryMarkers(generatedDoc)
    .replace(/^\n/, "")
    .replace(/\n$/, "");

  const wrapped = `${SUMMARY_START_MARKER}\n${cleanGenerated}\n${SUMMARY_END_MARKER}`;
  if (safeHand.trim().length === 0) {
    return `${wrapped}\n`;
  }
  const cleanHand = safeHand.replace(/^\n+/, "");
  return `${wrapped}\n\n${cleanHand}`;
}

/**
 * 删除 AI 生成文档区块，仅保留用户手记。
 */
export function removeGeneratedSection(body: string): string {
  const parsed = parseNoteSections(body);
  return stripStandaloneSummaryMarkers(parsed.handNotes);
}

/**
 * 删除用户手记部分，仅保留 AI 生成文档区块。
 */
export function removeHandNotesSection(body: string): string {
  const parsed = parseNoteSections(body);
  if (!parsed.hasGenerated) {
    return "";
  }
  return composeNoteBody("", parsed.generatedDoc);
}

/**
 * 按指定导出作用域构建传给后端导出 Word（.docx）的正文内容：
 * - `"generated"`：仅导出 AI 生成文档（无手记混入）
 * - `"notes"`：仅导出我的手记（且后端绝不触发自动学习）
 * - `"all"`：若两者均有，用分隔线 + 手记标题优雅拼接，并保留 summary 标记供后端学习器精准抽离 AI 区块、docx 渲染器自动剥离标记
 */
export function buildExportDocxBody(
  body: string,
  scope: DocxExportScope,
  handNotesHeading: string,
): { exportBody: string; resolvedScope: DocxExportScope } {
  const parsed = parseNoteSections(body);
  const safeHandNotes = stripStandaloneSummaryMarkers(parsed.handNotes);
  const safeGeneratedDoc = stripStandaloneSummaryMarkers(parsed.generatedDoc);

  if (scope === "generated") {
    return {
      exportBody: safeGeneratedDoc,
      resolvedScope: "generated",
    };
  }

  if (scope === "notes") {
    return {
      exportBody: safeHandNotes,
      resolvedScope: "notes",
    };
  }

  // scope === "all"
  if (parsed.hasBoth) {
    const wrappedGenerated = `${SUMMARY_START_MARKER}\n${safeGeneratedDoc.trim()}\n${SUMMARY_END_MARKER}`;
    return {
      exportBody: `${wrappedGenerated}\n\n---\n\n## ${handNotesHeading}\n\n${safeHandNotes.trim()}\n`,
      resolvedScope: "all",
    };
  }
  if (parsed.hasGeneratedContent) {
    return {
      exportBody: safeGeneratedDoc,
      resolvedScope: "generated",
    };
  }
  return {
    exportBody: safeHandNotes,
    resolvedScope: "notes",
  };
}
