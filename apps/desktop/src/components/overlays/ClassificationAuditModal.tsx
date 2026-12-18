import { useEffect, useMemo, useState } from "react";
import {
  AlertCircle,
  ArrowRight,
  Check,
  CheckCircle2,
  GitMerge,
  Hash,
  Loader2,
  RefreshCw,
  ShieldCheck,
  Sparkles,
  Wrench,
  X,
} from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import type {
  ApplyAuditNoteChange,
  AuditChangeKind,
  NoteClassificationChange,
  StreamMergeProposal,
} from "@/types/mote";

type FilterTab = "all" | AuditChangeKind;

const AUDIT_PAGE_SIZE = 80;

function mergeProposalKey(m: StreamMergeProposal): string {
  return `${m.from_topics.join("|")}->${m.target_topic}`;
}

export function ClassificationAuditModal() {
  const { t, locale } = useI18n();
  const open = useMoteStore((s) => s.auditModalOpen);
  const auditing = useMoteStore((s) => s.auditing);
  const progress = useMoteStore((s) => s.auditProgress);
  const report = useMoteStore((s) => s.auditReport);
  const applying = useMoteStore((s) => s.auditApplying);
  const error = useMoteStore((s) => s.auditError);
  const applyError = useMoteStore((s) => s.auditApplyError);

  const closeModal = useMoteStore((s) => s.closeClassificationAuditModal);
  const startAudit = useMoteStore((s) => s.startClassificationAudit);
  const applyAudit = useMoteStore((s) => s.applyClassificationAudit);
  const clearApplyError = useMoteStore((s) => s.clearAuditApplyError);
  const selectNote = useMoteStore((s) => s.selectNote);

  const [activeTab, setActiveTab] = useState<FilterTab>("all");
  const [visibleLimit, setVisibleLimit] = useState<number>(AUDIT_PAGE_SIZE);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [selectedMergeKeys, setSelectedMergeKeys] = useState<Set<string>>(
    new Set(),
  );

  // 新体检报告到来时按后端 default_selected 勾选（旧编号规范化、导入标签冲突默认不勾选）
  useEffect(() => {
    if (!report) {
      setSelectedIds(new Set());
      setSelectedMergeKeys(new Set());
      setActiveTab("all");
      setVisibleLimit(AUDIT_PAGE_SIZE);
      return;
    }
    setSelectedIds(
      new Set(
        report.changes
          .filter((c) => c.default_selected !== false)
          .map((c) => c.note_id),
      ),
    );
    setSelectedMergeKeys(
      new Set(
        report.stream_merges
          .filter((m) => m.default_selected !== false)
          .map((m) => mergeProposalKey(m)),
      ),
    );
    setActiveTab("all");
    setVisibleLimit(AUDIT_PAGE_SIZE);
  }, [report]);

  useEffect(() => {
    setVisibleLimit(AUDIT_PAGE_SIZE);
  }, [activeTab]);

  // Esc 关闭弹窗（非应用中）
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape" && !applying) {
        e.preventDefault();
        closeModal();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, applying, closeModal]);

  const filteredChanges = useMemo<NoteClassificationChange[]>(() => {
    if (!report) return [];
    if (activeTab === "all") return report.changes;
    return report.changes.filter((c) => c.change_kind === activeTab);
  }, [report, activeTab]);

  if (!open) return null;

  const totalProposed =
    (report?.changes.length ?? 0) + (report?.stream_merges.length ?? 0);
  const selectedChangeCount = selectedIds.size;
  const selectedMergeCount = selectedMergeKeys.size;
  const totalSelected = selectedChangeCount + selectedMergeCount;

  const allFilteredSelected =
    filteredChanges.length > 0 &&
    filteredChanges.every((c) => selectedIds.has(c.note_id));

  const toggleNote = (noteId: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(noteId)) next.delete(noteId);
      else next.add(noteId);
      return next;
    });
  };

  const toggleAllFiltered = () => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (allFilteredSelected) {
        for (const c of filteredChanges) next.delete(c.note_id);
      } else {
        for (const c of filteredChanges) next.add(c.note_id);
      }
      return next;
    });
  };

  const toggleMerge = (key: string) => {
    setSelectedMergeKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const handleApply = async () => {
    if (!report || applying || totalSelected === 0) return;
    const chosenChanges: ApplyAuditNoteChange[] = report.changes
      .filter((c) => selectedIds.has(c.note_id))
      .map((c) => ({
        note_id: c.note_id,
        old_topics: c.old_topics,
        new_topics: c.new_topics,
      }));
    const chosenMerges: StreamMergeProposal[] = report.stream_merges.filter((m) =>
      selectedMergeKeys.has(mergeProposalKey(m)),
    );
    await applyAudit(chosenChanges, chosenMerges);
  };

  const kindMeta = (kind: AuditChangeKind) => {
    switch (kind) {
      case "fix_misplaced":
        return {
          label: t("audit.kindFixMisplaced"),
          cls: "border-amber-500/30 bg-amber-500/10 text-amber-600 dark:text-amber-400",
        };
      case "remove_noise_tag":
        return {
          label: t("audit.kindRemoveNoise"),
          cls: "border-rose-500/30 bg-rose-500/10 text-rose-600 dark:text-rose-400",
        };
      case "assign_uncategorized":
        return {
          label: t("audit.kindAssignUncategorized"),
          cls: "border-[var(--mote-accent)]/30 bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]",
        };
      case "merge_stream":
        return {
          label: t("audit.kindMergeStream"),
          cls: "border-sky-500/30 bg-sky-500/10 text-sky-600 dark:text-sky-400",
        };
    }
  };

  const pct =
    progress && progress.total > 0
      ? Math.min(100, Math.round((progress.processed / progress.total) * 100))
      : null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/28 px-4 py-8 backdrop-blur-[2px]"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget && !applying) closeModal();
      }}
      role="dialog"
      aria-modal="true"
      aria-label={t("audit.modalTitle")}
    >
      <div className="anim-qc-enter flex max-h-[min(680px,84vh)] w-full max-w-[680px] flex-col overflow-hidden rounded-2xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] shadow-[var(--mote-shadow-float)]">
        {/* 顶栏 */}
        <div className="flex items-center justify-between gap-3 border-b border-[var(--mote-border)] px-5 py-3.5">
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]">
              <ShieldCheck className="h-4 w-4" strokeWidth={1.9} />
            </div>
            <div className="min-w-0">
              <h2 className="truncate text-[14px] font-semibold text-[var(--mote-text)]">
                {t("audit.modalTitle")}
              </h2>
              <p className="truncate text-[11.5px] text-[var(--mote-text-muted)]">
                {t("audit.modalSubtitle")}
              </p>
            </div>
          </div>

          <button
            type="button"
            disabled={applying}
            onClick={closeModal}
            aria-label={t("common.close")}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-40"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* 主内容区 */}
        <div className="mote-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4">
          {auditing ? (
            <div className="flex flex-col items-center justify-center py-16 text-center">
              <div className="mb-3 flex h-11 w-11 items-center justify-center rounded-2xl bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]">
                <Loader2 className="h-5 w-5 animate-spin" />
              </div>
              <p className="text-[13.5px] font-medium text-[var(--mote-text)]">
                {progress?.message || t("audit.stageScanning")}
              </p>
              <p className="mt-1 text-[12px] text-[var(--mote-text-muted)]">
                {t("audit.readOnlyHint")}
              </p>
              {pct !== null && (
                <div className="mt-4 w-56">
                  <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--mote-hover)]">
                    <div
                      className="h-full rounded-full bg-[var(--mote-accent)] transition-all duration-150"
                      style={{ width: `${Math.max(4, pct)}%` }}
                    />
                  </div>
                </div>
              )}
            </div>
          ) : error ? (
            <div className="rounded-xl border border-red-500/30 bg-red-500/[0.06] p-4 text-center">
              <p className="text-[13px] text-red-600 dark:text-red-400">{error}</p>
              <button
                type="button"
                onClick={() => void startAudit()}
                className="mt-3 inline-flex items-center gap-1.5 rounded-lg bg-[var(--mote-accent)] px-3 py-1.5 text-[12px] font-medium text-white hover:opacity-90"
              >
                <RefreshCw className="h-3.5 w-3.5" />
                <span>{t("audit.retry")}</span>
              </button>
            </div>
          ) : report ? (
            <div className="space-y-4">
              {/* 应用失败行内报错条：保留完整账单与勾选态，可直接重试应用 */}
              {applyError && (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-red-500/30 bg-red-500/[0.07] px-3.5 py-2.5 text-[12px] text-red-600 dark:text-red-400">
                  <span className="flex min-w-0 items-center gap-2">
                    <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                    <span className="break-words">{applyError}</span>
                  </span>
                  <div className="flex shrink-0 items-center gap-1.5">
                    <button
                      type="button"
                      disabled={applying || totalSelected === 0}
                      onClick={() => void handleApply()}
                      className="inline-flex items-center gap-1 rounded-lg bg-[var(--mote-accent)] px-2.5 py-1 text-[11.5px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-45"
                    >
                      <RefreshCw className={`h-3 w-3 ${applying ? "animate-spin" : ""}`} />
                      <span>{t("audit.retryApply")}</span>
                    </button>
                    <button
                      type="button"
                      onClick={clearApplyError}
                      aria-label={t("common.close")}
                      className="flex h-6 w-6 items-center justify-center rounded-md text-red-500/80 hover:bg-red-500/10 hover:text-red-600"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                </div>
              )}

              {/* 顶部 4 格统计账单 */}
              <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
                <StatCard
                  label={t("audit.statKept")}
                  value={report.summary.kept_count + report.summary.locked_count}
                  hint={
                    report.summary.locked_count > 0
                      ? t("audit.statLockedHint", {
                          count: report.summary.locked_count,
                        })
                      : t("audit.statKeptHint")
                  }
                  tone="green"
                />
                <StatCard
                  label={t("audit.statFix")}
                  value={
                    report.summary.fix_misplaced_count +
                    report.summary.remove_noise_count
                  }
                  hint={t("audit.statFixHint")}
                  tone="amber"
                />
                <StatCard
                  label={t("audit.statAssign")}
                  value={report.summary.assign_uncategorized_count}
                  hint={t("audit.statAssignHint")}
                  tone="accent"
                />
                <StatCard
                  label={t("audit.statMerge")}
                  value={report.summary.merge_streams_count}
                  hint={t("audit.statMergeHint")}
                  tone="neutral"
                />
              </div>

              {/* 引擎模式徽章 */}
              <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-paper)]/70 px-3 py-2 text-[11.5px] text-[var(--mote-text-secondary)]">
                <span className="inline-flex items-center gap-1.5">
                  <Sparkles className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
                  <span>
                    {report.summary.used_llm
                      ? t("audit.engineWithLlm")
                      : t("audit.engineLocalOnly")}
                  </span>
                </span>
                <span className="tabular-nums text-[var(--mote-text-muted)]">
                  {t("audit.scannedTotal", { total: report.summary.total_notes })}
                </span>
              </div>

              {totalProposed === 0 ? (
                <div className="flex flex-col items-center justify-center rounded-2xl border border-emerald-500/25 bg-emerald-500/[0.05] px-6 py-10 text-center">
                  <CheckCircle2
                    className="mb-2.5 h-9 w-9 text-emerald-500"
                    strokeWidth={1.7}
                  />
                  <p className="text-[14px] font-semibold text-[var(--mote-text)]">
                    {t("audit.allCleanTitle")}
                  </p>
                  <p className="mt-1 max-w-md text-[12px] text-[var(--mote-text-secondary)]">
                    {t("audit.allCleanDesc", {
                      count: report.summary.total_notes,
                    })}
                  </p>
                </div>
              ) : (
                <>
                  {/* 同义流合并建议 */}
                  {report.stream_merges.length > 0 && (
                    <div className="space-y-1.5">
                      <div className="flex items-center gap-1.5 text-[12px] font-medium text-[var(--mote-text)]">
                        <GitMerge className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
                        <span>{t("audit.mergesSectionTitle")}</span>
                      </div>
                      <div className="space-y-1.5">
                        {report.stream_merges.map((m) => {
                          const key = mergeProposalKey(m);
                          const checked = selectedMergeKeys.has(key);
                          return (
                            <label
                              key={key}
                              className="flex cursor-pointer items-center justify-between gap-3 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-paper)]/60 px-3 py-2 text-[12px] transition-colors hover:bg-[var(--mote-hover)]/60"
                            >
                              <div className="flex min-w-0 items-center gap-2.5">
                                <input
                                  type="checkbox"
                                  checked={checked}
                                  onChange={() => toggleMerge(key)}
                                  className="h-3.5 w-3.5 accent-[var(--mote-accent)]"
                                />
                                <div className="min-w-0">
                                  <div className="flex flex-wrap items-center gap-1.5">
                                    {m.from_topics.map((ft) => (
                                      <span
                                        key={ft}
                                        className="rounded-md bg-[var(--mote-hover)] px-1.5 py-0.5 text-[11.5px] text-[var(--mote-text-secondary)] line-through"
                                      >
                                        #{ft}
                                      </span>
                                    ))}
                                    <ArrowRight className="h-3 w-3 shrink-0 text-[var(--mote-text-muted)]" />
                                    <span className="rounded-md bg-[var(--mote-accent-soft)] px-1.5 py-0.5 text-[11.5px] font-medium text-[var(--mote-accent)]">
                                      #{m.target_topic}
                                    </span>
                                    {m.default_selected === false && (
                                      <span className="rounded-md border border-[var(--mote-border-strong)] px-1.5 py-0.5 text-[10px] text-[var(--mote-text-muted)]">
                                        {t("audit.defaultUncheckedBadge")}
                                      </span>
                                    )}
                                  </div>
                                  <p className="mt-0.5 text-[11px] text-[var(--mote-text-muted)]">
                                    {m.reason}
                                  </p>
                                </div>
                              </div>
                              <span className="shrink-0 text-[11px] tabular-nums text-[var(--mote-text-muted)]">
                                {t("audit.affectedNotes", {
                                  count: m.affected_count,
                                })}
                              </span>
                            </label>
                          );
                        })}
                      </div>
                    </div>
                  )}

                  {/* 单篇笔记待变动账单 */}
                  {report.changes.length > 0 && (
                    <div className="space-y-2">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-1">
                          {(
                            [
                              ["all", t("common.all"), report.changes.length],
                              [
                                "fix_misplaced",
                                t("audit.kindFixMisplaced"),
                                report.summary.fix_misplaced_count,
                              ],
                              [
                                "remove_noise_tag",
                                t("audit.kindRemoveNoise"),
                                report.summary.remove_noise_count,
                              ],
                              [
                                "assign_uncategorized",
                                t("audit.kindAssignUncategorized"),
                                report.summary.assign_uncategorized_count,
                              ],
                            ] as Array<[FilterTab, string, number]>
                          )
                            .filter(([tab, , cnt]) => tab === "all" || cnt > 0)
                            .map(([tab, label, cnt]) => (
                              <button
                                key={tab}
                                type="button"
                                onClick={() => setActiveTab(tab)}
                                className={`inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-[11.5px] transition-colors ${
                                  activeTab === tab
                                    ? "bg-[var(--mote-active)] font-medium text-[var(--mote-accent)]"
                                    : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                                }`}
                              >
                                <span>{label}</span>
                                <span className="tabular-nums opacity-75">
                                  {cnt}
                                </span>
                              </button>
                            ))}
                        </div>

                        <button
                          type="button"
                          onClick={toggleAllFiltered}
                          className="rounded-md px-2 py-1 text-[11.5px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                        >
                          {allFilteredSelected
                            ? t("audit.deselectAll")
                            : t("audit.selectAll")}
                        </button>
                      </div>

                      <div className="space-y-2">
                        {filteredChanges.slice(0, visibleLimit).map((item) => {
                          const checked = selectedIds.has(item.note_id);
                          const badge = kindMeta(item.change_kind);
                          return (
                            <div
                              key={item.note_id}
                              className={`rounded-xl border p-3 transition-colors ${
                                checked
                                  ? "border-[var(--mote-border-strong)] bg-[var(--mote-paper)]/80"
                                  : "border-[var(--mote-border)]/70 bg-[var(--mote-paper)]/30 opacity-65"
                              }`}
                            >
                              <div className="flex items-start gap-2.5">
                                <input
                                  type="checkbox"
                                  checked={checked}
                                  onChange={() => toggleNote(item.note_id)}
                                  className="mt-1 h-3.5 w-3.5 shrink-0 accent-[var(--mote-accent)]"
                                />
                                <div className="min-w-0 flex-1">
                                  <div className="flex items-center justify-between gap-2">
                                    <button
                                      type="button"
                                      onClick={() => {
                                        closeModal();
                                        void selectNote(item.note_id, false);
                                      }}
                                      className="truncate text-left text-[13px] font-medium text-[var(--mote-text)] hover:text-[var(--mote-accent)] hover:underline"
                                    >
                                      {item.title}
                                    </button>
                                    <div className="flex shrink-0 items-center gap-1.5">
                                      {item.touches_imported && (
                                        <span className="rounded-md border border-sky-500/30 bg-sky-500/10 px-1.5 py-0.5 text-[10px] text-sky-700 dark:text-sky-300">
                                          {t("audit.importedTagBadge")}
                                        </span>
                                      )}
                                      <span
                                        className={`shrink-0 rounded-md border px-1.5 py-0.5 text-[10.5px] font-medium ${badge.cls}`}
                                      >
                                        {badge.label}
                                      </span>
                                    </div>
                                  </div>

                                  {item.snippet && item.snippet !== item.title && (
                                    <p className="mt-0.5 truncate text-[11.5px] text-[var(--mote-text-muted)]">
                                      {item.snippet}
                                    </p>
                                  )}

                                  {/* 旧流 -> 新流 diff */}
                                  <div className="mt-2 flex flex-wrap items-center gap-1.5 text-[11.5px]">
                                    {item.old_topics.length === 0 ? (
                                      <span className="rounded-md bg-[var(--mote-hover)] px-1.5 py-0.5 text-[var(--mote-text-muted)]">
                                        {t("audit.uncategorizedBadge")}
                                      </span>
                                    ) : (
                                      item.old_topics.map((tp) => {
                                        const removed = !item.new_topics.includes(tp);
                                        return (
                                          <span
                                            key={`old-${tp}`}
                                            className={`inline-flex items-center gap-0.5 rounded-md px-1.5 py-0.5 ${
                                              removed
                                                ? "bg-rose-500/10 text-rose-600 line-through dark:text-rose-400"
                                                : "bg-[var(--mote-hover)] text-[var(--mote-text-secondary)]"
                                            }`}
                                          >
                                            <Hash className="h-2.5 w-2.5 opacity-70" />
                                            <span>{tp}</span>
                                          </span>
                                        );
                                      })
                                    )}

                                    <ArrowRight className="h-3 w-3 shrink-0 text-[var(--mote-text-muted)]" />

                                    {item.new_topics.length === 0 ? (
                                      <span className="rounded-md border border-dashed border-[var(--mote-border-strong)] px-1.5 py-0.5 text-[var(--mote-text-secondary)]">
                                        {t("audit.leaveInAllBadge")}
                                      </span>
                                    ) : (
                                      item.new_topics.map((tp) => {
                                        const added = !item.old_topics.includes(tp);
                                        const isNewStream =
                                          item.new_stream_names?.includes(tp) ?? false;
                                        return (
                                          <span
                                            key={`new-${tp}`}
                                            className={`inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 font-medium ${
                                              added
                                                ? "bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]"
                                                : "bg-[var(--mote-hover)] text-[var(--mote-text)]"
                                            }`}
                                          >
                                            <Hash className="h-2.5 w-2.5 opacity-75" />
                                            <span>{tp}</span>
                                            {isNewStream && (
                                              <span className="rounded bg-[var(--mote-accent)]/15 px-1 text-[9.5px] font-semibold leading-tight text-[var(--mote-accent)]">
                                                {t("audit.newStreamBadge")}
                                              </span>
                                            )}
                                          </span>
                                        );
                                      })
                                    )}
                                  </div>

                                  <p className="mt-1.5 flex items-center gap-1 text-[11px] text-[var(--mote-text-secondary)]">
                                    <Wrench className="h-3 w-3 shrink-0 opacity-60" />
                                    <span>{item.reason}</span>
                                  </p>
                                </div>
                              </div>
                            </div>
                          );
                        })}

                        {filteredChanges.length > visibleLimit && (
                          <div className="flex items-center justify-center pt-1">
                            <button
                              type="button"
                              onClick={() =>
                                setVisibleLimit((prev) => prev + AUDIT_PAGE_SIZE)
                              }
                              className="rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-3.5 py-1.5 text-[11.5px] font-medium text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                            >
                              {locale === "en"
                                ? `Show more (${filteredChanges.length - visibleLimit} remaining)`
                                : `加载更多（剩余 ${filteredChanges.length - visibleLimit} 条）`}
                            </button>
                          </div>
                        )}
                      </div>
                    </div>
                  )}
                </>
              )}
            </div>
          ) : null}
        </div>

        {/* 底部操作栏 */}
        <div className="flex items-center justify-between gap-3 border-t border-[var(--mote-border)] px-5 py-3">
          <button
            type="button"
            disabled={auditing || applying}
            onClick={() => void startAudit()}
            className="inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-45"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${auditing ? "animate-spin" : ""}`} />
            <span>{t("audit.rerun")}</span>
          </button>

          <div className="flex items-center gap-2">
            <button
              type="button"
              disabled={applying}
              onClick={closeModal}
              className="rounded-lg border border-[var(--mote-border-strong)] px-3 py-1.5 text-[12px] font-medium text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-45"
            >
              {totalProposed === 0 ? t("common.close") : t("common.cancel")}
            </button>

            {report && totalProposed > 0 && (
              <button
                type="button"
                disabled={applying || totalSelected === 0}
                onClick={() => void handleApply()}
                className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--mote-accent)] px-3.5 py-1.5 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-45"
              >
                {applying ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Check className="h-3.5 w-3.5" />
                )}
                <span>
                  {applying
                    ? t("audit.applying")
                    : t("audit.applySelected", { count: totalSelected })}
                </span>
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

function StatCard({
  label,
  value,
  hint,
  tone,
}: {
  label: string;
  value: number;
  hint: string;
  tone: "green" | "amber" | "accent" | "neutral";
}) {
  const toneCls =
    tone === "green"
      ? "border-emerald-500/25 bg-emerald-500/[0.06] text-emerald-600 dark:text-emerald-400"
      : tone === "amber"
        ? "border-amber-500/25 bg-amber-500/[0.06] text-amber-600 dark:text-amber-400"
        : tone === "accent"
          ? "border-[var(--mote-accent)]/25 bg-[var(--mote-accent-soft)]/55 text-[var(--mote-accent)]"
          : "border-[var(--mote-border)] bg-[var(--mote-paper)]/60 text-[var(--mote-text)]";

  return (
    <div className={`rounded-xl border px-3 py-2.5 ${toneCls}`}>
      <div className="text-[11px] font-medium opacity-85">{label}</div>
      <div className="mt-0.5 text-[20px] font-semibold leading-tight tabular-nums">
        {value}
      </div>
      <div className="mt-0.5 truncate text-[10.5px] text-[var(--mote-text-muted)]">
        {hint}
      </div>
    </div>
  );
}
