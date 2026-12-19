import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  Clock,
  FilePlus2,
  History,
  Loader2,
  Pencil,
  RotateCcw,
  Sparkles,
  Trash2,
  Undo2,
  X,
} from "lucide-react";
import { SafeMarkdownPreview } from "@/components/stream/SafeMarkdownPreview";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import { moteApi } from "@/lib/moteApi";
import { computeLineDiff, filterChangedContext } from "@/lib/textDiff";
import { useMoteStore } from "@/store/useMoteStore";
import type {
  NoteRevisionDetail,
  NoteRevisionSummary,
  RevisionSource,
} from "@/types/mote";

function formatRevisionTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso.slice(0, 16).replace("T", " ");
  const now = new Date();
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  if (sameDay) return `${hh}:${mm}`;
  const mo = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  if (d.getFullYear() === now.getFullYear()) return `${mo}-${dd} ${hh}:${mm}`;
  return `${d.getFullYear()}-${mo}-${dd} ${hh}:${mm}`;
}

type DisplayDiffRow = ReturnType<typeof filterChangedContext>[number];

const VIRTUAL_DIFF_THRESHOLD = 150;

const DiffRowItem = React.memo(function DiffRowItem({ row }: { row: DisplayDiffRow }) {
  if (row.kind === "ellipsis") {
    return (
      <div className="border-y border-[var(--mote-border)]/60 bg-[var(--mote-list)]/55 px-3 py-1 text-center text-[10.5px] text-[var(--mote-text-muted)]">
        ··· {row.skipped} ···
      </div>
    );
  }

  const rowBg =
    row.kind === "remove"
      ? "bg-rose-500/[0.08] text-[var(--mote-text)]"
      : row.kind === "add"
        ? "bg-emerald-500/[0.09] text-[var(--mote-text)]"
        : "text-[var(--mote-text-secondary)]";
  const gutterSign = row.kind === "remove" ? "-" : row.kind === "add" ? "+" : " ";
  const gutterColor =
    row.kind === "remove"
      ? "text-rose-600 dark:text-rose-400"
      : row.kind === "add"
        ? "text-emerald-600 dark:text-emerald-400"
        : "text-[var(--mote-text-muted)]/50";

  return (
    <div className={`flex items-start px-2.5 py-0.5 ${rowBg}`}>
      <span className={`w-4 shrink-0 select-none font-semibold ${gutterColor}`}>
        {gutterSign}
      </span>
      <span className="min-w-0 flex-1 whitespace-pre-wrap break-words">
        {row.inline ? (
          row.inline.map((seg, sIdx) => (
            <span
              key={sIdx}
              className={
                seg.kind === "remove"
                  ? "rounded bg-rose-500/22 px-0.5 text-rose-800 line-through dark:text-rose-200"
                  : seg.kind === "add"
                    ? "rounded bg-emerald-500/24 px-0.5 text-emerald-900 dark:text-emerald-200"
                    : undefined
              }
            >
              {seg.text}
            </span>
          ))
        ) : row.text.length > 0 ? (
          row.text
        ) : (
          "\u00A0"
        )}
      </span>
    </div>
  );
});

const VirtualizedDiffRows = React.memo(function VirtualizedDiffRows({
  rows,
  scrollRef,
}: {
  rows: DisplayDiffRow[];
  scrollRef: React.RefObject<HTMLDivElement | null>;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);
  const [scrollMargin, setScrollMargin] = useState(0);

  useLayoutEffect(() => {
    const listEl = listRef.current;
    if (!listEl) return;
    setScrollMargin(listEl.offsetTop);
  }, [rows]);

  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 24,
    overscan: 16,
    scrollMargin,
    measureElement: (el) => el.getBoundingClientRect().height || 24,
  });

  return (
    <div
      ref={listRef}
      className="relative w-full"
      style={{ height: `${virtualizer.getTotalSize()}px` }}
    >
      {virtualizer.getVirtualItems().map((vRow) => {
        const row = rows[vRow.index];
        if (!row) return null;
        return (
          <div
            key={vRow.key}
            data-index={vRow.index}
            ref={virtualizer.measureElement}
            className="absolute left-0 top-0 w-full"
            style={{
              transform: `translateY(${vRow.start - virtualizer.options.scrollMargin}px)`,
            }}
          >
            <DiffRowItem row={row} />
          </div>
        );
      })}
    </div>
  );
});

export function NoteHistoryDrawer() {
  const { t } = useI18n();
  const noteId = useMoteStore((s) => s.historyDrawerNoteId);
  const vaultPath = useMoteStore((s) => s.vaultPath);
  const isGeneratingForNote = useMoteStore((s) =>
    Boolean(s.historyDrawerNoteId && s.generatingSummary?.noteId === s.historyDrawerNoteId),
  );
  const isRecordingForNote = useMoteStore((s) =>
    Boolean(s.historyDrawerNoteId && s.activeRecording?.note_id === s.historyDrawerNoteId),
  );
  const closeHistoryDrawer = useMoteStore((s) => s.closeHistoryDrawer);
  const restoreNoteRevision = useMoteStore((s) => s.restoreNoteRevision);

  const restoreBlockedReason = isRecordingForNote
    ? "当前笔记正在录音中，请先结束录音后再恢复历史版本"
    : isGeneratingForNote
      ? "当前笔记正在生成 AI 文档，请等待完成后再恢复历史版本"
      : null;
  const restoreDisabled = Boolean(restoreBlockedReason);

  const [revisions, setRevisions] = useState<NoteRevisionSummary[]>([]);
  const [loadingList, setLoadingList] = useState(false);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [detail, setDetail] = useState<NoteRevisionDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [viewTab, setViewTab] = useState<"diff" | "after" | "before">("diff");
  const [compactDiff, setCompactDiff] = useState(true);
  const [confirmRestore, setConfirmRestore] = useState<"before" | "after" | null>(
    null,
  );
  const [restoring, setRestoring] = useState(false);
  const [reloadNonce, setReloadNonce] = useState(0);
  const contentScrollRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!noteId) {
      setRevisions([]);
      setSelectedId(null);
      setDetail(null);
      setConfirmRestore(null);
      return;
    }

    let cancelled = false;
    setLoadingList(true);
    setConfirmRestore(null);
    void moteApi
      .listNoteRevisions({ noteId, limit: 50 })
      .then((list) => {
        if (cancelled) return;
        setRevisions(list);
        setSelectedId((prev) =>
          prev && list.some((r) => r.id === prev) ? prev : (list[0]?.id ?? null),
        );
      })
      .catch(() => {
        if (!cancelled) {
          setRevisions([]);
          setSelectedId(null);
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingList(false);
      });

    return () => {
      cancelled = true;
    };
  }, [noteId, reloadNonce]);

  useEffect(() => {
    if (!noteId || selectedId === null) {
      setDetail(null);
      return;
    }
    let cancelled = false;
    setLoadingDetail(true);
    setConfirmRestore(null);
    void moteApi
      .getNoteRevisionDetail(selectedId)
      .then((res) => {
        if (!cancelled) setDetail(res);
      })
      .catch(() => {
        if (!cancelled) setDetail(null);
      })
      .finally(() => {
        if (!cancelled) setLoadingDetail(false);
      });

    return () => {
      cancelled = true;
    };
  }, [noteId, selectedId]);

  useEffect(() => {
    if (detail?.summary.source === "create" && viewTab === "before") {
      setViewTab("after");
    }
  }, [detail?.summary.source, viewTab]);

  useEffect(() => {
    if (restoreDisabled && confirmRestore) {
      setConfirmRestore(null);
    }
  }, [restoreDisabled, confirmRestore]);

  useEffect(() => {
    if (!noteId) return;
    const onKey = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closeHistoryDrawer();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [noteId, closeHistoryDrawer]);

  const diffLines = useMemo(() => {
    if (!detail) return [];
    return computeLineDiff(detail.before_body, detail.after_body);
  }, [detail]);

  const displayedDiff = useMemo(() => {
    if (!compactDiff) return diffLines;
    return filterChangedContext(diffLines, 2);
  }, [diffLines, compactDiff]);

  const hasAnyDiff = useMemo(
    () => diffLines.some((l) => l.kind !== "equal"),
    [diffLines],
  );

  if (!noteId) return null;

  const sourceMeta = (source: RevisionSource) => {
    switch (source) {
      case "create":
        return {
          label: t("history.sourceCreate"),
          icon: <FilePlus2 className="h-3 w-3" />,
          badgeClass:
            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
        };
      case "ai_generate":
        return {
          label: t("history.sourceAiGenerate"),
          icon: <Sparkles className="h-3 w-3" />,
          badgeClass:
            "bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]",
        };
      case "delete_notes":
        return {
          label: t("history.sourceDeleteNotes"),
          icon: <Trash2 className="h-3 w-3" />,
          badgeClass:
            "bg-[var(--mote-danger-soft)] text-[var(--mote-danger)]",
        };
      case "delete_generated":
        return {
          label: t("history.sourceDeleteGenerated"),
          icon: <Trash2 className="h-3 w-3" />,
          badgeClass:
            "bg-[var(--mote-danger-soft)] text-[var(--mote-danger)]",
        };
      case "restore":
        return {
          label: t("history.sourceRestore"),
          icon: <RotateCcw className="h-3 w-3" />,
          badgeClass: "bg-amber-500/12 text-amber-700 dark:text-amber-300",
        };
      case "external_edit":
        return {
          label: t("history.sourceExternalEdit"),
          icon: <Pencil className="h-3 w-3" />,
          badgeClass:
            "bg-[var(--mote-hover)] text-[var(--mote-text-secondary)]",
        };
      default:
        return {
          label: t("history.sourceEdit"),
          icon: <Pencil className="h-3 w-3" />,
          badgeClass:
            "bg-[var(--mote-hover)] text-[var(--mote-text-secondary)]",
        };
    }
  };

  const handleConfirmRestore = async (target: "before" | "after") => {
    if (!detail || restoring || restoreDisabled) return;
    setRestoring(true);
    try {
      const updated = await restoreNoteRevision(
        noteId,
        detail.summary.id,
        target,
      );
      if (updated) {
        setConfirmRestore(null);
        setReloadNonce((n) => n + 1);
      }
    } finally {
      setRestoring(false);
    }
  };

  const effectiveViewTab =
    detail?.summary.source === "create" && viewTab === "before" ? "after" : viewTab;

  const titleChanged = Boolean(
    detail &&
      detail.summary.before_title &&
      detail.summary.after_title &&
      detail.summary.before_title !== detail.summary.after_title,
  );

  return (
    <div
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) closeHistoryDrawer();
      }}
      className="fixed inset-0 z-50 flex justify-end bg-black/30 backdrop-blur-[1.5px]"
    >
      <div className="anim-qc-enter flex h-full w-[820px] max-w-[94vw] flex-col border-l border-[var(--mote-border-strong)] bg-[var(--mote-paper)] shadow-[var(--mote-shadow-float)]">
        {/* 抽屉顶栏 */}
        <header className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--mote-border)] px-5 py-3.5">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <History className="h-4 w-4 shrink-0 text-[var(--mote-accent)]" />
              <h2 className="truncate text-[14px] font-semibold text-[var(--mote-text)]">
                {t("history.drawerTitle")}
              </h2>
              {revisions.length > 0 && (
                <span className="rounded-full bg-[var(--mote-hover)] px-2 py-0.5 text-[10.5px] tabular-nums text-[var(--mote-text-muted)]">
                  {t("history.countLabel", { count: String(revisions.length) })}
                </span>
              )}
            </div>
            <p className="mt-0.5 text-[11px] text-[var(--mote-text-muted)]">
              {t("history.drawerSubtitle")}
            </p>
          </div>
          <button
            type="button"
            onClick={closeHistoryDrawer}
            aria-label={t("common.close")}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <X className="h-4 w-4" />
          </button>
        </header>

        {/* 主体：左时间轴列表 + 右对比详情 */}
        {loadingList ? (
          <div className="flex flex-1 items-center justify-center gap-2 text-[12.5px] text-[var(--mote-text-muted)]">
            <Loader2 className="h-4 w-4 animate-spin text-[var(--mote-accent)]" />
            <span>{t("history.loading")}</span>
          </div>
        ) : revisions.length === 0 ? (
          <div className="flex flex-1 flex-col items-center justify-center px-8 text-center">
            <Clock className="mb-3 h-8 w-8 text-[var(--mote-text-muted)]/55" />
            <div className="text-[13.5px] font-medium text-[var(--mote-text)]">
              {t("history.emptyTitle")}
            </div>
            <p className="mt-1.5 max-w-sm text-[12px] leading-relaxed text-[var(--mote-text-muted)]">
              {t("history.emptyDesc")}
            </p>
          </div>
        ) : (
          <div className="flex min-h-0 flex-1 divide-x divide-[var(--mote-border)]">
            {/* 左列：垂直时间轴 */}
            <aside className="mote-scroll w-[238px] shrink-0 overflow-y-auto bg-[var(--mote-list)]/35 p-3">
              <div className="relative space-y-1.5 pl-4 before:absolute before:bottom-3 before:left-[6px] before:top-3 before:w-px before:bg-[var(--mote-border-strong)]">
                {revisions.map((rev) => {
                  const selected = rev.id === selectedId;
                  const meta = sourceMeta(rev.source);
                  return (
                    <button
                      key={rev.id}
                      type="button"
                      onClick={() => setSelectedId(rev.id)}
                      className={`relative block w-full rounded-xl border px-2.5 py-2 text-left transition-colors ${
                        selected
                          ? "border-[var(--mote-accent)]/55 bg-[var(--mote-card-fresh)] shadow-xs"
                          : "border-transparent hover:bg-[var(--mote-hover)]/75"
                      }`}
                    >
                      <span
                        className={`absolute -left-[13px] top-3 h-2 w-2 rounded-full ring-2 ring-[var(--mote-paper)] ${
                          selected
                            ? "bg-[var(--mote-accent)]"
                            : "bg-[var(--mote-border-strong)]"
                        }`}
                      />
                      <div className="flex items-center justify-between gap-1.5">
                        <span
                          className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-medium ${meta.badgeClass}`}
                        >
                          {meta.icon}
                          <span className="truncate">{meta.label}</span>
                        </span>
                        <span className="shrink-0 font-mono text-[10px] tabular-nums text-[var(--mote-text-muted)]">
                          {formatRevisionTime(rev.updated_at)}
                        </span>
                      </div>

                      {rev.detail && (
                        <div className="mt-1 truncate text-[11px] text-[var(--mote-text-secondary)]">
                          {rev.detail}
                        </div>
                      )}

                      <div className="mt-1 flex items-center gap-2 font-mono text-[10.5px] tabular-nums">
                        {rev.added_chars > 0 && (
                          <span className="text-emerald-600 dark:text-emerald-400">
                            +{rev.added_chars}
                          </span>
                        )}
                        {rev.removed_chars > 0 && (
                          <span className="text-rose-600 dark:text-rose-400">
                            -{rev.removed_chars}
                          </span>
                        )}
                        {rev.added_chars === 0 && rev.removed_chars === 0 && (
                          <span className="text-[var(--mote-text-muted)]">
                            {t("history.noTextChange")}
                          </span>
                        )}
                      </div>
                    </button>
                  );
                })}
              </div>
            </aside>

            {/* 右列：变动对比与恢复 */}
            <section className="flex min-w-0 flex-1 flex-col bg-[var(--mote-card-fresh)]">
              {/* 视图切换条 */}
              <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-[var(--mote-border)] px-4 py-2.5">
                <div className="inline-flex items-center rounded-lg border border-[var(--mote-border)] bg-[var(--mote-list)]/65 p-0.5 text-[11.5px]">
                  <button
                    type="button"
                    onClick={() => setViewTab("diff")}
                    className={`rounded-md px-2.5 py-0.5 transition-colors ${
                      effectiveViewTab === "diff"
                        ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-text)] shadow-xs"
                        : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                    }`}
                  >
                    {t("history.tabDiff")}
                  </button>
                  <button
                    type="button"
                    onClick={() => setViewTab("after")}
                    className={`rounded-md px-2.5 py-0.5 transition-colors ${
                      effectiveViewTab === "after"
                        ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-text)] shadow-xs"
                        : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                    }`}
                  >
                    {t("history.tabAfter")}
                  </button>
                  {detail && detail.summary.source !== "create" && (
                    <button
                      type="button"
                      onClick={() => setViewTab("before")}
                      className={`rounded-md px-2.5 py-0.5 transition-colors ${
                        effectiveViewTab === "before"
                          ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-text)] shadow-xs"
                          : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                      }`}
                    >
                      {t("history.tabBefore")}
                    </button>
                  )}
                </div>

                {effectiveViewTab === "diff" && hasAnyDiff && (
                  <button
                    type="button"
                    onClick={() => setCompactDiff((c) => !c)}
                    className="rounded-md px-2 py-1 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                  >
                    {compactDiff
                      ? t("history.showAllLines")
                      : t("history.onlyChangedLines")}
                  </button>
                )}
              </div>

              {/* 内容区 */}
              <div
                ref={contentScrollRef}
                className="mote-scroll relative min-h-0 flex-1 overflow-y-auto p-4"
              >
                {loadingDetail || !detail ? (
                  <div className="flex h-40 items-center justify-center gap-2 text-[12px] text-[var(--mote-text-muted)]">
                    <Loader2 className="h-4 w-4 animate-spin text-[var(--mote-accent)]" />
                    <span>{t("history.loading")}</span>
                  </div>
                ) : (
                  <>
                    {/* 标题变化提示 */}
                    {titleChanged && (
                      <div className="mb-3 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-list)]/45 px-3 py-2 text-[12px]">
                        <div className="mb-1 text-[10.5px] font-medium text-[var(--mote-text-muted)]">
                          {t("history.titleChanged")}
                        </div>
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="rounded bg-rose-500/12 px-1.5 py-0.5 text-rose-700 line-through dark:text-rose-300">
                            {detail.summary.before_title}
                          </span>
                          <span className="text-[var(--mote-text-muted)]">→</span>
                          <span className="rounded bg-emerald-500/12 px-1.5 py-0.5 font-medium text-emerald-700 dark:text-emerald-300">
                            {detail.summary.after_title}
                          </span>
                        </div>
                      </div>
                    )}

                    {effectiveViewTab === "diff" ? (
                      !hasAnyDiff ? (
                        <div className="py-10 text-center text-[12px] text-[var(--mote-text-muted)]">
                          {t("history.noTextChange")}
                        </div>
                      ) : (
                        <div className="overflow-hidden rounded-xl border border-[var(--mote-border)] font-mono text-[12px] leading-[1.65]">
                          {displayedDiff.length > VIRTUAL_DIFF_THRESHOLD ? (
                            <VirtualizedDiffRows
                              rows={displayedDiff}
                              scrollRef={contentScrollRef}
                            />
                          ) : (
                            displayedDiff.map((row, idx) => (
                              <DiffRowItem
                                key={
                                  row.kind === "ellipsis"
                                    ? `ell-${idx}`
                                    : `${row.kind}-${row.oldLineNo ?? "x"}-${row.newLineNo ?? "x"}-${idx}`
                                }
                                row={row}
                              />
                            ))
                          )}
                        </div>
                      )
                    ) : effectiveViewTab === "after" ? (
                      <div className="rounded-xl border border-[var(--mote-border)] bg-[var(--mote-paper)] p-4">
                        <SafeMarkdownPreview
                          body={detail.after_body}
                          vaultPath={vaultPath}
                          readOnly
                        />
                      </div>
                    ) : (
                      <div className="rounded-xl border border-[var(--mote-border)] bg-[var(--mote-paper)] p-4">
                        <SafeMarkdownPreview
                          body={detail.before_body}
                          vaultPath={vaultPath}
                          readOnly
                        />
                      </div>
                    )}
                  </>
                )}
              </div>

              {/* 底部恢复操作栏 */}
              {detail && (
                <footer className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-t border-[var(--mote-border)] px-4 py-3">
                  <span className="font-mono text-[11px] tabular-nums text-[var(--mote-text-muted)]">
                    {detail.summary.updated_at.slice(0, 19).replace("T", " ")}
                  </span>

                  <div className="flex flex-wrap items-center justify-end gap-2">
                    {restoreBlockedReason && (
                      <span className="text-[11px] text-amber-700 dark:text-amber-300">
                        {restoreBlockedReason}
                      </span>
                    )}
                    {confirmRestore && !restoreDisabled ? (
                      <>
                        <span className="text-[11.5px] text-[var(--mote-text-secondary)]">
                          {confirmRestore === "before"
                            ? t("history.confirmRestoreBefore")
                            : t("history.confirmRestoreAfter")}
                        </span>
                        <button
                          type="button"
                          disabled={restoring}
                          onClick={() => void handleConfirmRestore(confirmRestore)}
                          className="inline-flex items-center gap-1 rounded-lg bg-[var(--mote-accent)] px-3 py-1.5 text-[11.5px] font-medium text-white hover:opacity-90 disabled:opacity-50"
                        >
                          {restoring && <Loader2 className="h-3 w-3 animate-spin" />}
                          <span>{t("common.restore")}</span>
                        </button>
                        <button
                          type="button"
                          disabled={restoring}
                          onClick={() => setConfirmRestore(null)}
                          className="rounded-lg px-2.5 py-1.5 text-[11.5px] text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)]"
                        >
                          {t("common.cancel")}
                        </button>
                      </>
                    ) : (
                      <>
                        {detail.summary.source !== "create" && (
                          <button
                            type="button"
                            disabled={restoreDisabled}
                            title={restoreBlockedReason ?? undefined}
                            onClick={() => setConfirmRestore("before")}
                            className="inline-flex items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] px-2.5 py-1.5 text-[11.5px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:cursor-not-allowed disabled:opacity-45"
                          >
                            <Undo2 className="h-3.5 w-3.5" />
                            <span>{t("history.restoreBefore")}</span>
                          </button>
                        )}
                        <button
                          type="button"
                          disabled={restoreDisabled}
                          title={restoreBlockedReason ?? undefined}
                          onClick={() => setConfirmRestore("after")}
                          className="inline-flex items-center gap-1 rounded-lg bg-[var(--mote-accent-soft)] px-3 py-1.5 text-[11.5px] font-medium text-[var(--mote-accent)] transition-colors hover:bg-[var(--mote-accent)] hover:text-white disabled:cursor-not-allowed disabled:opacity-45"
                        >
                          <RotateCcw className="h-3.5 w-3.5" />
                          <span>{t("history.restoreAfter")}</span>
                        </button>
                      </>
                    )}
                  </div>
                </footer>
              )}
            </section>
          </div>
        )}
      </div>
    </div>
  );
}
