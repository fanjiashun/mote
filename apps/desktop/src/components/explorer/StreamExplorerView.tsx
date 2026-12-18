import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import {
  Archive,
  ArrowRight,
  ChevronDown,
  ChevronUp,
  Compass,
  GitMerge,
  Loader2,
  Mountain,
  Pause,
  Play,
  RotateCcw,
  Search,
  Sparkles,
  X,
} from "lucide-react";
import { useI18n } from "@/i18n";
import {
  formatRelativeTime,
  isImeComposing,
  stripMarkdownPreview,
} from "@/lib/ime";
import type { NoteSummary } from "@/types/mote";
import type { StreamExplorerData } from "@/types/explorer";
import {
  StreamConstellationGraph,
  type StarTransferEffect,
} from "./StreamConstellationGraph";
import { WaterfallBackdropCanvas } from "./WaterfallBackdropCanvas";
import { TimelineElevationChart } from "./TimelineElevationChart";
import { WaterfallNoteCard } from "./WaterfallNoteCard";
import {
  detectActiveQuickPreset,
  formatTimeRangeBadge,
  getExplorerCopy,
  getQuickTimeRange,
  getStreamSpectrumColor,
  isStreamLitAtDate,
  selectMainSequenceStreams,
  useIsDarkTheme,
  type QuickTimePreset,
} from "./explorerUtils";

export interface StreamExplorerViewProps {
  data: StreamExplorerData | null;
  loading: boolean;
  selectedTopics: string[];
  query: string;
  includeArchived: boolean;
  since: string | null;
  until: string | null;
  onToggleTopic: (topic: string) => void;
  onSelectTopics: (topics: string[]) => void;
  onQueryChange: (q: string) => void;
  onTimeRangeChange: (since: string | null, until: string | null) => void;
  onToggleIncludeArchived: () => void;
  onEnterStream: (topics: string[], query: string) => void;
  onOpenNote: (noteId: string) => void;
  onUpdateNoteTopics: (noteId: string, nextTopics: string[]) => Promise<void>;
  onMergeTopics: (fromTopic: string, targetTopic: string) => Promise<void>;
  onTogglePin: (topic: string) => void;
}

type ActivePopover = "time" | null;

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  if (target.isContentEditable) return true;
  return Boolean(target.closest("[contenteditable='true'], .cm-editor"));
}

export function StreamExplorerView({
  data,
  loading,
  selectedTopics,
  query,
  includeArchived,
  since,
  until,
  onToggleTopic,
  onSelectTopics,
  onQueryChange,
  onTimeRangeChange,
  onToggleIncludeArchived,
  onEnterStream,
  onOpenNote,
  onUpdateNoteTopics,
  onMergeTopics,
  onTogglePin,
}: StreamExplorerViewProps) {
  const { locale } = useI18n();
  const copy = getExplorerCopy(locale);
  const reducedMotion = Boolean(useReducedMotion());
  const isDark = useIsDarkTheme();

  // 搜索输入框草稿（IME 组合安全）+ 匹配瀑布流下拉
  const [queryDraft, setQueryDraft] = useState(query);
  const [searchFocused, setSearchFocused] = useState(false);
  const [searchHighlightIdx, setSearchHighlightIdx] = useState(0);
  const [searchDropdownDismissed, setSearchDropdownDismissed] = useState(false);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const composingRef = useRef(false);

  // 顶部按需时间筛选面板
  const [activePopover, setActivePopover] = useState<ActivePopover>(null);
  const popoverAreaRef = useRef<HTMLDivElement | null>(null);
  const headerPopoverButtonsRef = useRef<HTMLDivElement | null>(null);

  // 攀登回放状态（纯视觉时间演进，按 first_seen_at 逐步点亮星海）
  const [climbPlaying, setClimbPlaying] = useState(false);
  const [climbIndex, setClimbIndex] = useState<number | null>(null);

  // 星图复位信号 & 跨星迁移流光特效
  const [resetSignal, setResetSignal] = useState(0);
  const [transferEffect, setTransferEffect] = useState<StarTransferEffect | null>(null);
  const transferCounterRef = useRef(0);

  // 右侧星瀑内交互：悬停极简标签微调 + 语义兜底区折叠 + 正在更新锁
  const [armedTagKey, setArmedTagKey] = useState<string | null>(null);
  const [addingNoteId, setAddingNoteId] = useState<string | null>(null);
  const [addTagQuery, setAddTagQuery] = useState("");
  const addTagComposingRef = useRef(false);
  const [updatingNoteId, setUpdatingNoteId] = useState<string | null>(null);
  const [relatedExpanded, setRelatedExpanded] = useState(true);

  // 星图拖拽合并行内确认条
  const [pendingMerge, setPendingMerge] = useState<{
    from: string;
    target: string;
  } | null>(null);
  const [merging, setMerging] = useState(false);
  const [mergeError, setMergeError] = useState<string | null>(null);

  const trimmedQuery = query.trim();
  const hasTimeFilter = Boolean(since || until);
  const isFiltering =
    selectedTopics.length > 0 || trimmedQuery.length > 0 || hasTimeFilter;
  const selectedSet = useMemo(() => new Set(selectedTopics), [selectedTopics]);

  // 同步外部 query 到草稿
  useEffect(() => {
    if (!composingRef.current) {
      setQueryDraft(query);
    }
  }, [query]);

  // 攀登回放计时器（基于 data.timeline_elevation）
  const timelinePoints = useMemo(
    () => data?.timeline_elevation ?? [],
    [data?.timeline_elevation],
  );

  useEffect(() => {
    if (!climbPlaying || timelinePoints.length === 0) return;
    const timer = window.setInterval(() => {
      setClimbIndex((prev) => {
        const next = prev === null ? 0 : prev + 1;
        if (next >= timelinePoints.length - 1) {
          setClimbPlaying(false);
          return timelinePoints.length - 1;
        }
        return next;
      });
    }, 340);
    return () => window.clearInterval(timer);
  }, [climbPlaying, timelinePoints.length]);

  // 关闭时间面板时停止回放并恢复全量星海
  useEffect(() => {
    if (activePopover !== "time") {
      setClimbPlaying(false);
      setClimbIndex(null);
    }
  }, [activePopover]);

  const climbCutoffDate = useMemo(() => {
    if (climbIndex === null || timelinePoints.length === 0) return null;
    const clamped = Math.max(0, Math.min(timelinePoints.length - 1, climbIndex));
    if (!climbPlaying && clamped >= timelinePoints.length - 1) return null;
    return timelinePoints[clamped]?.end_date ?? null;
  }, [climbIndex, climbPlaying, timelinePoints]);

  // 过滤归档流（始终保留已选流，防止关闭「含归档」时左右矛盾）
  const allStreams = useMemo(() => {
    const raw = data?.streams ?? [];
    return includeArchived
      ? raw
      : raw.filter((s) => !s.archived || selectedSet.has(s.name));
  }, [data?.streams, includeArchived, selectedSet]);

  // 万篇笔记 Top 30 主序星挑选
  const { visibleStreams, totalCount: totalVisiblePoolCount, isTruncated } = useMemo(
    () =>
      selectMainSequenceStreams(
        allStreams,
        selectedSet,
        isFiltering,
        trimmedQuery,
        30,
      ),
    [allStreams, selectedSet, isFiltering, trimmedQuery],
  );

  // 判断数据是否处于防抖/请求同步期（消除闪现空态）
  const isTopicsStale = useMemo(() => {
    if (!data) return selectedTopics.length > 0;
    const serverSet = new Set(data.selected_topics);
    if (serverSet.size !== selectedSet.size) return true;
    for (const topic of selectedSet) {
      if (!serverSet.has(topic)) return true;
    }
    return false;
  }, [data, selectedSet, selectedTopics.length]);

  const isQueryStale = (data?.query ?? "").trim() !== trimmedQuery;
  const isFilterSyncing = loading || isTopicsStale || isQueryStale;

  // 全局快捷键 `/` 聚焦检索框，以及 `Esc` 分层收起
  const handleClearAll = useCallback(() => {
    composingRef.current = false;
    setQueryDraft("");
    setArmedTagKey(null);
    setAddingNoteId(null);
    setAddTagQuery("");
    if (query) onQueryChange("");
    if (selectedTopics.length > 0) onSelectTopics([]);
    if (since || until) onTimeRangeChange(null, null);
  }, [query, selectedTopics.length, since, until, onQueryChange, onSelectTopics, onTimeRangeChange]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (
        e.key === "/" &&
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey &&
        !isEditableElement(e.target)
      ) {
        e.preventDefault();
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
        return;
      }
      if (e.key === "Escape") {
        if (isEditableElement(e.target)) return;
        if (addingNoteId || armedTagKey) {
          setAddingNoteId(null);
          setArmedTagKey(null);
          setAddTagQuery("");
        } else if (activePopover) {
          setActivePopover(null);
        } else if (pendingMerge) {
          setPendingMerge(null);
          setMergeError(null);
        } else if (isFiltering) {
          handleClearAll();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [addingNoteId, armedTagKey, activePopover, pendingMerge, isFiltering, handleClearAll]);

  // 点击弹出面板外部自动收起
  useEffect(() => {
    if (!activePopover) return;
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popoverAreaRef.current?.contains(target)) return;
      if (headerPopoverButtonsRef.current?.contains(target)) return;
      setActivePopover(null);
    };
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [activePopover]);

  const handleSearchInput = (val: string) => {
    setQueryDraft(val);
    if (composingRef.current) return;
    onQueryChange(val);
  };

  const handleClearSearch = () => {
    composingRef.current = false;
    setQueryDraft("");
    onQueryChange("");
    searchInputRef.current?.focus();
  };

  const handleQuickTimeClick = (preset: QuickTimePreset) => {
    setClimbPlaying(false);
    setClimbIndex(null);
    const range = getQuickTimeRange(preset);
    onTimeRangeChange(range.since, range.until);
  };

  const handleToggleClimbReplay = () => {
    if (timelinePoints.length === 0) return;
    if (climbPlaying) {
      setClimbPlaying(false);
      return;
    }
    if (climbIndex === null || climbIndex >= timelinePoints.length - 1) {
      setClimbIndex(0);
    }
    setClimbPlaying(true);
  };

  const triggerTransferEffect = useCallback(
    (fromTopic: string | null, toTopic: string) => {
      transferCounterRef.current += 1;
      setTransferEffect({
        id: transferCounterRef.current,
        fromTopic,
        toTopic,
      });
    },
    [],
  );

  // 卡片删除已有瀑布流标签
  const handleRemoveNoteTopic = async (note: NoteSummary, topicToRemove: string) => {
    if (updatingNoteId === note.id) return;
    setUpdatingNoteId(note.id);
    setArmedTagKey(null);
    try {
      const nextTopics = note.topics.filter((t) => t !== topicToRemove);
      await onUpdateNoteTopics(note.id, nextTopics);
    } finally {
      setUpdatingNoteId(null);
    }
  };

  // 卡片切换瀑布流标签（单流极简原则：直接切换为唯一主瀑布流，并触发星图跨星迁移流光特效）
  const handleAddNoteTopic = async (note: NoteSummary, rawTopic: string) => {
    const clean = rawTopic.trim().replace(/^#+/, "").trim();
    if (!clean || updatingNoteId === note.id) return;
    if (note.topics.length === 1 && note.topics[0] === clean) {
      setAddingNoteId(null);
      setAddTagQuery("");
      return;
    }
    const fromTopic = note.topics[0] ?? selectedTopics[0] ?? null;
    setUpdatingNoteId(note.id);
    setAddingNoteId(null);
    setAddTagQuery("");
    triggerTransferEffect(fromTopic, clean);
    try {
      await onUpdateNoteTopics(note.id, [clean]);
    } finally {
      setUpdatingNoteId(null);
    }
  };

  // 语义兜底区：一键移入当前选中的唯一主瀑布流
  const handleAdoptRelatedNote = async (note: NoteSummary) => {
    const target = selectedTopics[0];
    if (updatingNoteId === note.id || !target) return;
    if (note.topics.length === 1 && note.topics[0] === target) return;
    const fromTopic = note.topics[0] ?? null;
    setUpdatingNoteId(note.id);
    triggerTransferEffect(fromTopic, target);
    try {
      await onUpdateNoteTopics(note.id, [target]);
    } finally {
      setUpdatingNoteId(null);
    }
  };

  // 语义兜底区：直接打开笔记查看（单流极简原则：不静默偷加副流，仅在用户主动点「移入此流」时改流）
  const handleOpenRelatedNote = (note: NoteSummary) => {
    onOpenNote(note.id);
  };

  // 确认拖拽合并
  const handleConfirmMerge = async () => {
    if (!pendingMerge || merging) return;
    setMerging(true);
    setMergeError(null);
    try {
      await onMergeTopics(pendingMerge.from, pendingMerge.target);
      setPendingMerge(null);
    } catch (err) {
      setMergeError(
        err instanceof Error && err.message ? err.message : copy.mergeFailed,
      );
    } finally {
      setMerging(false);
    }
  };

  const previewNotes = data?.preview_notes ?? [];
  const relatedNotes = data?.related_notes ?? [];
  const matchedNotes = data?.matched_notes ?? previewNotes.length;
  const activeTimeBadge = formatTimeRangeBadge(since, until, locale);
  const activeQuickPreset = detectActiveQuickPreset(since, until);

  const waterfallColors = useMemo(() => {
    if (selectedTopics.length > 0) {
      return selectedTopics.map((t) => getStreamSpectrumColor(t, isDark));
    }
    return isDark
      ? ["#7dd3fc", "#38bdf8", "#c084fc"]
      : ["#0284c7", "#0ea5e9", "#7c3aed"];
  }, [selectedTopics, isDark]);

  const waterfallTitle = useMemo(() => {
    if (selectedTopics.length > 0) {
      return `#${selectedTopics[0]}`;
    }
    if (trimmedQuery) {
      return copy.waterfallSearchTitle(trimmedQuery);
    }
    if (activeTimeBadge) {
      return copy.waterfallTimeTitle(activeTimeBadge);
    }
    return copy.waterfallDefaultTitle;
  }, [selectedTopics, trimmedQuery, activeTimeBadge, copy]);

  const currentClimbPoint =
    climbIndex !== null && timelinePoints.length > 0
      ? timelinePoints[Math.max(0, Math.min(timelinePoints.length - 1, climbIndex))]
      : timelinePoints[timelinePoints.length - 1] ?? null;

  const litStarCount = useMemo(() => {
    if (!climbCutoffDate) return visibleStreams.length;
    return visibleStreams.filter((s) => isStreamLitAtDate(s, climbCutoffDate)).length;
  }, [visibleStreams, climbCutoffDate]);

  const allStreamNames = useMemo(
    () => allStreams.map((s) => s.name),
    [allStreams],
  );

  // 搜索框匹配到的瀑布流候选（含已归档流，方便直接搜名字加入组合筛选）
  const searchMatchedStreams = useMemo(() => {
    const q = queryDraft.trim().toLowerCase();
    if (!q) return [];
    const raw = data?.streams ?? [];
    return raw
      .filter((s) => s.name.toLowerCase().includes(q))
      .sort((a, b) => {
        const aExact = a.name.toLowerCase() === q ? 1 : 0;
        const bExact = b.name.toLowerCase() === q ? 1 : 0;
        if (aExact !== bExact) return bExact - aExact;
        const aSel = selectedSet.has(a.name) ? 1 : 0;
        const bSel = selectedSet.has(b.name) ? 1 : 0;
        if (aSel !== bSel) return aSel - bSel;
        if (b.note_count !== a.note_count) return b.note_count - a.note_count;
        return a.name.localeCompare(b.name);
      })
      .slice(0, 8);
  }, [queryDraft, data?.streams, selectedSet]);

  const showSearchStreamDropdown =
    searchFocused &&
    !searchDropdownDismissed &&
    queryDraft.trim().length > 0 &&
    searchMatchedStreams.length > 0;

  useEffect(() => {
    setSearchHighlightIdx(0);
    setSearchDropdownDismissed(false);
  }, [queryDraft]);

  const handlePickStreamFromSearch = useCallback(
    (topic: string) => {
      onToggleTopic(topic);
      composingRef.current = false;
      setQueryDraft("");
      onQueryChange("");
      setSearchHighlightIdx(0);
      setSearchDropdownDismissed(false);
    },
    [onToggleTopic, onQueryChange],
  );

  return (
    <div className="flex h-full min-h-0 w-full flex-col overflow-hidden bg-[var(--mote-paper)] text-[var(--mote-text)]">
      {/* ========== 1. 顶部工具栏（紧凑单行，绝不遮挡星海） ========== */}
      <header className="relative z-30 shrink-0 border-b border-[var(--mote-border)] bg-[var(--mote-surface)]/85 backdrop-blur-xl">
        <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5">
          {/* 左侧：实时检索与选流框（输入流名可回车/点击直接加入组合筛选，也支持正文关键词检索） */}
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="relative w-[200px] sm:w-[252px]">
              <Search
                className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-[var(--mote-text-muted)]"
                strokeWidth={1.8}
              />
              <input
                ref={searchInputRef}
                type="text"
                value={queryDraft}
                onFocus={() => {
                  setSearchFocused(true);
                  setSearchDropdownDismissed(false);
                }}
                onBlur={() => setSearchFocused(false)}
                onCompositionStart={() => {
                  composingRef.current = true;
                }}
                onCompositionEnd={(e) => {
                  composingRef.current = false;
                  onQueryChange(e.currentTarget.value);
                }}
                onChange={(e) => handleSearchInput(e.target.value)}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (showSearchStreamDropdown) {
                    if (e.key === "ArrowDown") {
                      e.preventDefault();
                      setSearchHighlightIdx((prev) =>
                        (prev + 1) % searchMatchedStreams.length,
                      );
                      return;
                    }
                    if (e.key === "ArrowUp") {
                      e.preventDefault();
                      setSearchHighlightIdx((prev) =>
                        (prev - 1 + searchMatchedStreams.length) %
                        searchMatchedStreams.length,
                      );
                      return;
                    }
                    if (e.key === "Enter") {
                      e.preventDefault();
                      const picked =
                        searchMatchedStreams[searchHighlightIdx] ??
                        searchMatchedStreams[0];
                      if (picked) {
                        handlePickStreamFromSearch(picked.name);
                      }
                      return;
                    }
                  }
                  if (e.key === "Escape") {
                    if (showSearchStreamDropdown) {
                      setSearchDropdownDismissed(true);
                    } else if (queryDraft) {
                      handleClearSearch();
                    } else {
                      searchInputRef.current?.blur();
                    }
                  }
                }}
                placeholder={copy.searchPlaceholder}
                className="h-8 w-full rounded-xl border border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/85 pr-7 pl-8 text-[12px] text-[var(--mote-text)] outline-none transition-colors placeholder:text-[var(--mote-text-muted)] focus:border-[var(--mote-accent)]"
              />
              {queryDraft ? (
                <button
                  type="button"
                  onClick={handleClearSearch}
                  title={copy.clearSearch}
                  aria-label={copy.clearSearch}
                  className="absolute top-1/2 right-2 flex h-4 w-4 -translate-y-1/2 items-center justify-center rounded text-[var(--mote-text-muted)] transition-colors hover:text-[var(--mote-text)]"
                >
                  <X className="h-3 w-3" strokeWidth={2} />
                </button>
              ) : (
                !searchFocused && (
                  <kbd className="pointer-events-none absolute top-1/2 right-2 inline-flex h-[18px] min-w-[18px] -translate-y-1/2 items-center justify-center rounded border border-[var(--mote-border)] bg-[var(--mote-surface)] px-1 font-mono text-[10px] text-[var(--mote-text-muted)]">
                    /
                  </kbd>
                )
              )}

              {/* 搜索匹配的瀑布流快速定位下拉 */}
              {showSearchStreamDropdown && (
                <div className="absolute top-[calc(100%+6px)] left-0 z-50 w-[276px] overflow-hidden rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface)]/95 p-1.5 shadow-2xl backdrop-blur-xl">
                  <div className="flex items-center justify-between px-2 py-1 text-[10.5px] text-[var(--mote-text-muted)]">
                    <span>
                      {locale === "zh"
                        ? "回车或点击查看该瀑布流"
                        : "Enter or click to view stream"}
                    </span>
                    <span className="font-mono">↵</span>
                  </div>
                  <div className="max-h-[220px] space-y-0.5 overflow-y-auto">
                    {searchMatchedStreams.map((stream, idx) => {
                      const col = getStreamSpectrumColor(stream.name, isDark);
                      const isSelected = selectedSet.has(stream.name);
                      const isActive = idx === searchHighlightIdx;
                      return (
                        <button
                          key={stream.name}
                          type="button"
                          onMouseEnter={() => setSearchHighlightIdx(idx)}
                          onMouseDown={(e) => {
                            e.preventDefault();
                            handlePickStreamFromSearch(stream.name);
                          }}
                          className={`flex w-full items-center justify-between gap-2 rounded-lg px-2 py-1.5 text-left text-[12px] transition-colors ${
                            isActive
                              ? "bg-[var(--mote-accent-soft)] text-[var(--mote-text)]"
                              : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)]"
                          }`}
                        >
                          <span className="flex min-w-0 items-center gap-2">
                            <span
                              className="h-2 w-2 shrink-0 rounded-full"
                              style={{
                                backgroundColor: col,
                                boxShadow: `0 0 6px ${col}`,
                              }}
                            />
                            <span className="truncate font-medium">
                              #{stream.name}
                            </span>
                            {stream.archived && (
                              <span className="shrink-0 rounded bg-[var(--mote-surface-subtle)] px-1 py-0.5 text-[10px] text-[var(--mote-text-muted)]">
                                {locale === "zh" ? "归档" : "Archived"}
                              </span>
                            )}
                          </span>
                          <span className="flex shrink-0 items-center gap-1.5 font-mono text-[11px]">
                            <span className="text-[var(--mote-text-muted)]">
                              {stream.note_count}
                            </span>
                            <span
                              className={
                                isSelected
                                  ? "text-[var(--mote-accent)]"
                                  : "text-[var(--mote-text-muted)]"
                              }
                            >
                              {isSelected ? "✓" : "→"}
                            </span>
                          </span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          </div>

          {/* 中央：已选交集槽位 + 时间片微标 + 清空 */}
          <div className="no-scrollbar flex min-h-[30px] max-w-full flex-1 items-center gap-1.5 overflow-x-auto px-1">
            {selectedTopics.length === 0 && !activeTimeBadge ? (
              <span className="hidden truncate text-[11.5px] text-[var(--mote-text-muted)] lg:inline">
                {copy.dockIdleHint}
              </span>
            ) : (
              <>
                {selectedTopics.slice(0, 1).map((topic) => {
                  const col = getStreamSpectrumColor(topic, isDark);
                  return (
                    <span
                      key={topic}
                      className="inline-flex shrink-0 items-center gap-1.5"
                    >
                      <span className="inline-flex h-7 items-center gap-1.5 rounded-xl border border-[var(--mote-accent)]/35 bg-[var(--mote-accent-soft)] pr-1.5 pl-2.5 text-[12px] font-medium text-[var(--mote-text)]">
                        <span
                          className="h-1.5 w-1.5 shrink-0 rounded-full"
                          style={{
                            backgroundColor: col,
                            boxShadow: `0 0 6px ${col}`,
                          }}
                        />
                        <span className="max-w-[160px] truncate">#{topic}</span>
                        <button
                          type="button"
                          onClick={() => onToggleTopic(topic)}
                          aria-label={`Remove ${topic}`}
                          className="flex h-4 w-4 items-center justify-center rounded-full text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-danger)]"
                        >
                          <X className="h-2.5 w-2.5" strokeWidth={2.2} />
                        </button>
                      </span>
                    </span>
                  );
                })}

                {activeTimeBadge && (
                  <span className="inline-flex h-7 shrink-0 items-center gap-1 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-card-fresh)] pr-1.5 pl-2 text-[11.5px] font-mono text-[var(--mote-text-secondary)]">
                    <Mountain className="h-3 w-3 text-[var(--mote-accent)]" />
                    <span>{activeTimeBadge}</span>
                    <button
                      type="button"
                      onClick={() => onTimeRangeChange(null, null)}
                      aria-label={copy.climbClearSlice}
                      className="flex h-4 w-4 items-center justify-center rounded-full text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                    >
                      <X className="h-2.5 w-2.5" strokeWidth={2.2} />
                    </button>
                  </span>
                )}

                {isFiltering && (
                  <button
                    type="button"
                    onClick={handleClearAll}
                    className="h-7 shrink-0 rounded-xl px-2 text-[11.5px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                  >
                    {copy.clearAll}
                  </button>
                )}
              </>
            )}
          </div>

          {/* 右侧：⛰ 时间筛选 + 含归档 + 复位 */}
          <div
            ref={headerPopoverButtonsRef}
            className="flex shrink-0 items-center gap-1.5"
          >
            {loading && (
              <Loader2
                className="h-3.5 w-3.5 animate-spin text-[var(--mote-text-muted)]"
                aria-label={copy.loadingLabel}
              />
            )}

            <button
              type="button"
              onClick={() =>
                setActivePopover((prev) => (prev === "time" ? null : "time"))
              }
              aria-expanded={activePopover === "time"}
              className={`inline-flex h-8 items-center gap-1.5 rounded-xl border px-2.5 text-[12px] transition-colors ${
                activePopover === "time" || hasTimeFilter
                  ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)] font-medium text-[var(--mote-text)]"
                  : "border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/70 text-[var(--mote-text-secondary)] hover:border-[var(--mote-border-strong)] hover:text-[var(--mote-text)]"
              }`}
            >
              <Mountain className="h-3.5 w-3.5" strokeWidth={1.8} />
              <span>{activeTimeBadge ?? copy.timeFilterBtn}</span>
            </button>

            <button
              type="button"
              onClick={onToggleIncludeArchived}
              aria-pressed={includeArchived}
              title={copy.showArchived}
              className={`inline-flex h-8 items-center gap-1 rounded-xl border px-2.5 text-[12px] transition-colors ${
                includeArchived
                  ? "border-[var(--mote-accent)]/50 bg-[var(--mote-accent-soft)] font-medium text-[var(--mote-accent)]"
                  : "border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/70 text-[var(--mote-text-secondary)] hover:border-[var(--mote-border-strong)] hover:text-[var(--mote-text)]"
              }`}
            >
              <Archive className="h-3.5 w-3.5" strokeWidth={1.75} />
              <span className="hidden xl:inline">{copy.showArchived}</span>
            </button>

            <button
              type="button"
              onClick={() => setResetSignal((n) => n + 1)}
              title={copy.graphResetView}
              className="inline-flex h-8 items-center gap-1 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/70 px-2.5 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:border-[var(--mote-border-strong)] hover:text-[var(--mote-text)]"
            >
              <RotateCcw className="h-3.5 w-3.5" strokeWidth={1.75} />
              <span className="hidden sm:inline">{copy.resetView}</span>
            </button>
          </div>
        </div>

        {/* 拖拽合并行内轻确认条 */}
        <AnimatePresence initial={false}>
          {pendingMerge && (
            <motion.div
              initial={reducedMotion ? false : { opacity: 0, height: 0 }}
              animate={{ opacity: 1, height: "auto" }}
              exit={reducedMotion ? undefined : { opacity: 0, height: 0 }}
              transition={{ duration: 0.16 }}
              className="overflow-hidden border-t border-[var(--mote-accent)]/25 bg-[var(--mote-accent-soft)]/70"
            >
              <div className="flex flex-wrap items-center justify-between gap-2.5 px-4 py-2">
                <div className="flex min-w-0 items-center gap-2 text-[12.5px]">
                  <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-[var(--mote-card-fresh)] text-[var(--mote-accent)] shadow-sm">
                    <GitMerge className="h-3.5 w-3.5" strokeWidth={1.9} />
                  </span>
                  <div className="min-w-0">
                    <p className="font-medium text-[var(--mote-text)]">
                      {copy.mergeConfirmTitle(pendingMerge.from, pendingMerge.target)}
                    </p>
                    <p className="text-[11px] text-[var(--mote-text-secondary)]">
                      {mergeError ?? copy.mergeConfirmHint(pendingMerge.target)}
                    </p>
                  </div>
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={merging}
                    onClick={() => {
                      setPendingMerge(null);
                      setMergeError(null);
                    }}
                    className="h-7 rounded-lg px-2.5 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-50"
                  >
                    {copy.cancelBtn}
                  </button>
                  <button
                    type="button"
                    disabled={merging}
                    onClick={() => void handleConfirmMerge()}
                    className="inline-flex h-7 items-center gap-1.5 rounded-lg bg-[var(--mote-accent)] px-3 text-[12px] font-medium text-[var(--mote-card-fresh)] transition-opacity hover:opacity-90 disabled:opacity-55"
                  >
                    {merging && <Loader2 className="h-3 w-3 animate-spin" />}
                    <span>{merging ? copy.mergingBtn : copy.mergeConfirmBtn}</span>
                  </button>
                </div>
              </div>
            </motion.div>
          )}
        </AnimatePresence>
      </header>

      {/* ========== 2. 主体分栏舞台：左自适应深空星海 × 右分栏星光瀑布 ========== */}
      <main className="relative flex min-h-0 flex-1 overflow-hidden">
        {/* 左侧：深空全息星海（随右侧星瀑开合平滑收缩并重新居中，绝不遮挡！） */}
        <section className="relative h-full min-w-0 flex-1 overflow-hidden">
          {!data && loading ? (
            <div className="flex h-full flex-col items-center justify-center gap-2.5 text-[var(--mote-text-muted)]">
              <Loader2 className="h-5 w-5 animate-spin" />
              <span className="text-[12.5px]">{copy.loadingLabel}</span>
            </div>
          ) : allStreams.length === 0 ? (
            <div className="flex h-full min-h-[340px] flex-col items-center justify-center gap-2.5 px-6 text-center">
              <span className="flex h-11 w-11 items-center justify-center rounded-2xl border border-[var(--mote-border)] bg-[var(--mote-surface)] text-[var(--mote-text-muted)]">
                <Compass className="h-5 w-5" strokeWidth={1.6} />
              </span>
              <h3 className="text-[14px] font-medium text-[var(--mote-text)]">
                {copy.emptyStreamsTitle}
              </h3>
              <p className="max-w-[320px] text-[12.5px] leading-relaxed text-[var(--mote-text-muted)]">
                {copy.emptyStreamsHint}
              </p>
            </div>
          ) : (
            <StreamConstellationGraph
              streams={visibleStreams}
              totalStreamCount={totalVisiblePoolCount}
              isTruncated={isTruncated}
              selectedTopics={selectedTopics}
              query={query}
              isFiltering={isFiltering}
              waterfallOpen={isFiltering}
              locale={locale}
              isDark={isDark}
              reducedMotion={reducedMotion}
              climbCutoffDate={climbCutoffDate}
              climbPlaying={climbPlaying}
              transferEffect={transferEffect}
              resetSignal={resetSignal}
              onToggleTopic={onToggleTopic}
              onTogglePin={onTogglePin}
              onRequestMerge={(from, target) => {
                setMergeError(null);
                setPendingMerge({ from, target });
              }}
            />
          )}

          {/* 顶部按需弹出时间筛选面板（平时收起释放 100% 空间） */}
          <div ref={popoverAreaRef}>
            <AnimatePresence>

              {activePopover === "time" && (
                <motion.section
                  key="time-popover"
                  initial={reducedMotion ? false : { opacity: 0, y: -10, scale: 0.98 }}
                  animate={{ opacity: 1, y: 0, scale: 1 }}
                  exit={reducedMotion ? undefined : { opacity: 0, y: -8, scale: 0.98 }}
                  transition={{ duration: 0.18, ease: [0.22, 1, 0.36, 1] }}
                  className="absolute top-3.5 left-1/2 z-30 w-[min(620px,calc(100%-28px))] -translate-x-1/2 rounded-2xl border border-[var(--mote-border-strong)] bg-[var(--mote-card-fresh)]/92 px-4 py-3 shadow-2xl backdrop-blur-2xl"
                >
                  {/* 第一行：一键快捷时间切片 */}
                  <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--mote-border)] pb-2.5">
                    <div className="flex flex-wrap items-center gap-1.5">
                      {(
                        [
                          { id: "all", label: copy.quickAll },
                          { id: "7d", label: copy.quick7d },
                          { id: "30d", label: copy.quick30d },
                          { id: "prevMonth", label: copy.quickPrevMonth },
                        ] as ReadonlyArray<{ id: QuickTimePreset; label: string }>
                      ).map((item) => {
                        const active =
                          activeQuickPreset === item.id && climbIndex === null;
                        return (
                          <button
                            key={item.id}
                            type="button"
                            onClick={() => handleQuickTimeClick(item.id)}
                            className={`h-7 rounded-xl border px-2.5 text-[11.5px] font-medium transition-colors ${
                              active
                                ? "border-[var(--mote-accent)] bg-[var(--mote-accent)] text-[var(--mote-card-fresh)]"
                                : "border-[var(--mote-border)] bg-[var(--mote-surface)]/80 text-[var(--mote-text-secondary)] hover:border-[var(--mote-border-strong)] hover:text-[var(--mote-text)]"
                            }`}
                          >
                            {item.label}
                          </button>
                        );
                      })}
                    </div>

                    <div className="flex items-center gap-1.5">
                      {hasTimeFilter && (
                        <button
                          type="button"
                          onClick={() => onTimeRangeChange(null, null)}
                          className="rounded-lg px-2 py-1 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                        >
                          {copy.climbClearSlice}
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => setActivePopover(null)}
                        aria-label="Close"
                        className="flex h-6 w-6 items-center justify-center rounded-lg text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                      >
                        <X className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  </div>

                  {/* 第二行：攀登回放控制 + 海拔读数 */}
                  <div className="mt-2.5 flex flex-wrap items-center justify-between gap-2 text-[11.5px]">
                    <div className="flex items-center gap-2.5">
                      <button
                        type="button"
                        disabled={timelinePoints.length === 0}
                        onClick={handleToggleClimbReplay}
                        className="inline-flex h-7 items-center gap-1.5 rounded-full bg-[var(--mote-accent)] px-3 text-[11.5px] font-medium text-[var(--mote-card-fresh)] transition-opacity hover:opacity-90 disabled:opacity-40"
                      >
                        {climbPlaying ? (
                          <Pause className="h-3 w-3" />
                        ) : (
                          <Play className="h-3 w-3" />
                        )}
                        <span>
                          {climbPlaying ? copy.climbPause : copy.climbPlay}
                        </span>
                      </button>
                      {currentClimbPoint && (
                        <>
                          <span className="font-mono text-[12.5px] font-semibold text-[var(--mote-text)]">
                            {currentClimbPoint.label}
                          </span>
                          <span className="font-mono text-[11px] text-[var(--mote-text-muted)]">
                            {copy.climbElevationLabel(
                              currentClimbPoint.cumulative_count,
                              litStarCount,
                              visibleStreams.length,
                            )}
                          </span>
                        </>
                      )}
                    </div>
                    <span className="hidden text-[11px] text-[var(--mote-text-muted)] sm:inline">
                      {copy.climbDragHint}
                    </span>
                  </div>

                  {/* 第三行：真实登山时间脊线 */}
                  <div className="mt-2">
                    {timelinePoints.length > 0 ? (
                      <TimelineElevationChart
                        points={timelinePoints}
                        since={since}
                        until={until}
                        climbIndex={climbIndex}
                        isDark={isDark}
                        onSelectRange={(nextSince, nextUntil) => {
                          setClimbPlaying(false);
                          setClimbIndex(null);
                          onTimeRangeChange(nextSince, nextUntil);
                        }}
                      />
                    ) : (
                      <div className="py-5 text-center text-[11.5px] text-[var(--mote-text-muted)]">
                        {copy.climbEmpty}
                      </div>
                    )}
                  </div>
                </motion.section>
              )}
            </AnimatePresence>
          </div>
        </section>

        {/* 右侧：自适应分栏「克制版星光瀑布」（独立区域，挤压左侧星海，绝不遮挡！） */}
        <aside
          aria-hidden={!isFiltering}
          style={{
            width: isFiltering ? "min(404px, 42vw)" : "0px",
            minWidth: isFiltering ? "340px" : "0px",
          }}
          className={`relative flex h-full shrink-0 flex-col overflow-hidden bg-[var(--mote-paper)] transition-[width,min-width,opacity,border-color] duration-300 ease-[cubic-bezier(0.22,1,0.36,1)] ${
            isFiltering
              ? "border-l border-[var(--mote-border-strong)] opacity-100"
              : "pointer-events-none border-l-0 opacity-0"
          }`}
        >
          {/* 5 层克制液态星光瀑布 Canvas 背景 */}
          <WaterfallBackdropCanvas
            open={isFiltering}
            colors={waterfallColors}
            isDark={isDark}
            reducedMotion={reducedMotion}
          />

          {/* 瀑布顶栏：标题 + 命中数 + 收起 */}
          <div className="relative z-10 flex shrink-0 items-center justify-between gap-2 bg-gradient-to-b from-[var(--mote-paper)]/92 via-[var(--mote-paper)]/65 to-transparent px-4 pt-3.5 pb-2.5">
            <div className="flex min-w-0 items-center gap-2">
              <span
                className="inline-flex h-2 w-2 shrink-0 rounded-full"
                style={{
                  backgroundColor: waterfallColors[0],
                  boxShadow: `0 0 8px ${waterfallColors[0]}`,
                }}
              />
              <h2 className="truncate text-[13.5px] font-semibold tracking-tight text-[var(--mote-text)]">
                {waterfallTitle}
              </h2>
              <span className="shrink-0 rounded-full border border-[var(--mote-accent)]/30 bg-[var(--mote-accent-soft)] px-2 py-0.5 font-mono text-[11px] text-[var(--mote-accent)]">
                {copy.waterfallNotesBadge(matchedNotes)}
              </span>
            </div>
            <button
              type="button"
              onClick={handleClearAll}
              title={copy.collapseWaterfall}
              className="inline-flex shrink-0 items-center gap-1 rounded-lg px-2 py-1 text-[11.5px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            >
              <span>{copy.collapseWaterfall}</span>
              <X className="h-3 w-3" />
            </button>
          </div>

          {/* 瀑布滚动笔记流：上半区精确命中 + 下半区语义兜底区 */}
          <div
            onClick={() => {
              if (armedTagKey || addingNoteId) {
                setArmedTagKey(null);
                setAddingNoteId(null);
                setAddTagQuery("");
              }
            }}
            className="mote-scroll relative z-10 flex-1 space-y-2.5 overflow-y-auto px-4 pt-1 pb-6"
          >
            {isFilterSyncing && previewNotes.length === 0 ? (
              <div className="space-y-2.5 pt-1">
                {[0, 1, 2].map((i) => (
                  <div
                    key={i}
                    className="h-[88px] animate-pulse rounded-xl border border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/70"
                  />
                ))}
              </div>
            ) : previewNotes.length === 0 ? (
              <div className="rounded-xl border border-dashed border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/75 px-4 py-8 text-center backdrop-blur-md">
                <p className="text-[12.5px] font-medium text-[var(--mote-text-secondary)]">
                  {copy.previewEmptyTitle}
                </p>
                <p className="mt-1 text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
                  {copy.previewEmptyHint}
                </p>
              </div>
            ) : (
              previewNotes.map((note) => (
                <WaterfallNoteCard
                  key={note.id}
                  note={note}
                  accentMain={waterfallColors[0]}
                  isDark={isDark}
                  allStreamNames={allStreamNames}
                  armedTagKey={armedTagKey}
                  isAdding={addingNoteId === note.id}
                  addTagQuery={addingNoteId === note.id ? addTagQuery : ""}
                  isBusy={updatingNoteId === note.id}
                  addTagComposingRef={addTagComposingRef}
                  copy={copy}
                  onOpen={() => onOpenNote(note.id)}
                  onArmTag={(key) => {
                    setAddingNoteId(null);
                    setAddTagQuery("");
                    setArmedTagKey((prev) => (prev === key ? null : key));
                  }}
                  onRemoveTag={(topic) => void handleRemoveNoteTopic(note, topic)}
                  onToggleAdd={() => {
                    setArmedTagKey(null);
                    setAddTagQuery("");
                    setAddingNoteId((prev) => (prev === note.id ? null : note.id));
                  }}
                  onCloseAdd={() => {
                    setAddingNoteId(null);
                    setAddTagQuery("");
                  }}
                  onAddQueryChange={setAddTagQuery}
                  onPickAddTopic={(topic) => void handleAddNoteTopic(note, topic)}
                />
              ))
            )}

            {/* 下半区：温和的可折叠语义兜底区「可能相关 · 未归入此组合（N 篇）」 */}
            {relatedNotes.length > 0 && (
              <div className="pt-2">
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    setRelatedExpanded((v) => !v);
                  }}
                  className="flex w-full items-center justify-between gap-2 rounded-xl border border-[var(--mote-border)]/80 bg-[var(--mote-surface)]/80 px-3 py-2 text-left transition-colors hover:border-[var(--mote-border-strong)]"
                >
                  <div className="flex min-w-0 items-center gap-1.5">
                    <Sparkles className="h-3.5 w-3.5 shrink-0 text-[var(--mote-accent)] opacity-80" />
                    <span className="truncate text-[11.5px] font-medium text-[var(--mote-text-secondary)]">
                      {copy.relatedSectionTitle(relatedNotes.length)}
                    </span>
                  </div>
                  {relatedExpanded ? (
                    <ChevronUp className="h-3.5 w-3.5 shrink-0 text-[var(--mote-text-muted)]" />
                  ) : (
                    <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--mote-text-muted)]" />
                  )}
                </button>

                <AnimatePresence initial={false}>
                  {relatedExpanded && (
                    <motion.div
                      initial={reducedMotion ? false : { opacity: 0, height: 0 }}
                      animate={{ opacity: 1, height: "auto" }}
                      exit={reducedMotion ? undefined : { opacity: 0, height: 0 }}
                      transition={{ duration: 0.16 }}
                      className="mt-2 space-y-2 overflow-hidden"
                    >
                      <p className="px-1 text-[10.5px] text-[var(--mote-text-muted)]">
                        {copy.relatedSectionHint}
                      </p>
                      {relatedNotes.map((note) => {
                        const targetTopic = selectedTopics[0] ?? null;
                        const canAdopt =
                          Boolean(targetTopic) &&
                          !(note.topics.length === 1 && note.topics[0] === targetTopic);
                        const isBusy = updatingNoteId === note.id;
                        return (
                          <article
                            key={note.id}
                            onClick={(e) => {
                              e.stopPropagation();
                              handleOpenRelatedNote(note);
                            }}
                            className="group relative cursor-pointer rounded-xl border border-dashed border-[var(--mote-border-strong)]/80 bg-[var(--mote-card-fresh)]/80 p-3 backdrop-blur-md transition-colors hover:border-[var(--mote-accent)]/60 hover:bg-[var(--mote-card-fresh)]"
                          >
                            <div className="flex items-start justify-between gap-2">
                              <h4 className="truncate text-[12.5px] font-medium text-[var(--mote-text)]">
                                {note.title.trim() || copy.untitledNote}
                              </h4>
                              <span className="shrink-0 font-mono text-[10.5px] text-[var(--mote-text-muted)]">
                                {formatRelativeTime(note.updated_at || note.created_at)}
                              </span>
                            </div>
                            {note.summary && (
                              <p className="mt-1 line-clamp-2 text-[11.5px] leading-relaxed text-[var(--mote-text-secondary)]">
                                {stripMarkdownPreview(note.summary)}
                              </p>
                            )}
                            <div className="mt-2 flex items-center justify-between gap-2">
                              <div className="flex min-w-0 flex-wrap items-center gap-1">
                                {note.topics.slice(0, 3).map((t) => (
                                  <span
                                    key={t}
                                    className="inline-flex items-center gap-1 rounded-md border border-[var(--mote-border)] bg-[var(--mote-surface)]/80 px-1.5 py-0.5 text-[10.5px] text-[var(--mote-text-muted)]"
                                  >
                                    <span
                                      className="h-1.5 w-1.5 rounded-full"
                                      style={{
                                        backgroundColor: getStreamSpectrumColor(
                                          t,
                                          isDark,
                                        ),
                                      }}
                                    />
                                    <span className="max-w-[90px] truncate">#{t}</span>
                                  </span>
                                ))}
                              </div>
                              {canAdopt && (
                                <button
                                  type="button"
                                  disabled={isBusy}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    void handleAdoptRelatedNote(note);
                                  }}
                                  className="shrink-0 rounded-lg border border-[var(--mote-accent)]/40 bg-[var(--mote-accent-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--mote-accent)] transition-colors hover:bg-[var(--mote-accent)] hover:text-[var(--mote-card-fresh)] disabled:opacity-50"
                                >
                                  {isBusy ? copy.adopting : copy.adoptIntoCombo}
                                </button>
                              )}
                            </div>
                          </article>
                        );
                      })}
                    </motion.div>
                  )}
                </AnimatePresence>
              </div>
            )}
          </div>

          {/* 底部主操作栏：选中单流或关键词时进入目标流，仅时间切片时进入全部笔记 */}
          <div className="relative z-10 flex shrink-0 items-center gap-2 border-t border-[var(--mote-border)] bg-[var(--mote-paper)]/92 px-4 py-3 backdrop-blur-md">
            <button
              type="button"
              onClick={() => onEnterStream(selectedTopics.slice(0, 1), query)}
              className="inline-flex h-9 flex-1 items-center justify-center gap-1.5 rounded-xl bg-[var(--mote-accent)] px-4 text-[12px] font-medium text-[var(--mote-card-fresh)] shadow-sm transition-opacity hover:opacity-92"
            >
              <span>
                {(selectedTopics.length > 0 || trimmedQuery.length > 0
                  ? copy.enterStreamBtn
                  : copy.enterAllBtn
                ).replace(/\s*→$/, "")}
              </span>
              <ArrowRight className="h-3.5 w-3.5" strokeWidth={2} />
            </button>
          </div>
        </aside>
      </main>
    </div>
  );
}

