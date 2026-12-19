/**
 * 轻量高性能行级 + 行内词/字级 Diff 工具（仅在用户打开修改记录抽屉时按需即时计算）：
 * - 行级采用 Myers O((N+M)D) 算法（编辑距离上限 MAX_EDIT_DISTANCE），大文档小改动可毫秒级完成；
 * - 超过编辑距离上限时安全降级为整块比对并跳过行内 DP；
 * - 行内 Diff 配备单块行数上限与全局 DP 单元格预算护栏，彻底杜绝大文档主线程冻结或 OOM。
 */

export interface InlineDiffSegment {
  kind: "equal" | "add" | "remove";
  text: string;
}

export interface LineDiffItem {
  kind: "equal" | "add" | "remove";
  text: string;
  oldLineNo: number | null;
  newLineNo: number | null;
  /** 配对修改行时的行内细粒度高亮片段 */
  inline?: InlineDiffSegment[];
}

const MAX_EDIT_DISTANCE = 400;
const MAX_INLINE_CHARS = 500;
const MAX_INLINE_BLOCK_LINES = 60;
const MAX_INLINE_DP_CELLS = 2_000_000;

interface InlineBudget {
  remaining: number;
}

function stripSummaryMarkersForDisplay(raw: string): string {
  return (raw ?? "")
    .replace(/\r\n/g, "\n")
    .replace(/^<!--\s*mote:summary:(?:start|end)\s*-->\n?/gm, "");
}

function computeInlineDiff(
  oldText: string,
  newText: string,
  budget: InlineBudget,
): {
  oldSegs: InlineDiffSegment[];
  newSegs: InlineDiffSegment[];
} | null {
  const a = Array.from(oldText);
  const b = Array.from(newText);

  // 先剥离公共前后缀，大幅缩减矩阵规模
  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) {
    prefix++;
  }
  let suffix = 0;
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) {
    suffix++;
  }

  const aMid = a.slice(prefix, a.length - suffix);
  const bMid = b.slice(prefix, b.length - suffix);
  const prefixStr = a.slice(0, prefix).join("");
  const suffixStr = suffix > 0 ? a.slice(a.length - suffix).join("") : "";

  if (aMid.length === 0 && bMid.length === 0) {
    return {
      oldSegs: [{ kind: "equal", text: oldText }],
      newSegs: [{ kind: "equal", text: newText }],
    };
  }

  if (aMid.length > MAX_INLINE_CHARS || bMid.length > MAX_INLINE_CHARS) {
    const oldSegs: InlineDiffSegment[] = [];
    const newSegs: InlineDiffSegment[] = [];
    if (prefixStr) {
      oldSegs.push({ kind: "equal", text: prefixStr });
      newSegs.push({ kind: "equal", text: prefixStr });
    }
    if (aMid.length > 0) oldSegs.push({ kind: "remove", text: aMid.join("") });
    if (bMid.length > 0) newSegs.push({ kind: "add", text: bMid.join("") });
    if (suffixStr) {
      oldSegs.push({ kind: "equal", text: suffixStr });
      newSegs.push({ kind: "equal", text: suffixStr });
    }
    return { oldSegs, newSegs };
  }

  const m = aMid.length;
  const n = bMid.length;
  const cells = (m + 1) * (n + 1);
  if (cells > budget.remaining) {
    budget.remaining = 0;
    return null;
  }
  budget.remaining -= cells;

  const dp = new Uint16Array(cells);
  const width = n + 1;

  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      if (aMid[i] === bMid[j]) {
        dp[i * width + j] = dp[(i + 1) * width + (j + 1)] + 1;
      } else {
        const down = dp[(i + 1) * width + j];
        const right = dp[i * width + (j + 1)];
        dp[i * width + j] = down >= right ? down : right;
      }
    }
  }

  const oldSegs: InlineDiffSegment[] = [];
  const newSegs: InlineDiffSegment[] = [];
  const pushSeg = (
    arr: InlineDiffSegment[],
    kind: InlineDiffSegment["kind"],
    ch: string,
  ) => {
    const last = arr[arr.length - 1];
    if (last && last.kind === kind) last.text += ch;
    else arr.push({ kind, text: ch });
  };

  if (prefixStr) {
    oldSegs.push({ kind: "equal", text: prefixStr });
    newSegs.push({ kind: "equal", text: prefixStr });
  }

  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (aMid[i] === bMid[j]) {
      pushSeg(oldSegs, "equal", aMid[i]);
      pushSeg(newSegs, "equal", bMid[j]);
      i++;
      j++;
    } else if (dp[(i + 1) * width + j] >= dp[i * width + (j + 1)]) {
      pushSeg(oldSegs, "remove", aMid[i]);
      i++;
    } else {
      pushSeg(newSegs, "add", bMid[j]);
      j++;
    }
  }
  while (i < m) {
    pushSeg(oldSegs, "remove", aMid[i++]);
  }
  while (j < n) {
    pushSeg(newSegs, "add", bMid[j++]);
  }

  if (suffixStr) {
    pushSeg(oldSegs, "equal", suffixStr);
    pushSeg(newSegs, "equal", suffixStr);
  }

  return { oldSegs, newSegs };
}

interface MyersEdit {
  kind: "equal" | "add" | "remove";
  oldIdx?: number;
  newIdx?: number;
}

/**
 * Myers O((N+M)D) 行级差分算法；超过 MAX_EDIT_DISTANCE 时返回 null 触发安全降级。
 */
function runMyersLineDiff(aMid: string[], bMid: string[]): MyersEdit[] | null {
  const m = aMid.length;
  const n = bMid.length;
  if (Math.abs(m - n) > MAX_EDIT_DISTANCE) {
    return null;
  }

  const maxD = Math.min(MAX_EDIT_DISTANCE, m + n);
  const offset = maxD;
  const v = new Int32Array(2 * maxD + 1);
  const trace: Int32Array[] = [];
  let foundD = -1;

  for (let d = 0; d <= maxD; d++) {
    trace.push(v.slice());
    for (let k = -d; k <= d; k += 2) {
      let x: number;
      if (d === 0) {
        x = 0;
      } else if (
        k === -d ||
        (k !== d && v[offset + k - 1] < v[offset + k + 1])
      ) {
        x = v[offset + k + 1];
      } else {
        x = v[offset + k - 1] + 1;
      }
      let y = x - k;
      while (x < m && y < n && aMid[x] === bMid[y]) {
        x++;
        y++;
      }
      v[offset + k] = x;
      if (x >= m && y >= n) {
        foundD = d;
        break;
      }
    }
    if (foundD !== -1) break;
  }

  if (foundD === -1) {
    return null;
  }

  const edits: MyersEdit[] = [];
  let x = m;
  let y = n;

  for (let d = foundD; d > 0; d--) {
    const prevV = trace[d];
    const k = x - y;
    let prevK: number;
    if (
      k === -d ||
      (k !== d && prevV[offset + k - 1] < prevV[offset + k + 1])
    ) {
      prevK = k + 1;
    } else {
      prevK = k - 1;
    }
    const prevX = prevV[offset + prevK];
    const prevY = prevX - prevK;

    while (x > prevX && y > prevY) {
      edits.push({ kind: "equal", oldIdx: x - 1, newIdx: y - 1 });
      x--;
      y--;
    }

    if (x === prevX) {
      edits.push({ kind: "add", newIdx: y - 1 });
    } else {
      edits.push({ kind: "remove", oldIdx: x - 1 });
    }
    x = prevX;
    y = prevY;
  }

  while (x > 0 && y > 0) {
    edits.push({ kind: "equal", oldIdx: x - 1, newIdx: y - 1 });
    x--;
    y--;
  }

  edits.reverse();
  return edits;
}

export function computeLineDiff(beforeRaw: string, afterRaw: string): LineDiffItem[] {
  const beforeClean = stripSummaryMarkersForDisplay(beforeRaw);
  const afterClean = stripSummaryMarkersForDisplay(afterRaw);

  if (beforeClean === afterClean) {
    if (!beforeClean) return [];
    return beforeClean.split("\n").map((text, idx) => ({
      kind: "equal",
      text,
      oldLineNo: idx + 1,
      newLineNo: idx + 1,
    }));
  }

  const a = beforeClean === "" ? [] : beforeClean.split("\n");
  const b = afterClean === "" ? [] : afterClean.split("\n");

  // 剥离公共首尾行
  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) {
    prefix++;
  }
  let suffix = 0;
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) {
    suffix++;
  }

  const aMid = a.slice(prefix, a.length - suffix);
  const bMid = b.slice(prefix, b.length - suffix);

  const items: LineDiffItem[] = [];
  for (let idx = 0; idx < prefix; idx++) {
    items.push({
      kind: "equal",
      text: a[idx],
      oldLineNo: idx + 1,
      newLineNo: idx + 1,
    });
  }

  const m = aMid.length;
  const n = bMid.length;
  let degraded = false;

  if (m === 0 || n === 0) {
    for (let i = 0; i < m; i++) {
      items.push({
        kind: "remove",
        text: aMid[i],
        oldLineNo: prefix + i + 1,
        newLineNo: null,
      });
    }
    for (let j = 0; j < n; j++) {
      items.push({
        kind: "add",
        text: bMid[j],
        oldLineNo: null,
        newLineNo: prefix + j + 1,
      });
    }
  } else {
    const edits = runMyersLineDiff(aMid, bMid);
    if (edits === null) {
      degraded = true;
      for (let i = 0; i < m; i++) {
        items.push({
          kind: "remove",
          text: aMid[i],
          oldLineNo: prefix + i + 1,
          newLineNo: null,
        });
      }
      for (let j = 0; j < n; j++) {
        items.push({
          kind: "add",
          text: bMid[j],
          oldLineNo: null,
          newLineNo: prefix + j + 1,
        });
      }
    } else {
      for (const ed of edits) {
        if (ed.kind === "equal") {
          const i = ed.oldIdx!;
          const j = ed.newIdx!;
          items.push({
            kind: "equal",
            text: aMid[i],
            oldLineNo: prefix + i + 1,
            newLineNo: prefix + j + 1,
          });
        } else if (ed.kind === "remove") {
          const i = ed.oldIdx!;
          items.push({
            kind: "remove",
            text: aMid[i],
            oldLineNo: prefix + i + 1,
            newLineNo: null,
          });
        } else {
          const j = ed.newIdx!;
          items.push({
            kind: "add",
            text: bMid[j],
            oldLineNo: null,
            newLineNo: prefix + j + 1,
          });
        }
      }
    }
  }

  for (let k = 0; k < suffix; k++) {
    const aIdx = a.length - suffix + k;
    const bIdx = b.length - suffix + k;
    items.push({
      kind: "equal",
      text: a[aIdx],
      oldLineNo: aIdx + 1,
      newLineNo: bIdx + 1,
    });
  }

  // 降级模式下跳过行内 DP，仅展示行级高亮
  if (degraded) {
    return items;
  }

  // 对紧邻的 remove 块和 add 块按行配对计算行内细粒度 Diff（受单块行数与全局 DP 预算双重护栏约束）
  const budget: InlineBudget = { remaining: MAX_INLINE_DP_CELLS };
  let cursor = 0;
  while (cursor < items.length && budget.remaining > 0) {
    if (items[cursor].kind !== "remove") {
      cursor++;
      continue;
    }
    const remStart = cursor;
    while (cursor < items.length && items[cursor].kind === "remove") cursor++;
    const addStart = cursor;
    while (cursor < items.length && items[cursor].kind === "add") cursor++;
    const remCount = addStart - remStart;
    const addCount = cursor - addStart;
    if (remCount === 0 || addCount === 0) continue;
    if (remCount + addCount > MAX_INLINE_BLOCK_LINES) continue;

    const pairCount = Math.min(remCount, addCount);
    for (let p = 0; p < pairCount; p++) {
      if (budget.remaining <= 0) break;
      const remItem = items[remStart + p];
      const addItem = items[addStart + p];
      const inlineResult = computeInlineDiff(remItem.text, addItem.text, budget);
      if (!inlineResult) break;
      remItem.inline = inlineResult.oldSegs;
      addItem.inline = inlineResult.newSegs;
    }
  }

  return items;
}

/**
 * 过滤仅保留改动行及其前后各 `contextLines` 行上下文（便于长文档一眼聚焦变动点）。
 */
export function filterChangedContext(
  lines: LineDiffItem[],
  contextLines = 2,
): Array<LineDiffItem | { kind: "ellipsis"; skipped: number }> {
  const keep = new Array<boolean>(lines.length).fill(false);
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].kind !== "equal") {
      const from = Math.max(0, i - contextLines);
      const to = Math.min(lines.length - 1, i + contextLines);
      for (let j = from; j <= to; j++) keep[j] = true;
    }
  }

  const out: Array<LineDiffItem | { kind: "ellipsis"; skipped: number }> = [];
  let idx = 0;
  while (idx < lines.length) {
    if (keep[idx]) {
      out.push(lines[idx]);
      idx++;
    } else {
      let skipped = 0;
      while (idx < lines.length && !keep[idx]) {
        skipped++;
        idx++;
      }
      out.push({ kind: "ellipsis", skipped });
    }
  }
  return out;
}
