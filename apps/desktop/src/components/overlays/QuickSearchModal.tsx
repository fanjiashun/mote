import { useEffect, useMemo, useRef, useState } from "react";
import { Command } from "cmdk";
import {
  Search,
  Sparkles,
  Copy,
  Plus,
  X,
  CheckSquare,
  Image as ImageIcon,
  Code2,
  Mic,
  Calendar,
  Hash,
  ChevronDown,
  Check,
  Pin,
  Layers,
} from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { moteApi } from "@/lib/moteApi";
import { formatRelativeTime, isImeComposing } from "@/lib/ime";
import { translate, useI18n } from "@/i18n";
import {
  getParsedQueryTopics,
  getViewTopics,
  normalizeTopicList,
  type AskNotesResponse,
  type NoteKind,
  type ParsedNaturalQuery,
  type SearchHit,
} from "@/types/mote";

interface SearchScopeOption {
  kind: "all" | "topic";
  name: string;
  count: number;
  pinned: boolean;
  archived: boolean;
}

interface QuickSearchFilters {
  hasTodo: boolean;
  meetingOnly: boolean;
  hasImage: boolean;
  hasCode: boolean;
}

const EMPTY_SEARCH_FILTERS: QuickSearchFilters = {
  hasTodo: false,
  meetingOnly: false,
  hasImage: false,
  hasCode: false,
};

const VALID_NOTE_KINDS: ReadonlySet<NoteKind> = new Set([
  "note",
  "meeting",
  "todo",
  "idea",
  "reference",
]);

function normalizeNoteKindHint(kind?: string | null): NoteKind | null {
  if (!kind) return null;
  const cleaned = kind.trim().toLowerCase() as NoteKind;
  return VALID_NOTE_KINDS.has(cleaned) ? cleaned : null;
}

function hasStructuredIntent(parsed?: ParsedNaturalQuery | null): boolean {
  if (!parsed) return false;
  const parsedTopics = getParsedQueryTopics(parsed);
  return Boolean(
    parsed.time_label ||
      parsedTopics.length > 0 ||
      parsed.note_kind_hint ||
      parsed.has_todo,
  );
}

function formatNoteKindLabel(kind: string): string {
  const normalized = normalizeNoteKindHint(kind);
  switch (normalized) {
    case "meeting":
      return translate("noteKind.meeting");
    case "todo":
      return translate("noteKind.todo");
    case "idea":
      return translate("noteKind.idea");
    case "reference":
      return translate("noteKind.reference");
    case "note":
      return translate("noteKind.note");
    default:
      return kind;
  }
}

export function QuickSearchModal() {
  const { t } = useI18n();
  const open = useMoteStore((s) => s.quickSearchOpen);
  const taxonomy = useMoteStore((s) => s.taxonomy);
  const pinnedStreams = useMoteStore((s) => s.config?.pinned_streams ?? []);
  const setOpen = useMoteStore((s) => s.setQuickSearchOpen);
  const selectNote = useMoteStore((s) => s.selectNote);
  const createNewNote = useMoteStore((s) => s.createNewNote);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [mode, setMode] = useState<"search" | "ask">("search");
  const [query, setQuery] = useState("");
  const [committedQuery, setCommittedQuery] = useState("");
  const [selectedTopics, setSelectedTopics] = useState<string[]>([]);
  const [scopeOpen, setScopeOpen] = useState(false);
  const [scopeFilter, setScopeFilter] = useState("");
  const [scopeActiveIdx, setScopeActiveIdx] = useState(0);
  const [filters, setFilters] = useState<QuickSearchFilters>(EMPTY_SEARCH_FILTERS);
  const [parsedQuery, setParsedQuery] = useState<ParsedNaturalQuery | null>(null);
  const [ignoreParsedIntent, setIgnoreParsedIntent] = useState(false);
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [selectedIndex, setSelectedIndex] = useState(0);

  // 问笔记模式状态（含取消序号与错误反馈）
  const [askLoading, setAskLoading] = useState(false);
  const [askResult, setAskResult] = useState<AskNotesResponse | null>(null);
  const [askError, setAskError] = useState<string | null>(null);

  const inputRef = useRef<HTMLInputElement | null>(null);
  const scopeRef = useRef<HTMLDivElement | null>(null);
  const scopeFilterInputRef = useRef<HTMLInputElement | null>(null);
  const scopeItemRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const itemRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const keywordTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const hybridTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const parseTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const parseSeqRef = useRef(0);
  const composingRef = useRef(false);
  const askSeqRef = useRef(0);

  // 打开时聚焦、继承当前瀑布流上下文并重置初始状态；关闭时取消在途问答并重置 IME 组合态
  useEffect(() => {
    if (!open) {
      composingRef.current = false;
      askSeqRef.current += 1;
      parseSeqRef.current += 1;
      setAskLoading(false);
      setScopeOpen(false);
      setScopeFilter("");
      return;
    }
    composingRef.current = false;
    const state = useMoteStore.getState();
    let initialTopics: string[] = [];
    if (state.quickSearchInitialTopics !== null) {
      initialTopics = normalizeTopicList(state.quickSearchInitialTopics).slice(0, 1);
    } else if (!state.settingsOpen) {
      if (state.view.kind === "topic") {
        initialTopics = getViewTopics(state.view).slice(0, 1);
      } else if (
        state.view.kind === "explorer" &&
        state.explorerSelectedTopics.length > 0
      ) {
        initialTopics = normalizeTopicList(state.explorerSelectedTopics).slice(0, 1);
      }
    }
    setSelectedTopics(initialTopics);
    setScopeOpen(false);
    setScopeFilter("");
    setScopeActiveIdx(0);
    setMode("search");
    setFilters(EMPTY_SEARCH_FILTERS);
    setParsedQuery(null);
    setIgnoreParsedIntent(false);
    setSelectedIndex(0);
    setAskResult(null);
    setAskError(null);
    setCommittedQuery(query);
    requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  // 构建瀑布流范围可选项（全部 + 置顶流 + 活跃流 + 归档流 + 当前已选兜底）
  const allScopeOptions = useMemo<SearchScopeOption[]>(() => {
    const list: SearchScopeOption[] = [
      {
        kind: "all",
        name: t("common.all"),
        count: taxonomy?.total_notes ?? 0,
        pinned: false,
        archived: false,
      },
    ];

    const countMap = new Map<string, number>();
    const archivedSet = new Set<string>();
    for (const item of taxonomy?.active_topics ?? []) {
      countMap.set(item.name, item.note_count);
    }
    for (const item of taxonomy?.archived_topics ?? []) {
      countMap.set(item.name, item.note_count);
      archivedSet.add(item.name);
    }

    const seen = new Set<string>();
    for (const name of pinnedStreams) {
      if (seen.has(name)) continue;
      seen.add(name);
      list.push({
        kind: "topic",
        name,
        count: countMap.get(name) ?? 0,
        pinned: true,
        archived: archivedSet.has(name),
      });
    }

    const activeSorted = [...(taxonomy?.active_topics ?? [])].sort((a, b) => {
      const cmp = (b.last_updated ?? "").localeCompare(a.last_updated ?? "");
      return cmp !== 0 ? cmp : b.note_count - a.note_count;
    });
    for (const item of activeSorted) {
      if (seen.has(item.name)) continue;
      seen.add(item.name);
      list.push({
        kind: "topic",
        name: item.name,
        count: item.note_count,
        pinned: false,
        archived: false,
      });
    }

    const archivedSorted = [...(taxonomy?.archived_topics ?? [])].sort(
      (a, b) => b.note_count - a.note_count,
    );
    for (const item of archivedSorted) {
      if (seen.has(item.name)) continue;
      seen.add(item.name);
      list.push({
        kind: "topic",
        name: item.name,
        count: item.note_count,
        pinned: false,
        archived: true,
      });
    }

    for (const tp of selectedTopics) {
      if (seen.has(tp)) continue;
      seen.add(tp);
      list.push({
        kind: "topic",
        name: tp,
        count: countMap.get(tp) ?? 0,
        pinned: false,
        archived: archivedSet.has(tp),
      });
    }

    return list;
  }, [taxonomy, pinnedStreams, selectedTopics, t]);

  const filteredScopeOptions = useMemo(() => {
    const q = scopeFilter.trim().toLowerCase();
    if (!q) return allScopeOptions;
    return allScopeOptions.filter((opt) => {
      if (opt.kind === "all") {
        return (
          opt.name.toLowerCase().includes(q) ||
          "all".includes(q) ||
          "全部".includes(q)
        );
      }
      return opt.name.toLowerCase().includes(q);
    });
  }, [allScopeOptions, scopeFilter]);

  // 打开瀑布流范围下拉时聚焦过滤输入框并高亮当前选项
  useEffect(() => {
    if (!scopeOpen) {
      setScopeFilter("");
      return;
    }
    const idx = allScopeOptions.findIndex((opt) =>
      opt.kind === "all"
        ? selectedTopics.length === 0
        : selectedTopics.length === 1 && selectedTopics[0] === opt.name,
    );
    setScopeActiveIdx(idx >= 0 ? idx : 0);
    requestAnimationFrame(() => {
      scopeFilterInputRef.current?.focus();
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [scopeOpen]);

  useEffect(() => {
    if (!scopeOpen) return;
    scopeItemRefs.current.length = filteredScopeOptions.length;
    scopeItemRefs.current[scopeActiveIdx]?.scrollIntoView({ block: "nearest" });
  }, [scopeOpen, scopeActiveIdx, filteredScopeOptions.length]);

  // 点击外部收起瀑布流范围下拉
  useEffect(() => {
    if (!scopeOpen) return;
    const onDocDown = (e: MouseEvent) => {
      if (scopeRef.current && !scopeRef.current.contains(e.target as Node)) {
        setScopeOpen(false);
      }
    };
    document.addEventListener("mousedown", onDocDown);
    return () => document.removeEventListener("mousedown", onDocDown);
  }, [scopeOpen]);

  const applyScopeTopics = (nextTopics: string[]) => {
    const cleaned = normalizeTopicList(nextTopics).slice(0, 1);
    setSelectedTopics(cleaned);
    setScopeOpen(false);
    setScopeFilter("");
    setSelectedIndex(0);
    // 切换范围后清空旧问答结果并取消在途问答，避免跨流串答
    askSeqRef.current += 1;
    setAskLoading(false);
    setAskResult(null);
    setAskError(null);
    requestAnimationFrame(() => {
      inputRef.current?.focus();
    });
  };

  // 搜索模式自然语言轻量意图解析（>= 3 字防抖 + seq 竞态保护）
  useEffect(() => {
    if (parseTimerRef.current) {
      clearTimeout(parseTimerRef.current);
      parseTimerRef.current = null;
    }
    setIgnoreParsedIntent(false);
    const trimmed = committedQuery.trim();
    if (!open || mode !== "search" || trimmed.length < 3) {
      parseSeqRef.current += 1;
      setParsedQuery(null);
      return;
    }

    const seq = ++parseSeqRef.current;
    parseTimerRef.current = setTimeout(() => {
      void moteApi
        .parseNaturalQuery(trimmed)
        .then((res) => {
          if (seq !== parseSeqRef.current) return;
          setParsedQuery(hasStructuredIntent(res) ? res : null);
        })
        .catch(() => {
          if (seq === parseSeqRef.current) setParsedQuery(null);
        });
    }, 100);

    return () => {
      if (parseTimerRef.current) {
        clearTimeout(parseTimerRef.current);
        parseTimerRef.current = null;
      }
    };
  }, [open, mode, committedQuery]);

  // 全局 Escape 关闭（优先收起范围下拉，严格拦截中文 IME）
  useEffect(() => {
    if (!open) return;
    const onGlobalKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape") {
        e.preventDefault();
        if (scopeOpen) {
          setScopeOpen(false);
          requestAnimationFrame(() => inputRef.current?.focus());
        } else {
          setOpen(false);
        }
      }
    };
    window.addEventListener("keydown", onGlobalKeyDown);
    return () => window.removeEventListener("keydown", onGlobalKeyDown);
  }, [open, scopeOpen, setOpen]);

  const activeParsedIntent =
    !ignoreParsedIntent &&
    parsedQuery &&
    parsedQuery.raw_query.trim() === committedQuery.trim() &&
    hasStructuredIntent(parsedQuery)
      ? parsedQuery
      : null;

  const activeIntentTopics = useMemo(
    () => getParsedQueryTopics(activeParsedIntent),
    [activeParsedIntent],
  );

  const hasExplicitScope = selectedTopics.length > 0;
  const hasIgnoredIntentTopics = useMemo(
    () =>
      hasExplicitScope &&
      activeIntentTopics.some((tp) => !selectedTopics.includes(tp)),
    [hasExplicitScope, activeIntentTopics, selectedTopics],
  );
  // 单流极简原则：显式选中单流范围时，绝不把自然语言解析出的其他流名拼成多流 AND 交集（否则恒返 0 结果）
  const effectiveTopics = useMemo(
    () => (hasExplicitScope ? selectedTopics.slice(0, 1) : activeIntentTopics.slice(0, 1)),
    [hasExplicitScope, selectedTopics, activeIntentTopics],
  );
  const showParsedIntentBar = useMemo(() => {
    if (!activeParsedIntent) return false;
    const extraIntentTopics = hasExplicitScope ? [] : activeIntentTopics;
    return Boolean(
      activeParsedIntent.time_label ||
        extraIntentTopics.length > 0 ||
        activeParsedIntent.note_kind_hint ||
        activeParsedIntent.has_todo,
    );
  }, [activeParsedIntent, activeIntentTopics, hasExplicitScope]);

  const { exactHits, softHits, orderedHits } = useMemo(() => {
    const exact: SearchHit[] = [];
    const soft: SearchHit[] = [];
    for (const hit of hits) {
      if (hit.soft_matched) {
        soft.push(hit);
      } else {
        exact.push(hit);
      }
    }
    return {
      exactHits: exact,
      softHits: soft,
      orderedHits: [...exact, ...soft],
    };
  }, [hits]);

  // 双阶段无感混合搜索：80ms keyword 轻防抖 + 180ms hybrid 语义增强，单调保护绝不被慢 keyword 倒退覆盖
  useEffect(() => {
    if (!open || mode !== "search") return;

    let cancelled = false;
    let hybridResolved = false;
    if (keywordTimerRef.current) clearTimeout(keywordTimerRef.current);
    if (hybridTimerRef.current) clearTimeout(hybridTimerRef.current);

    const trimmed = committedQuery.trim();
    const intent = activeParsedIntent;
    const effectiveNoteKind: NoteKind | null = filters.meetingOnly
      ? "meeting"
      : normalizeNoteKindHint(intent?.note_kind_hint);
    const effectiveQuery = intent
      ? hasIgnoredIntentTopics
        ? trimmed
        : intent.semantic_query.trim()
      : trimmed;
    const buildParams = (searchMode: "keyword" | "hybrid") => ({
      query: effectiveQuery,
      topic: effectiveTopics.length === 1 ? effectiveTopics[0] : null,
      topics: effectiveTopics.length > 0 ? effectiveTopics : null,
      softTopics: hasExplicitScope
        ? false
        : activeIntentTopics.length > 0
          ? true
          : null,
      noteKind: effectiveNoteKind,
      since: intent?.since ?? null,
      until: intent?.until ?? null,
      hasTodo: filters.hasTodo || Boolean(intent?.has_todo) ? true : null,
      hasImage: filters.hasImage ? true : null,
      hasCode: filters.hasCode ? true : null,
      limit: 24,
      mode: searchMode,
    });

    const runKeyword = () => {
      void moteApi
        .searchNotes(buildParams("keyword"))
        .then((fastHits) => {
          if (cancelled || hybridResolved) return;
          setHits(fastHits);
          setSelectedIndex(0);
        })
        .catch(() => {
          // 搜索偶发异常静默忽略，避免 unhandled rejection
        });
    };

    if (effectiveQuery.length === 0 && (hasExplicitScope || activeIntentTopics.length === 0)) {
      runKeyword();
    } else {
      keywordTimerRef.current = setTimeout(runKeyword, effectiveQuery.length === 0 ? 0 : 80);
      hybridTimerRef.current = setTimeout(() => {
        void moteApi
          .searchNotes(buildParams("hybrid"))
          .then((hybridHits) => {
            if (cancelled) return;
            hybridResolved = true;
            setHits(hybridHits);
          })
          .catch(() => {
            // hybrid 失败时保留 keyword 结果
          });
      }, 180);
    }

    return () => {
      cancelled = true;
      if (keywordTimerRef.current) clearTimeout(keywordTimerRef.current);
      if (hybridTimerRef.current) clearTimeout(hybridTimerRef.current);
    };
  }, [
    open,
    mode,
    committedQuery,
    activeParsedIntent,
    activeIntentTopics,
    hasExplicitScope,
    hasIgnoredIntentTopics,
    effectiveTopics,
    filters.hasTodo,
    filters.meetingOnly,
    filters.hasImage,
    filters.hasCode,
  ]);

  const safeSelectedIndex =
    orderedHits.length > 0 ? Math.min(selectedIndex, orderedHits.length - 1) : 0;

  // 键盘上下导航时确保高亮项在可视区
  useEffect(() => {
    itemRefs.current.length = orderedHits.length;
    itemRefs.current[safeSelectedIndex]?.scrollIntoView({ block: "nearest" });
  }, [safeSelectedIndex, orderedHits.length]);

  const activeHit = orderedHits[safeSelectedIndex] ?? null;

  // 直接调用 selectNote 一步锚定定位，消除先 setView({kind:"all"}) 再 selectNote 的双倍冗余 IPC
  const handleOpenNote = async (noteId: string) => {
    setOpen(false);
    await selectNote(noteId, false);
  };

  // 单流极简原则：点击搜索命中直接跳转原文，不再隐式给已有流笔记追加第二/第三流
  const handleOpenHit = async (hit: SearchHit) => {
    await handleOpenNote(hit.note.id);
  };

  const handleCreateFromQuery = async () => {
    const titleText = query.trim();
    setOpen(false);
    await createNewNote("", {
      title: titleText || null,
      topics: selectedTopics.length > 0 ? selectedTopics : null,
      openFocus: true,
    });
  };

  const handleAskSubmit = async () => {
    const q = query.trim();
    if (!q || askLoading) return;
    const seq = ++askSeqRef.current;
    setAskLoading(true);
    setAskError(null);
    try {
      const res = await moteApi.askNotes(
        q,
        5,
        selectedTopics.length > 0 ? selectedTopics : null,
      );
      if (seq !== askSeqRef.current) return;
      setAskResult(res);
    } catch (err) {
      if (seq !== askSeqRef.current) return;
      const msg = err instanceof Error ? err.message : String(err);
      setAskError(msg || t("search.askFailedFallback"));
    } finally {
      if (seq === askSeqRef.current) {
        setAskLoading(false);
      }
    }
  };

  const handleCopyActiveNote = async () => {
    if (!activeHit) return;
    try {
      const full = await moteApi.getNote(activeHit.note.id);
      await navigator.clipboard.writeText(full.body);
      showNotice(t("search.copiedBody"));
    } catch {
      showNotice(t("search.copyFailed"));
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (isImeComposing(e)) return;
    if (scopeOpen) return;

    if (e.key === "Escape") {
      e.preventDefault();
      setOpen(false);
      return;
    }

    if (
      e.key === "Backspace" &&
      selectedTopics.length > 0 &&
      query.length === 0 &&
      document.activeElement === inputRef.current
    ) {
      e.preventDefault();
      applyScopeTopics([]);
      return;
    }

    if (e.key === "Tab") {
      e.preventDefault();
      setMode((m) => (m === "search" ? "ask" : "search"));
      return;
    }

    if (mode === "ask") {
      if (e.key === "Enter") {
        e.preventDefault();
        void handleAskSubmit();
      }
      return;
    }

    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (orderedHits.length > 0) {
        setSelectedIndex((i) => (i + 1) % orderedHits.length);
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (orderedHits.length > 0) {
        setSelectedIndex((i) => (i - 1 + orderedHits.length) % orderedHits.length);
      }
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (activeHit) {
        void handleOpenHit(activeHit);
      } else if (query.trim().length > 0) {
        void handleCreateFromQuery();
      }
    } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "c") {
      const selText = window.getSelection()?.toString() ?? "";
      if (!selText && activeHit) {
        e.preventDefault();
        void handleCopyActiveNote();
      }
    }
  };

  if (!open) return null;

  const hasActiveFilters =
    filters.hasTodo ||
    filters.meetingOnly ||
    filters.hasImage ||
    filters.hasCode;

  const toggleFilter = (key: keyof QuickSearchFilters) => {
    setFilters((prev) => ({ ...prev, [key]: !prev[key] }));
    setSelectedIndex(0);
    inputRef.current?.focus();
  };

  const highlightQuery =
    activeParsedIntent && !hasIgnoredIntentTopics
      ? activeParsedIntent.semantic_query
      : committedQuery;

  const renderHitRow = (hit: SearchHit, globalIdx: number, isSoft: boolean) => {
    const active = globalIdx === safeSelectedIndex;
    const snippetText = hit.snippet.trim();
    const showSnippet =
      snippetText.length > 0 && snippetText !== hit.note.title.trim();
    return (
      <button
        key={hit.note.id}
        ref={(el) => {
          itemRefs.current[globalIdx] = el;
        }}
        type="button"
        onMouseEnter={() => setSelectedIndex(globalIdx)}
        onClick={() => void handleOpenHit(hit)}
        className={`flex w-full flex-col rounded-xl px-3 py-2 text-left transition-colors ${
          active
            ? "bg-[var(--mote-active)]"
            : "hover:bg-[var(--mote-hover)]"
        }`}
      >
        <div className="flex items-baseline justify-between gap-2.5">
          <span
            className={`min-w-0 flex-1 truncate text-[13.5px] font-medium ${
              isSoft ? "text-[var(--mote-text)]/90" : "text-[var(--mote-text)]"
            }`}
          >
            <HighlightText text={hit.note.title} query={highlightQuery} />
          </span>
          {isSoft && (
            <span className="shrink-0 rounded-md border border-[var(--mote-border)] bg-[var(--mote-paper)] px-1.5 py-0.2 text-[10px] font-normal text-[var(--mote-text-muted)]">
              {t("search.softMatchedBadge")}
            </span>
          )}
          <span className="shrink-0 text-[11px] tabular-nums text-[var(--mote-text-muted)]">
            {formatRelativeTime(hit.note.updated_at)}
          </span>
        </div>
        {showSnippet && (
          <p className="mt-0.5 truncate text-[12px] text-[var(--mote-text-secondary)]">
            <HighlightText text={snippetText} query={highlightQuery} />
          </p>
        )}
      </button>
    );
  };

  const scopeFullLabel = selectedTopics[0] ?? "";
  const scopeShortLabel = selectedTopics[0] ?? t("common.all");

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/22 px-4 pt-[12vh] backdrop-blur-[2px]"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) setOpen(false);
      }}
      role="dialog"
      aria-modal="true"
      aria-label={t("search.aria")}
    >
      <Command
        shouldFilter={false}
        onKeyDown={handleKeyDown}
        className="anim-qc-enter relative flex max-h-[min(460px,68vh)] w-full max-w-[560px] flex-col rounded-2xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] shadow-[var(--mote-shadow-float)] backdrop-blur-2xl"
      >
        {/* 极简搜索输入栏（前置瀑布流范围选择器） */}
        <div className="flex items-center gap-2 rounded-t-2xl border-b border-[var(--mote-border)] px-3.5 py-2.5">
          {mode === "search" ? (
            <Search className="h-4 w-4 shrink-0 text-[var(--mote-text-muted)]" />
          ) : (
            <Sparkles className="h-4 w-4 shrink-0 text-[var(--mote-accent)]" />
          )}

          {/* 瀑布流范围选择器：可先选瀑布流，也可一键切回「全部」 */}
          <div className="relative shrink-0" ref={scopeRef}>
            {selectedTopics.length > 0 ? (
              <div
                className="inline-flex h-[26px] max-w-[180px] items-center rounded-lg border border-[var(--mote-accent)]/35 bg-[var(--mote-accent-soft)]/80 text-[12px] font-medium text-[var(--mote-accent)]"
                title={scopeFullLabel}
              >
                <button
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => setScopeOpen((o) => !o)}
                  aria-haspopup="listbox"
                  aria-expanded={scopeOpen}
                  aria-label={t("search.scopeChangeAria", { scope: scopeFullLabel })}
                  className="flex h-full min-w-0 items-center gap-1 rounded-l-lg pl-2 pr-1 transition-colors hover:bg-[var(--mote-accent)]/10"
                >
                  <Hash className="h-3 w-3 shrink-0 opacity-80" strokeWidth={2} />
                  <span className="truncate">{scopeShortLabel}</span>
                  <ChevronDown
                    className={`h-3 w-3 shrink-0 opacity-75 transition-transform duration-150 ${
                      scopeOpen ? "rotate-180" : ""
                    }`}
                    strokeWidth={1.8}
                  />
                </button>
                <button
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => applyScopeTopics([])}
                  title={t("search.resetScopeToAll")}
                  aria-label={t("search.resetScopeToAll")}
                  className="flex h-full w-[22px] shrink-0 items-center justify-center rounded-r-lg border-l border-[var(--mote-accent)]/20 text-[var(--mote-accent)]/75 transition-colors hover:bg-[var(--mote-accent)]/15 hover:text-[var(--mote-accent)]"
                >
                  <X className="h-3 w-3" strokeWidth={2} />
                </button>
              </div>
            ) : (
              <button
                type="button"
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => setScopeOpen((o) => !o)}
                title={t("search.scopeTooltip")}
                aria-haspopup="listbox"
                aria-expanded={scopeOpen}
                className={`inline-flex h-[26px] items-center gap-1 rounded-lg border px-2 text-[12px] transition-colors ${
                  scopeOpen
                    ? "border-[var(--mote-accent)]/45 bg-[var(--mote-accent-soft)]/70 font-medium text-[var(--mote-accent)]"
                    : "border-[var(--mote-border)] bg-[var(--mote-paper)]/70 text-[var(--mote-text-secondary)] hover:border-[var(--mote-border-strong)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                }`}
              >
                <span>{t("common.all")}</span>
                <ChevronDown
                  className={`h-3 w-3 opacity-70 transition-transform duration-150 ${
                    scopeOpen ? "rotate-180" : ""
                  }`}
                  strokeWidth={1.8}
                />
              </button>
            )}

            {scopeOpen && (
              <div
                role="listbox"
                aria-label={t("search.scopeMenuAria")}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === "Escape") {
                    e.preventDefault();
                    e.stopPropagation();
                    setScopeOpen(false);
                    requestAnimationFrame(() => inputRef.current?.focus());
                    return;
                  }
                  if (e.key === "ArrowDown") {
                    e.preventDefault();
                    e.stopPropagation();
                    if (filteredScopeOptions.length > 0) {
                      setScopeActiveIdx((i) => (i + 1) % filteredScopeOptions.length);
                    }
                    return;
                  }
                  if (e.key === "ArrowUp") {
                    e.preventDefault();
                    e.stopPropagation();
                    if (filteredScopeOptions.length > 0) {
                      setScopeActiveIdx(
                        (i) =>
                          (i - 1 + filteredScopeOptions.length) %
                          filteredScopeOptions.length,
                      );
                    }
                    return;
                  }
                  if (e.key === "Enter") {
                    e.preventDefault();
                    e.stopPropagation();
                    const picked = filteredScopeOptions[scopeActiveIdx];
                    if (picked) {
                      applyScopeTopics(picked.kind === "all" ? [] : [picked.name]);
                    }
                    return;
                  }
                  if (e.key === "Tab") {
                    e.preventDefault();
                    e.stopPropagation();
                  }
                }}
                className="anim-qc-enter absolute left-0 top-[calc(100%+6px)] z-50 w-60 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] p-1.5 shadow-[var(--mote-shadow-float)]"
              >
                <input
                  ref={scopeFilterInputRef}
                  type="text"
                  value={scopeFilter}
                  onChange={(e) => {
                    setScopeFilter(e.target.value);
                    setScopeActiveIdx(0);
                  }}
                  placeholder={t("search.scopeFilterPlaceholder")}
                  className="mb-1.5 h-7 w-full rounded-lg border border-[var(--mote-border)] bg-[var(--mote-paper)] px-2 text-[12px] text-[var(--mote-text)] outline-none placeholder:text-[var(--mote-text-muted)] focus:border-[var(--mote-accent)]"
                />
                <div className="mote-scroll max-h-60 space-y-0.5 overflow-y-auto">
                  {filteredScopeOptions.length === 0 ? (
                    <p className="px-2 py-3 text-center text-[11.5px] text-[var(--mote-text-muted)]">
                      {t("search.scopeFilterEmpty")}
                    </p>
                  ) : (
                    filteredScopeOptions.map((opt, idx) => {
                      const isSelected =
                        opt.kind === "all"
                          ? selectedTopics.length === 0
                          : selectedTopics.includes(opt.name);
                      const isHighlighted = idx === scopeActiveIdx;
                      const showDividerAfterAll =
                        !scopeFilter.trim() &&
                        idx === 1 &&
                        filteredScopeOptions[0]?.kind === "all";
                      return (
                        <div key={opt.kind === "all" ? "__all__" : opt.name}>
                          {showDividerAfterAll && (
                            <div className="my-1 h-px bg-[var(--mote-border)]" />
                          )}
                          <button
                            ref={(el) => {
                              scopeItemRefs.current[idx] = el;
                            }}
                            type="button"
                            role="option"
                            aria-selected={isSelected}
                            onMouseEnter={() => setScopeActiveIdx(idx)}
                            onMouseDown={(e) => e.preventDefault()}
                            onClick={() =>
                              applyScopeTopics(
                                opt.kind === "all" ? [] : [opt.name],
                              )
                            }
                            className={`flex w-full items-center justify-between gap-2 rounded-lg px-2 py-1.5 text-left text-[12.5px] transition-colors ${
                              isHighlighted
                                ? "bg-[var(--mote-hover)] text-[var(--mote-text)]"
                                : "text-[var(--mote-text)]"
                            }`}
                          >
                            <span className="flex min-w-0 flex-1 items-center gap-1.5">
                              <span className="flex h-3.5 w-3.5 shrink-0 items-center justify-center">
                                {isSelected ? (
                                  <Check className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
                                ) : opt.kind === "all" ? (
                                  <Layers
                                    className="h-3 w-3 text-[var(--mote-text-muted)]"
                                    strokeWidth={1.8}
                                  />
                                ) : (
                                  <Hash
                                    className={`h-3 w-3 ${
                                      opt.archived
                                        ? "text-[var(--mote-text-muted)]/60"
                                        : "text-[var(--mote-text-muted)]"
                                    }`}
                                    strokeWidth={1.8}
                                  />
                                )}
                              </span>
                              <span
                                className={`truncate ${
                                  isSelected
                                    ? "font-medium text-[var(--mote-accent)]"
                                    : opt.archived
                                      ? "text-[var(--mote-text-muted)]"
                                      : ""
                                }`}
                              >
                                {opt.name}
                              </span>
                              {opt.pinned && (
                                <Pin
                                  className="h-2.5 w-2.5 shrink-0 text-[var(--mote-accent)]/70"
                                  strokeWidth={1.8}
                                />
                              )}
                            </span>
                            <span className="shrink-0 text-[11px] tabular-nums text-[var(--mote-text-muted)]">
                              {opt.count}
                            </span>
                          </button>
                        </div>
                      );
                    })
                  )}
                </div>
              </div>
            )}
          </div>

          <Command.Input
            ref={inputRef}
            value={query}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={(e) => {
              composingRef.current = false;
              const val = e.currentTarget.value;
              setQuery(val);
              setCommittedQuery(val);
            }}
            onValueChange={(val) => {
              setQuery(val);
              if (mode === "ask") {
                askSeqRef.current += 1;
                setAskLoading(false);
                setAskError(null);
              }
              if (!composingRef.current) {
                setCommittedQuery(val);
              }
            }}
            placeholder={
              mode === "search"
                ? hasExplicitScope
                  ? t("search.placeholderSearchInScope", { scope: scopeFullLabel })
                  : t("search.placeholderSearch")
                : hasExplicitScope
                  ? t("search.placeholderAskInScope", { scope: scopeFullLabel })
                  : t("search.placeholderAsk")
            }
            className="min-w-0 flex-1 bg-transparent text-[14px] text-[var(--mote-text)] placeholder:text-[var(--mote-text-muted)] focus:outline-none"
          />

          {query.length > 0 && (
            <button
              type="button"
              onClick={() => {
                setQuery("");
                setCommittedQuery("");
                setParsedQuery(null);
                setIgnoreParsedIntent(false);
                parseSeqRef.current += 1;
                askSeqRef.current += 1;
                setAskLoading(false);
                setAskError(null);
                inputRef.current?.focus();
              }}
              className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          )}

          <button
            type="button"
            onClick={() => setMode((m) => (m === "search" ? "ask" : "search"))}
            title="Tab"
            className={`flex shrink-0 items-center gap-1 rounded-lg px-2 py-1 text-[11.5px] transition-colors ${
              mode === "ask"
                ? "bg-[var(--mote-accent-soft)] font-medium text-[var(--mote-accent)]"
                : "text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            }`}
          >
            <Sparkles className="h-3 w-3" />
            <span>{mode === "ask" ? t("search.asking") : t("search.ask")}</span>
          </button>
        </div>

        {/* 搜索模式轻筛选条（会议纪要 / 待办 / 图片 / 代码） */}
        {mode === "search" && (
          <div className="flex flex-wrap items-center gap-1 border-b border-[var(--mote-border)]/70 px-3.5 py-2">
            <SearchFilterChip
              active={filters.meetingOnly}
              icon={<Mic className="h-3 w-3 shrink-0" strokeWidth={1.8} />}
              label={t("filter.meeting")}
              onClick={() => toggleFilter("meetingOnly")}
            />
            <SearchFilterChip
              active={filters.hasTodo}
              icon={<CheckSquare className="h-3 w-3 shrink-0" strokeWidth={1.8} />}
              label={t("filter.todo")}
              onClick={() => toggleFilter("hasTodo")}
            />
            <SearchFilterChip
              active={filters.hasImage}
              icon={<ImageIcon className="h-3 w-3 shrink-0" strokeWidth={1.8} />}
              label={t("filter.image")}
              onClick={() => toggleFilter("hasImage")}
            />
            <SearchFilterChip
              active={filters.hasCode}
              icon={<Code2 className="h-3 w-3 shrink-0" strokeWidth={1.8} />}
              label={t("filter.code")}
              onClick={() => toggleFilter("hasCode")}
            />

            {hasActiveFilters && (
              <button
                type="button"
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => {
                  setFilters(EMPTY_SEARCH_FILTERS);
                  setSelectedIndex(0);
                  inputRef.current?.focus();
                }}
                className="ml-auto rounded-md px-1.5 py-0.5 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
              >
                {t("main.clearFilter")}
              </button>
            )}
          </div>
        )}

        {/* 自然语言拆解意图徽章（自动叠加结构化检索，一键 × 可切回纯关键词搜索） */}
        {mode === "search" && activeParsedIntent && showParsedIntentBar && (
          <div className="flex flex-wrap items-center gap-1.5 border-b border-[var(--mote-border)]/70 bg-[var(--mote-paper)]/65 px-3.5 py-1.5">
            <span className="inline-flex items-center gap-1 text-[11px] text-[var(--mote-text-muted)]">
              <Sparkles className="h-3 w-3 text-[var(--mote-accent)]" strokeWidth={1.8} />
              <span>{t("search.parsedIntent")}</span>
            </span>
            <ParsedIntentBadges
              parsed={activeParsedIntent}
              excludeTopics={hasExplicitScope ? activeIntentTopics : selectedTopics}
              onApplyMeeting={() => {
                setFilters((prev) => ({ ...prev, meetingOnly: true }));
                inputRef.current?.focus();
              }}
              onApplyTodo={() => {
                setFilters((prev) => ({ ...prev, hasTodo: true }));
                inputRef.current?.focus();
              }}
            />
            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                setIgnoreParsedIntent(true);
                inputRef.current?.focus();
              }}
              title={t("search.useRawQuery")}
              aria-label={t("search.useRawQuery")}
              className="ml-auto flex h-5 w-5 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            >
              <X className="h-3 w-3" />
            </button>
          </div>
        )}

        {/* 主体 */}
        {mode === "search" ? (
          <Command.List className="mote-scroll min-h-0 flex-1 overflow-y-auto rounded-b-2xl p-1.5">
            {orderedHits.length === 0 ? (
              <div className="flex flex-col items-center justify-center px-4 py-10 text-center">
                <p className="text-[12.5px] text-[var(--mote-text-muted)]">
                  {hasExplicitScope
                    ? t("search.noResultsInScope", { scope: scopeFullLabel })
                    : t("search.noResults")}
                </p>
                <div className="mt-2.5 flex flex-wrap items-center justify-center gap-2">
                  {hasExplicitScope && (
                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => applyScopeTopics([])}
                      className="flex items-center gap-1.5 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-card-fresh)] px-3 py-1.5 text-[12px] font-medium text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                    >
                      <Layers className="h-3.5 w-3.5 text-[var(--mote-text-secondary)]" />
                      <span>{t("search.searchInAll")}</span>
                    </button>
                  )}
                  {activeParsedIntent && (
                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setIgnoreParsedIntent(true);
                        inputRef.current?.focus();
                      }}
                      className="flex items-center gap-1.5 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-card-fresh)] px-3 py-1.5 text-[12px] font-medium text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                    >
                      <Search className="h-3.5 w-3.5 text-[var(--mote-text-secondary)]" />
                      <span>{t("search.retryRawQuery")}</span>
                    </button>
                  )}
                  {query.trim().length > 0 && (
                    <button
                      type="button"
                      onClick={() => void handleCreateFromQuery()}
                      className="flex items-center gap-1.5 rounded-lg bg-[var(--mote-accent-soft)] px-3 py-1.5 text-[12px] font-medium text-[var(--mote-accent)] transition-opacity hover:opacity-85"
                    >
                      <Plus className="h-3.5 w-3.5" />
                      <span>
                        {t("search.createQuick", { title: query.trim().slice(0, 20) })}
                      </span>
                    </button>
                  )}
                </div>
              </div>
            ) : (
              <>
                {exactHits.map((hit, idx) => renderHitRow(hit, idx, false))}
                {softHits.length > 0 && (
                  <>
                    <div
                      className={`flex items-center gap-2 px-3 py-1.5 text-[11px] text-[var(--mote-text-muted)] select-none ${
                        exactHits.length > 0
                          ? "mt-1.5 border-t border-[var(--mote-border)]/70 pt-2.5"
                          : ""
                      }`}
                    >
                      <Sparkles
                        className="h-3 w-3 shrink-0 text-[var(--mote-text-muted)]/80"
                        strokeWidth={1.7}
                      />
                      <span>{t("search.softMatchedSection")}</span>
                    </div>
                    {softHits.map((hit, idx) =>
                      renderHitRow(hit, exactHits.length + idx, true),
                    )}
                  </>
                )}
              </>
            )}
          </Command.List>
        ) : (
          <div className="mote-scroll min-h-0 flex-1 overflow-y-auto rounded-b-2xl p-4">
            {askError ? (
              <div className="rounded-xl border border-red-500/30 bg-red-500/[0.06] px-3.5 py-3 text-[12.5px] text-red-600 dark:text-red-400">
                {askError}
              </div>
            ) : !askResult && !askLoading ? (
              <div className="py-8 text-center">
                <p className="text-[12.5px] text-[var(--mote-text-muted)]">
                  {hasExplicitScope
                    ? t("search.askSubtitleInScope", { scope: scopeFullLabel })
                    : t("search.askSubtitle")}
                </p>
              </div>
            ) : askLoading ? (
              <div className="flex items-center justify-center gap-2 py-10 text-[12.5px] text-[var(--mote-text-muted)]">
                <span className="anim-breathe h-2 w-2 rounded-full bg-[var(--mote-accent)]" />
                <span>{t("search.askLoading")}</span>
              </div>
            ) : (
              askResult && (
                <div className="space-y-3">
                  {hasStructuredIntent(askResult.parsed_query) && askResult.parsed_query && (
                    <div className="flex flex-wrap items-center gap-1.5 rounded-xl border border-[var(--mote-border)]/80 bg-[var(--mote-paper)]/70 px-3 py-2">
                      <span className="inline-flex items-center gap-1 text-[11px] text-[var(--mote-text-muted)]">
                        <Sparkles className="h-3 w-3 text-[var(--mote-accent)]" strokeWidth={1.8} />
                        <span>{t("search.askParsedHint")}</span>
                      </span>
                      <ParsedIntentBadges parsed={askResult.parsed_query} />
                    </div>
                  )}

                  <div className="rounded-xl border border-[var(--mote-border)] bg-[var(--mote-paper)] p-3.5">
                    <div className="mb-1.5 flex items-center justify-between text-[11px] text-[var(--mote-text-muted)]">
                      <span>
                        {askResult.used_llm
                          ? t("search.askByLlm")
                          : t("search.askByLocal")}
                      </span>
                      <button
                        type="button"
                        onClick={async () => {
                          try {
                            await navigator.clipboard.writeText(askResult.answer);
                            showNotice(t("search.copiedAnswer"));
                          } catch {
                            showNotice(t("search.copyFailed"));
                          }
                        }}
                        className="flex items-center gap-1 text-[var(--mote-accent)] hover:underline"
                      >
                        <Copy className="h-3 w-3" />
                        <span>{t("common.copy")}</span>
                      </button>
                    </div>
                    <div className="whitespace-pre-wrap text-[13px] leading-[1.75] text-[var(--mote-text)]">
                      {renderAnswerWithCitations(askResult.answer, askResult.citations, (id) => {
                        void handleOpenNote(id);
                      })}
                    </div>
                  </div>

                  {askResult.citations.length > 0 && (
                    <div className="space-y-1">
                      {askResult.citations.map((cite) => (
                        <button
                          key={cite.index}
                          type="button"
                          onClick={() => void handleOpenNote(cite.note_id)}
                          className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                        >
                          <span className="shrink-0 font-mono text-[11px] text-[var(--mote-accent)]">
                            [{cite.index}]
                          </span>
                          <span className="min-w-0 flex-1 truncate">{cite.title}</span>
                        </button>
                      ))}
                    </div>
                  )}
                </div>
              )
            )}
          </div>
        )}
      </Command>
    </div>
  );
}

function ParsedIntentBadges({
  parsed,
  excludeTopics,
  onApplyMeeting,
  onApplyTodo,
}: {
  parsed: ParsedNaturalQuery;
  excludeTopics?: string[];
  onApplyMeeting?: () => void;
  onApplyTodo?: () => void;
}) {
  const { t } = useI18n();
  const chipCls =
    "inline-flex items-center gap-1 rounded-md border border-[var(--mote-accent)]/30 bg-[var(--mote-accent-soft)]/70 px-1.5 py-0.5 text-[11px] text-[var(--mote-accent)]";

  const excludeSet = new Set(excludeTopics ?? []);
  const parsedTopics = getParsedQueryTopics(parsed).filter(
    (tp) => !excludeSet.has(tp),
  );
  return (
    <>
      {parsed.time_label && (
        <span className={chipCls}>
          <Calendar className="h-2.5 w-2.5 shrink-0" strokeWidth={1.8} />
          <span>{t("search.parsedTime", { value: parsed.time_label })}</span>
        </span>
      )}
      {parsedTopics.map((topicName) => (
        <span key={topicName} className={chipCls}>
          <Hash className="h-2.5 w-2.5 shrink-0" strokeWidth={1.8} />
          <span>{t("search.parsedTopic", { value: topicName })}</span>
        </span>
      ))}
      {parsed.note_kind_hint &&
        (onApplyMeeting && normalizeNoteKindHint(parsed.note_kind_hint) === "meeting" ? (
          <button
            type="button"
            onMouseDown={(e) => e.preventDefault()}
            onClick={onApplyMeeting}
            className={`${chipCls} transition-opacity hover:opacity-80`}
          >
            <Mic className="h-2.5 w-2.5 shrink-0" strokeWidth={1.8} />
            <span>
              {t("search.parsedKind", {
                value: formatNoteKindLabel(parsed.note_kind_hint),
              })}
            </span>
          </button>
        ) : (
          <span className={chipCls}>
            <Mic className="h-2.5 w-2.5 shrink-0" strokeWidth={1.8} />
            <span>
              {t("search.parsedKind", {
                value: formatNoteKindLabel(parsed.note_kind_hint),
              })}
            </span>
          </span>
        ))}
      {parsed.has_todo &&
        (onApplyTodo ? (
          <button
            type="button"
            onMouseDown={(e) => e.preventDefault()}
            onClick={onApplyTodo}
            className={`${chipCls} transition-opacity hover:opacity-80`}
          >
            <CheckSquare className="h-2.5 w-2.5 shrink-0" strokeWidth={1.8} />
            <span>{t("search.parsedTodo")}</span>
          </button>
        ) : (
          <span className={chipCls}>
            <CheckSquare className="h-2.5 w-2.5 shrink-0" strokeWidth={1.8} />
            <span>{t("search.parsedTodo")}</span>
          </span>
        ))}
    </>
  );
}

function SearchFilterChip({
  active,
  icon,
  label,
  count,
  onClick,
}: {
  active: boolean;
  icon: React.ReactNode;
  label: string;
  count?: number;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onMouseDown={(e) => e.preventDefault()}
      onClick={onClick}
      className={`inline-flex h-6 items-center gap-1 rounded-md border px-2 text-[11.5px] transition-colors ${
        active
          ? "border-[var(--mote-accent)]/40 bg-[var(--mote-active)] font-medium text-[var(--mote-accent)]"
          : "border-transparent text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
      }`}
    >
      {icon}
      <span>{label}</span>
      {typeof count === "number" && (
        <span className="text-[10.5px] tabular-nums opacity-70">{count}</span>
      )}
    </button>
  );
}

function HighlightText({ text, query }: { text: string; query: string }) {
  const terms = query
    .trim()
    .split(/\s+/)
    .filter((t) => t.length > 0);
  if (terms.length === 0) return <>{text}</>;
  const escaped = terms.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  const regex = new RegExp(`(${escaped.join("|")})`, "gi");
  const parts = text.split(regex);
  return (
    <>
      {parts.map((part, idx) =>
        terms.some((t) => t.toLowerCase() === part.toLowerCase()) ? (
          <mark
            key={idx}
            className="rounded-[3px] bg-[var(--mote-accent-soft)] px-0.5 text-[var(--mote-accent)]"
          >
            {part}
          </mark>
        ) : (
          <span key={idx}>{part}</span>
        ),
      )}
    </>
  );
}

function renderAnswerWithCitations(
  answer: string,
  citations: AskNotesResponse["citations"],
  onJump: (noteId: string) => void,
) {
  const parts = answer.split(/(\[\d+\]|\*\*[^*\n]+\*\*|`[^`\n]+`)/g);
  return parts.map((part, i) => {
    const citeMatch = part.match(/^\[(\d+)\]$/);
    if (citeMatch) {
      const idxNum = Number(citeMatch[1]);
      const cite = citations.find((c) => c.index === idxNum);
      if (!cite) return <span key={i}>{part}</span>;
      return (
        <button
          key={i}
          type="button"
          onClick={() => onJump(cite.note_id)}
          title={translate("search.jumpToCitation", { title: cite.title })}
          className="mx-0.5 inline-flex items-center rounded bg-[var(--mote-accent-soft)] px-1 py-0.2 text-[11.5px] font-medium text-[var(--mote-accent)] transition-opacity hover:opacity-80"
        >
          [{idxNum}]
        </button>
      );
    }

    const boldMatch = part.match(/^\*\*([^*\n]+)\*\*$/);
    if (boldMatch) {
      return (
        <strong key={i} className="font-semibold text-[var(--mote-text)]">
          {boldMatch[1]}
        </strong>
      );
    }

    const codeMatch = part.match(/^`([^`\n]+)`$/);
    if (codeMatch) {
      return (
        <code
          key={i}
          className="rounded bg-[var(--mote-code-bg)] px-1 py-0.5 font-mono text-[12px]"
        >
          {codeMatch[1]}
        </code>
      );
    }

    return <span key={i}>{part}</span>;
  });
}
