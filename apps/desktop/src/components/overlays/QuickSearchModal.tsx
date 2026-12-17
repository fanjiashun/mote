import { useEffect, useRef, useState } from "react";
import { Command } from "cmdk";
import {
  Search,
  Sparkles,
  Copy,
  Plus,
  X,
  CheckSquare,
  Inbox,
  Image as ImageIcon,
  Code2,
} from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { moteApi } from "@/lib/moteApi";
import { formatRelativeTime, isImeComposing } from "@/lib/ime";
import { translate, useI18n } from "@/i18n";
import type { AskNotesResponse, SearchHit } from "@/types/mote";

interface QuickSearchFilters {
  hasTodo: boolean;
  uncategorizedOnly: boolean;
  hasImage: boolean;
  hasCode: boolean;
}

const EMPTY_SEARCH_FILTERS: QuickSearchFilters = {
  hasTodo: false,
  uncategorizedOnly: false,
  hasImage: false,
  hasCode: false,
};

export function QuickSearchModal() {
  const { t } = useI18n();
  const open = useMoteStore((s) => s.quickSearchOpen);
  const setOpen = useMoteStore((s) => s.setQuickSearchOpen);
  const taxonomy = useMoteStore((s) => s.taxonomy);
  const selectNote = useMoteStore((s) => s.selectNote);
  const createNewNote = useMoteStore((s) => s.createNewNote);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [mode, setMode] = useState<"search" | "ask">("search");
  const [query, setQuery] = useState("");
  const [committedQuery, setCommittedQuery] = useState("");
  const [filters, setFilters] = useState<QuickSearchFilters>(EMPTY_SEARCH_FILTERS);
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [selectedIndex, setSelectedIndex] = useState(0);

  // 问笔记模式状态（含取消序号与错误反馈）
  const [askLoading, setAskLoading] = useState(false);
  const [askResult, setAskResult] = useState<AskNotesResponse | null>(null);
  const [askError, setAskError] = useState<string | null>(null);

  const inputRef = useRef<HTMLInputElement | null>(null);
  const itemRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const keywordTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const hybridTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const composingRef = useRef(false);
  const askSeqRef = useRef(0);

  // 打开时聚焦并重置初始状态；关闭时取消在途问答
  useEffect(() => {
    if (!open) {
      askSeqRef.current += 1;
      setAskLoading(false);
      return;
    }
    setMode("search");
    setFilters(EMPTY_SEARCH_FILTERS);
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

  // 全局 Escape 关闭（严格拦截中文 IME）
  useEffect(() => {
    if (!open) return;
    const onGlobalKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape") {
        e.preventDefault();
        setOpen(false);
      }
    };
    window.addEventListener("keydown", onGlobalKeyDown);
    return () => window.removeEventListener("keydown", onGlobalKeyDown);
  }, [open, setOpen]);

  // 双阶段无感混合搜索：80ms keyword 轻防抖 + 180ms hybrid 语义增强，单调保护绝不被慢 keyword 倒退覆盖
  useEffect(() => {
    if (!open || mode !== "search") return;

    let cancelled = false;
    let hybridResolved = false;
    if (keywordTimerRef.current) clearTimeout(keywordTimerRef.current);
    if (hybridTimerRef.current) clearTimeout(hybridTimerRef.current);

    const trimmed = committedQuery.trim();
    const buildParams = (searchMode: "keyword" | "hybrid") => ({
      query: trimmed,
      uncategorizedOnly: filters.uncategorizedOnly ? true : null,
      hasTodo: filters.hasTodo ? true : null,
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

    if (trimmed.length === 0) {
      runKeyword();
    } else {
      keywordTimerRef.current = setTimeout(runKeyword, 80);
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
    filters.hasTodo,
    filters.uncategorizedOnly,
    filters.hasImage,
    filters.hasCode,
  ]);

  // 键盘上下导航时确保高亮项在可视区
  useEffect(() => {
    itemRefs.current[selectedIndex]?.scrollIntoView({ block: "nearest" });
  }, [selectedIndex]);

  const activeHit = hits[selectedIndex] ?? null;

  // 直接调用 selectNote 一步锚定定位，消除先 setView({kind:"all"}) 再 selectNote 的双倍冗余 IPC
  const handleOpenNote = async (noteId: string) => {
    setOpen(false);
    await selectNote(noteId, false);
  };

  const handleCreateFromQuery = async () => {
    const titleText = query.trim();
    setOpen(false);
    await createNewNote("", { title: titleText || null, openFocus: true });
  };

  const handleAskSubmit = async () => {
    const q = query.trim();
    if (!q || askLoading) return;
    const seq = ++askSeqRef.current;
    setAskLoading(true);
    setAskError(null);
    try {
      const res = await moteApi.askNotes(q, 5);
      if (seq !== askSeqRef.current) return;
      setAskResult(res);
    } catch (err) {
      if (seq !== askSeqRef.current) return;
      const msg = err instanceof Error ? err.message : String(err);
      setAskError(msg || "问答请求失败，请检查模型配置后重试");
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

    if (e.key === "Escape") {
      e.preventDefault();
      setOpen(false);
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
      if (hits.length > 0) {
        setSelectedIndex((i) => (i + 1) % hits.length);
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (hits.length > 0) {
        setSelectedIndex((i) => (i - 1 + hits.length) % hits.length);
      }
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (activeHit) {
        void handleOpenNote(activeHit.note.id);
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
    filters.hasTodo || filters.uncategorizedOnly || filters.hasImage || filters.hasCode;
  const uncategorizedCount = taxonomy?.uncategorized_count ?? 0;

  const toggleFilter = (key: keyof QuickSearchFilters) => {
    setFilters((prev) => ({ ...prev, [key]: !prev[key] }));
    setSelectedIndex(0);
    inputRef.current?.focus();
  };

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
        className="anim-qc-enter flex max-h-[min(460px,68vh)] w-full max-w-[540px] flex-col overflow-hidden rounded-2xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] shadow-[var(--mote-shadow-float)] backdrop-blur-2xl"
      >
        {/* 极简搜索输入栏 */}
        <div className="flex items-center gap-2.5 border-b border-[var(--mote-border)] px-4 py-3">
          {mode === "search" ? (
            <Search className="h-4 w-4 shrink-0 text-[var(--mote-text-muted)]" />
          ) : (
            <Sparkles className="h-4 w-4 shrink-0 text-[var(--mote-accent)]" />
          )}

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
                ? t("search.placeholderSearch")
                : t("search.placeholderAsk")
            }
            className="min-w-0 flex-1 bg-transparent text-[14.5px] text-[var(--mote-text)] placeholder:text-[var(--mote-text-muted)] focus:outline-none"
          />

          {query.length > 0 && (
            <button
              type="button"
              onClick={() => {
                setQuery("");
                setCommittedQuery("");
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

        {/* 搜索模式轻筛选条（待办 / 未归类 / 图片 / 代码） */}
        {mode === "search" && (
          <div className="flex flex-wrap items-center gap-1 border-b border-[var(--mote-border)]/70 px-3.5 py-2">
            <SearchFilterChip
              active={filters.hasTodo}
              icon={<CheckSquare className="h-3 w-3 shrink-0" strokeWidth={1.8} />}
              label={t("filter.todo")}
              onClick={() => toggleFilter("hasTodo")}
            />
            <SearchFilterChip
              active={filters.uncategorizedOnly}
              icon={<Inbox className="h-3 w-3 shrink-0" strokeWidth={1.8} />}
              label={t("filter.uncategorized")}
              count={uncategorizedCount > 0 ? uncategorizedCount : undefined}
              onClick={() => toggleFilter("uncategorizedOnly")}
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

        {/* 主体 */}
        {mode === "search" ? (
          <Command.List className="mote-scroll min-h-0 flex-1 overflow-y-auto p-1.5">
            {hits.length === 0 ? (
              <div className="flex flex-col items-center justify-center px-4 py-10 text-center">
                <p className="text-[12.5px] text-[var(--mote-text-muted)]">
                  {t("search.noResults")}
                </p>
                {query.trim().length > 0 && (
                  <button
                    type="button"
                    onClick={() => void handleCreateFromQuery()}
                    className="mt-2.5 flex items-center gap-1.5 rounded-lg bg-[var(--mote-accent-soft)] px-3 py-1.5 text-[12px] font-medium text-[var(--mote-accent)] transition-opacity hover:opacity-85"
                  >
                    <Plus className="h-3.5 w-3.5" />
                    <span>
                      {t("search.createQuick", { title: query.trim().slice(0, 20) })}
                    </span>
                  </button>
                )}
              </div>
            ) : (
              hits.map((hit, idx) => {
                const active = idx === selectedIndex;
                const snippetText = hit.snippet.trim();
                const showSnippet =
                  snippetText.length > 0 && snippetText !== hit.note.title.trim();
                return (
                  <button
                    key={hit.note.id}
                    ref={(el) => {
                      itemRefs.current[idx] = el;
                    }}
                    type="button"
                    onMouseEnter={() => setSelectedIndex(idx)}
                    onClick={() => void handleOpenNote(hit.note.id)}
                    className={`flex w-full flex-col rounded-xl px-3 py-2 text-left transition-colors ${
                      active
                        ? "bg-[var(--mote-active)]"
                        : "hover:bg-[var(--mote-hover)]"
                    }`}
                  >
                    <div className="flex items-baseline justify-between gap-3">
                      <span className="min-w-0 flex-1 truncate text-[13.5px] font-medium text-[var(--mote-text)]">
                        <HighlightText text={hit.note.title} query={committedQuery} />
                      </span>
                      <span className="shrink-0 text-[11px] tabular-nums text-[var(--mote-text-muted)]">
                        {formatRelativeTime(hit.note.updated_at)}
                      </span>
                    </div>
                    {showSnippet && (
                      <p className="mt-0.5 truncate text-[12px] text-[var(--mote-text-secondary)]">
                        <HighlightText text={snippetText} query={committedQuery} />
                      </p>
                    )}
                  </button>
                );
              })
            )}
          </Command.List>
        ) : (
          <div className="mote-scroll min-h-0 flex-1 overflow-y-auto p-4">
            {askError ? (
              <div className="rounded-xl border border-red-500/30 bg-red-500/[0.06] px-3.5 py-3 text-[12.5px] text-red-600 dark:text-red-400">
                {askError}
              </div>
            ) : !askResult && !askLoading ? (
              <div className="py-8 text-center">
                <p className="text-[12.5px] text-[var(--mote-text-muted)]">
                  {t("search.askSubtitle")}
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
