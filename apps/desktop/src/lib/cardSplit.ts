const SUMMARY_START_MARKER = "<!-- mote:summary:start -->";
const SUMMARY_END_MARKER = "<!-- mote:summary:end -->";

/**
 * 清理拆分后可能残留的孤立纪要起止标记，避免只剩半截 HTML 注释影响后续换模板重生成纪要。
 */
function sanitizeSummaryMarkers(segment: string): string {
  const hasStart = segment.includes(SUMMARY_START_MARKER);
  const hasEnd = segment.includes(SUMMARY_END_MARKER);
  if (hasStart && hasEnd) {
    return segment.trim();
  }
  return segment
    .replaceAll(SUMMARY_START_MARKER, "")
    .replaceAll(SUMMARY_END_MARKER, "")
    .trim();
}

export type SplitCardBodyResult =
  | { ok: true; first: string; second: string }
  | { ok: false; reason: string };

/**
 * 将卡片正文智能拆分为前后两段：
 * 1. 优先按显式 `---` 分隔线拆分；
 * 2. 否则按空行段落拆分（自动过滤仅包含纪要注释标记的空段落，并优先在靠近中点的 Markdown 标题处切分，让会议纪要按章节断开）；
 * 3. 若无空行但有多行（如会议要点列表/连续逐字稿），按行中点拆分；
 * 4. 拆分后自动清理孤立的 `<!-- mote:summary:start/end -->` 标记，确保两张新卡都干净可继续编辑或重生成纪要。
 */
export function splitCardBody(rawBody: string): SplitCardBodyResult {
  const normalized = rawBody.replace(/\r\n/g, "\n").trim();
  if (!normalized) {
    return { ok: false, reason: "当前卡片正文为空，请先输入内容或生成纪要后再拆分" };
  }

  let rawFirst = "";
  let rawSecond = "";

  // 1. 优先按显式 `---` 分隔线拆分
  const hrMatch = normalized.match(/\n\s*---+\s*\n/);
  if (hrMatch && hrMatch.index !== undefined) {
    rawFirst = normalized.slice(0, hrMatch.index).trimEnd();
    rawSecond = normalized.slice(hrMatch.index + hrMatch[0].length).trimStart();
  } else {
    // 2. 去掉只含纪要注释的纯标记段落后按空行段落拆分
    const strippedForBlockSplit = normalized
      .replaceAll(SUMMARY_START_MARKER, "")
      .replaceAll(SUMMARY_END_MARKER, "")
      .trim();

    const blocks = strippedForBlockSplit
      .split(/\n{2,}/)
      .map((p) => p.trim())
      .filter(Boolean);

    if (blocks.length >= 2) {
      // 优先选择靠近中点的 Markdown 标题段落作为切分点（会议纪要通常按 `## 章节` 组织）
      const defaultMid = Math.ceil(blocks.length / 2);
      let splitIdx = defaultMid;
      let bestDist = Number.POSITIVE_INFINITY;
      for (let i = 1; i < blocks.length; i++) {
        if (/^#{1,3}\s+/.test(blocks[i])) {
          const dist = Math.abs(i - defaultMid);
          if (dist < bestDist) {
            bestDist = dist;
            splitIdx = i;
          }
        }
      }
      rawFirst = blocks.slice(0, splitIdx).join("\n\n");
      rawSecond = blocks.slice(splitIdx).join("\n\n");
    } else {
      // 3. 无空行时，若包含多行内容则按行中点拆分
      const lines = strippedForBlockSplit
        .split("\n")
        .map((l) => l.trimEnd())
        .filter((l) => l.trim().length > 0);
      if (lines.length < 2) {
        return {
          ok: false,
          reason: "至少需要两行内容，或插入空行 / --- 分隔线，才可拆分为两张独立卡片",
        };
      }
      const midLine = Math.ceil(lines.length / 2);
      rawFirst = lines.slice(0, midLine).join("\n");
      rawSecond = lines.slice(midLine).join("\n");
    }
  }

  const first = sanitizeSummaryMarkers(rawFirst);
  const second = sanitizeSummaryMarkers(rawSecond);
  if (!first || !second) {
    return {
      ok: false,
      reason: "拆分后的前后两段都不能为空，请调整内容或 --- 分隔线位置",
    };
  }

  return { ok: true, first, second };
}
