import { useEffect, useState } from "react";
import type { Locale } from "@/i18n";
import type { StreamExplorerNode } from "@/types/explorer";

export type QuickTimePreset = "all" | "7d" | "30d" | "prevMonth";

const DAY_MS = 24 * 60 * 60 * 1000;

const SPECTRUM_PALETTE: ReadonlyArray<{ dark: string; light: string }> = [
  { dark: "#7dd3fc", light: "#0284c7" }, // 天青
  { dark: "#fbbf24", light: "#d97706" }, // 琥珀金
  { dark: "#2dd4bf", light: "#0d9488" }, // 青碧
  { dark: "#c084fc", light: "#7c3aed" }, // 星紫
  { dark: "#38bdf8", light: "#0369a1" }, // 湛蓝
  { dark: "#fda4af", light: "#be123c" }, // 霞粉
  { dark: "#60a5fa", light: "#1d4ed8" }, // 蔚蓝
  { dark: "#fb923c", light: "#c2410c" }, // 暖橘
  { dark: "#a3e635", light: "#4d7c0f" }, // 嫩翠
  { dark: "#f472b6", light: "#be185d" }, // 玫红
  { dark: "#e2e8f0", light: "#334155" }, // 月白银
  { dark: "#94a3b8", light: "#475569" }, // 苍灰蓝
];

export function hashString(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

/**
 * 确定性线性同余伪随机数生成器（星尘与水帘微粒跨重绘一致）。
 */
export function createRng(seedInit: number): () => number {
  let s = seedInit >>> 0;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return s / 4294967296;
  };
}

/**
 * 确定性星体光谱颜色（支持暗/亮双主题，同名流跨会话与重绘 100% 稳定）。
 */
export function getStreamSpectrumColor(name: string, isDark: boolean): string {
  const idx = hashString(name) % SPECTRUM_PALETTE.length;
  const swatch = SPECTRUM_PALETTE[idx];
  return isDark ? swatch.dark : swatch.light;
}

/**
 * 检测 Mote 当前主题是否为暗黑模式（同时兼容 class="dark"/"light" 与 data-theme）。
 */
export function detectIsDarkTheme(): boolean {
  if (typeof document === "undefined") return false;
  const el = document.documentElement;
  const dataTheme = el.getAttribute("data-theme");
  if (dataTheme === "dark") return true;
  if (dataTheme === "light") return false;
  if (el.classList.contains("dark")) return true;
  if (el.classList.contains("light")) return false;
  return false;
}

/**
 * 响应式监听 Mote 暗黑/亮色主题切换，供 Canvas 渲染实时同步色板。
 */
export function useIsDarkTheme(): boolean {
  const [isDark, setIsDark] = useState<boolean>(() => detectIsDarkTheme());

  useEffect(() => {
    if (typeof document === "undefined") return;
    const sync = () => setIsDark(detectIsDarkTheme());
    sync();
    const observer = new MutationObserver(sync);
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "data-theme"],
    });
    return () => observer.disconnect();
  }, []);

  return isDark;
}

/**
 * 计算近 7 天活跃强度 [0, 1]，用于主序星排序与光晕强度。
 */
export function getRecentActivityStrength(node: StreamExplorerNode): number {
  if (node.archived) return 0;
  let recency = 0;
  if (node.last_updated_at) {
    const ts = Date.parse(node.last_updated_at);
    if (!Number.isNaN(ts)) {
      const ageDays = Math.max(0, (Date.now() - ts) / DAY_MS);
      if (ageDays <= 14) {
        recency = 1 - ageDays / 14;
      }
    }
  }
  const latestBucket = node.sparkline[node.sparkline.length - 1] ?? 0;
  const sparkBoost =
    latestBucket > 0 ? Math.min(1, Math.log1p(latestBucket) / Math.log1p(12)) : 0;
  return Math.max(recency, sparkBoost * 0.85);
}

/**
 * 万篇笔记 Top 30 主序星选择算法：
 * - 当流总数 <= 30 时全部呈现；
 * - 当流总数 > 30 时，始终保留已选流、与当前筛选有命中的流，
 *   其余按置顶、近期活跃度与对数笔记量综合权重补足至 30 星（避免 100+ 流过密）。
 */
export function selectMainSequenceStreams(
  streams: StreamExplorerNode[],
  selectedSet: Set<string>,
  isFiltering: boolean,
  query: string,
  limit = 30,
): {
  visibleStreams: StreamExplorerNode[];
  totalCount: number;
  isTruncated: boolean;
} {
  const totalCount = streams.length;
  if (totalCount <= limit) {
    return { visibleStreams: streams, totalCount, isTruncated: false };
  }

  const lowerQ = query.trim().toLowerCase();

  const scoreStream = (s: StreamExplorerNode): number => {
    const activity = getRecentActivityStrength(s);
    const volume = Math.log1p(Math.max(0, s.note_count));
    const pinBonus = s.pinned ? 3.5 : 0;
    const matchBonus = isFiltering && s.matched_count > 0 ? 4 + Math.log1p(s.matched_count) : 0;
    const queryBonus = lowerQ && s.name.toLowerCase().includes(lowerQ) ? 5 : 0;
    const archivePenalty = s.archived ? -2 : 0;
    return pinBonus + matchBonus + queryBonus + activity * 2.4 + volume * 1.15 + archivePenalty;
  };

  const sorted = [...streams].sort((a, b) => {
    const aSel = selectedSet.has(a.name) ? 1 : 0;
    const bSel = selectedSet.has(b.name) ? 1 : 0;
    if (aSel !== bSel) return bSel - aSel;

    if (isFiltering) {
      const aMatch = a.matched_count > 0 ? 1 : 0;
      const bMatch = b.matched_count > 0 ? 1 : 0;
      if (aMatch !== bMatch) return bMatch - aMatch;
    }

    const diff = scoreStream(b) - scoreStream(a);
    if (Math.abs(diff) > 1e-6) return diff;
    return a.name.localeCompare(b.name);
  });

  // 确保已选流绝不被截断
  const mustKeepCount = sorted.filter((s) => selectedSet.has(s.name)).length;
  const take = Math.max(limit, mustKeepCount);
  const visibleStreams = sorted.slice(0, Math.min(totalCount, take));

  return {
    visibleStreams,
    totalCount,
    isTruncated: visibleStreams.length < totalCount,
  };
}

/**
 * 日期格式化为本地 YYYY-MM-DD。
 */
export function formatYmd(date: Date): string {
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

/**
 * 计算快捷时间切片对应的 [since, until]（YYYY-MM-DD）。
 */
export function getQuickTimeRange(
  preset: QuickTimePreset,
  now: Date = new Date(),
): { since: string | null; until: string | null } {
  if (preset === "all") {
    return { since: null, until: null };
  }
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  if (preset === "7d") {
    const start = new Date(today.getTime() - 6 * DAY_MS);
    return { since: formatYmd(start), until: formatYmd(today) };
  }
  if (preset === "30d") {
    const start = new Date(today.getTime() - 29 * DAY_MS);
    return { since: formatYmd(start), until: formatYmd(today) };
  }
  // prevMonth：上个月 1 号 ~ 上个月最后一天
  const start = new Date(today.getFullYear(), today.getMonth() - 1, 1);
  const end = new Date(today.getFullYear(), today.getMonth(), 0);
  return { since: formatYmd(start), until: formatYmd(end) };
}

/**
 * 识别当前 since/until 是否匹配某个快捷时间预设。
 */
export function detectActiveQuickPreset(
  since: string | null,
  until: string | null,
  now: Date = new Date(),
): QuickTimePreset | null {
  if (!since && !until) return "all";
  for (const preset of ["7d", "30d", "prevMonth"] as const) {
    const range = getQuickTimeRange(preset, now);
    if (range.since === since && range.until === until) {
      return preset;
    }
  }
  return null;
}

/**
 * 将时间范围格式化为顶部按钮/胶囊的紧凑标签。
 */
export function formatTimeRangeBadge(
  since: string | null,
  until: string | null,
  locale: Locale,
): string | null {
  if (!since && !until) return null;
  const preset = detectActiveQuickPreset(since, until);
  if (preset === "7d") return locale === "en" ? "Last 7d" : "近 7 天";
  if (preset === "30d") return locale === "en" ? "Last 30d" : "近 30 天";
  if (preset === "prevMonth") return locale === "en" ? "Last month" : "上个月";

  const s = since?.slice(0, 10) ?? "";
  const u = until?.slice(0, 10) ?? "";
  // 若恰好覆盖单个整月（如 2026-03-01 ~ 2026-03-31）则简写为 2026.03
  if (s && u && s.slice(0, 7) === u.slice(0, 7) && s.endsWith("-01")) {
    return s.slice(0, 7).replace("-", ".");
  }
  if (s && u) {
    const sameYear = s.slice(0, 4) === u.slice(0, 4);
    if (sameYear) {
      return `${s.slice(5).replace("-", ".")}–${u.slice(5).replace("-", ".")}`;
    }
    return `${s.slice(0, 7).replace("-", ".")}–${u.slice(0, 7).replace("-", ".")}`;
  }
  if (s) return `${s.replaceAll("-", ".")} →`;
  return `→ ${u.replaceAll("-", ".")}`;
}

/**
 * 将 ISO 或 YYYY-MM-DD 转为 YYYY.MM 短标签。
 */
export function formatMonthShort(iso?: string | null): string | null {
  if (!iso) return null;
  const match = iso.match(/^(\d{4})-(\d{2})/);
  if (match) return `${match[1]}.${match[2]}`;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return null;
  return `${d.getFullYear()}.${String(d.getMonth() + 1).padStart(2, "0")}`;
}

/**
 * 判断某恒星在攀登回放截止日期（YYYY-MM-DD）是否已点亮。
 */
export function isStreamLitAtDate(
  node: StreamExplorerNode,
  cutoffYmd: string | null,
): boolean {
  if (!cutoffYmd) return true;
  const birth = node.first_seen_at ?? node.last_updated_at;
  if (!birth) return true;
  const birthYmd = birth.slice(0, 10);
  if (/^\d{4}-\d{2}-\d{2}$/.test(birthYmd)) {
    return birthYmd <= cutoffYmd;
  }
  const birthTs = Date.parse(birth);
  const cutoffTs = Date.parse(`${cutoffYmd}T23:59:59Z`);
  if (Number.isNaN(birthTs) || Number.isNaN(cutoffTs)) return true;
  return birthTs <= cutoffTs;
}

export interface ExplorerCopy {
  title: string;
  searchPlaceholder: string;
  clearSearch: string;
  dockIdleHint: string;
  clearAll: string;
  timeFilterBtn: string;
  showArchived: string;
  resetView: string;
  top30Notice: (shown: number, total: number) => string;
  // 时间筛选面板
  quickAll: string;
  quick7d: string;
  quick30d: string;
  quickPrevMonth: string;
  climbPlay: string;
  climbPause: string;
  climbClearSlice: string;
  climbElevationLabel: (notes: number, lit: number, total: number) => string;
  climbDragHint: string;
  climbEmpty: string;
  // 星图提示与 HUD
  graphHint: string;
  graphZoomIn: string;
  graphZoomOut: string;
  graphResetView: string;
  graphEmptyHint: string;
  hudFirstSeen: (month: string) => string;
  hudMatchedOfTotal: (matched: number, total: number) => string;
  hudNoteCount: (count: number) => string;
  hudClickRemove: string;
  hudClickOpen: string;
  // 右侧星光瀑布
  waterfallDefaultTitle: string;
  waterfallSearchTitle: (q: string) => string;
  waterfallTimeTitle: (label: string) => string;
  waterfallNotesBadge: (count: number) => string;
  collapseWaterfall: string;
  previewEmptyTitle: string;
  previewEmptyHint: string;
  untitledNote: string;
  relatedSectionTitle: (count: number) => string;
  relatedSectionHint: string;
  adoptIntoCombo: string;
  adopting: string;
  addTagTooltip: string;
  addTagPlaceholder: string;
  createAndAddTag: (name: string) => string;
  noMoreCandidateStreams: string;
  clickTagToArm: string;
  clickCrossToRemove: string;
  enterStreamBtn: string;
  enterAllBtn: string;
  // 合并与杂项
  mergeConfirmTitle: (from: string, target: string) => string;
  mergeConfirmHint: (target: string) => string;
  mergeConfirmBtn: string;
  mergingBtn: string;
  cancelBtn: string;
  mergeFailed: string;
  emptyStreamsTitle: string;
  emptyStreamsHint: string;
  loadingLabel: string;
  todoBadge: (count: number) => string;
  meetingBadge: (count: number) => string;
}

const ZH_COPY: ExplorerCopy = {
  title: "全部瀑布流",
  searchPlaceholder: "搜索瀑布流或笔记关键词…",
  clearSearch: "清空搜索",
  dockIdleHint: "点击恒星预览该瀑布流 · 拖拽恒星可合并流",
  clearAll: "清空",
  timeFilterBtn: "时间筛选",
  showArchived: "含归档",
  resetView: "复位",
  top30Notice: (shown, total) => `已聚焦活跃 ${shown} 星 · 搜索可召回全部 ${total} 个流`,
  quickAll: "全部",
  quick7d: "近 7 天",
  quick30d: "近 30 天",
  quickPrevMonth: "上个月",
  climbPlay: "攀登回放",
  climbPause: "暂停回放",
  climbClearSlice: "清除切片",
  climbElevationLabel: (notes, lit, total) => `累计 ${notes} 篇 · ${lit}/${total} 星点亮`,
  climbDragHint: "点击单月或拖拽选区切片",
  climbEmpty: "暂无按月统计数据",
  graphHint: "点击恒星预览瀑布流 · 拖拽恒星至另一颗星可合并流",
  graphZoomIn: "放大",
  graphZoomOut: "缩小",
  graphResetView: "复位视角",
  graphEmptyHint: "暂无可绘制的瀑布流节点",
  hudFirstSeen: (month) => `始于 ${month}`,
  hudMatchedOfTotal: (matched, total) => `命中 ${matched} / 共 ${total} 篇`,
  hudNoteCount: (count) => `${count} 篇`,
  hudClickRemove: "点击取消选中",
  hudClickOpen: "点击展开右侧预览",
  waterfallDefaultTitle: "星光瀑布",
  waterfallSearchTitle: (q) => `检索「${q}」`,
  waterfallTimeTitle: (label) => `时间切片 · ${label}`,
  waterfallNotesBadge: (count) => `${count} 条笔记`,
  collapseWaterfall: "收起",
  previewEmptyTitle: "当前筛选暂无命中笔记",
  previewEmptyHint: "可尝试调整时间范围或搜索关键词，或查看下方可能相关笔记。",
  untitledNote: "无标题笔记",
  relatedSectionTitle: (count) => `可能相关 · 未归入此流（${count} 篇）`,
  relatedSectionHint: "点开查看，或一键移入当前瀑布流",
  adoptIntoCombo: "移入此流",
  adopting: "移入中…",
  addTagTooltip: "切换瀑布流",
  addTagPlaceholder: "搜索或输入新瀑布流名…",
  createAndAddTag: (name) => `新建并切换至「#${name}」`,
  noMoreCandidateStreams: "没有更多匹配的瀑布流",
  clickTagToArm: "点击露出 × 可移除瀑布流",
  clickCrossToRemove: "点击 × 移除此瀑布流",
  enterStreamBtn: "进入该瀑布流 →",
  enterAllBtn: "进入全部笔记 →",
  mergeConfirmTitle: (from, target) => `将 #${from} 合并到 #${target}？`,
  mergeConfirmHint: (target) =>
    `原瀑布流下的所有笔记将统一归入 #${target}。`,
  mergeConfirmBtn: "确认合并",
  mergingBtn: "合并中…",
  cancelBtn: "取消",
  mergeFailed: "合并失败，请稍后重试",
  emptyStreamsTitle: "还没有形成瀑布流",
  emptyStreamsHint: "写下几条笔记后，系统会自动归纳瀑布流并在星海中点亮。",
  loadingLabel: "正在加载星海…",
  todoBadge: (count) => `${count} 待办`,
  meetingBadge: (count) => `${count} 会议`,
};

const EN_COPY: ExplorerCopy = {
  title: "All Streams",
  searchPlaceholder: "Search streams or note keywords…",
  clearSearch: "Clear search",
  dockIdleHint: "Click any star to preview stream · Drag onto another to merge",
  clearAll: "Clear",
  timeFilterBtn: "Time",
  showArchived: "Archived",
  resetView: "Reset",
  top30Notice: (shown, total) =>
    `Focused on top ${shown} active stars · Search to recall all ${total} streams`,
  quickAll: "All time",
  quick7d: "Last 7d",
  quick30d: "Last 30d",
  quickPrevMonth: "Last month",
  climbPlay: "Climb replay",
  climbPause: "Pause",
  climbClearSlice: "Clear range",
  climbElevationLabel: (notes, lit, total) =>
    `${notes} notes · ${lit}/${total} stars lit`,
  climbDragHint: "Click a month or drag to slice range",
  climbEmpty: "No monthly timeline data yet",
  graphHint: "Click star to preview stream · Drag star onto another to merge",
  graphZoomIn: "Zoom in",
  graphZoomOut: "Zoom out",
  graphResetView: "Reset view",
  graphEmptyHint: "No streams to visualize yet",
  hudFirstSeen: (month) => `Since ${month}`,
  hudMatchedOfTotal: (matched, total) => `${matched} matched / ${total} total`,
  hudNoteCount: (count) => `${count} notes`,
  hudClickRemove: "Click to clear selection",
  hudClickOpen: "Click to preview stream",
  waterfallDefaultTitle: "Starlight Waterfall",
  waterfallSearchTitle: (q) => `Search “${q}”`,
  waterfallTimeTitle: (label) => `Time slice · ${label}`,
  waterfallNotesBadge: (count) => `${count} notes`,
  collapseWaterfall: "Hide",
  previewEmptyTitle: "No notes match this filter",
  previewEmptyHint: "Try adjusting the date range or keyword, or checking related notes below.",
  untitledNote: "Untitled note",
  relatedSectionTitle: (count) => `Related · Not in this stream (${count})`,
  relatedSectionHint: "Open note, or click Move here to assign to this stream",
  adoptIntoCombo: "Move here",
  adopting: "Moving…",
  addTagTooltip: "Switch stream",
  addTagPlaceholder: "Search or create a stream…",
  createAndAddTag: (name) => `Create & switch to “#${name}”`,
  noMoreCandidateStreams: "No more matching streams",
  clickTagToArm: "Click to reveal ×",
  clickCrossToRemove: "Click × to remove stream",
  enterStreamBtn: "Enter stream →",
  enterAllBtn: "Open all notes →",
  mergeConfirmTitle: (from, target) => `Merge #${from} into #${target}?`,
  mergeConfirmHint: (target) =>
    `All notes under this stream will move into #${target}.`,
  mergeConfirmBtn: "Confirm merge",
  mergingBtn: "Merging…",
  cancelBtn: "Cancel",
  mergeFailed: "Merge failed. Please try again.",
  emptyStreamsTitle: "No streams yet",
  emptyStreamsHint: "Write a few notes and Mote will organically light up your streams here.",
  loadingLabel: "Loading starfield…",
  todoBadge: (count) => `${count} todo`,
  meetingBadge: (count) => `${count} meeting`,
};

export function getExplorerCopy(locale: Locale): ExplorerCopy {
  return locale === "en" ? EN_COPY : ZH_COPY;
}
