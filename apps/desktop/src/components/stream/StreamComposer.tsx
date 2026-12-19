import React, { useEffect, useRef, useState } from "react";
import { Maximize2, CornerDownLeft, Mic, FileAudio, CheckSquare, Trash2, Sparkles } from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import { moteApi } from "@/lib/moteApi";
import { getViewTopics, type SearchHit } from "@/types/mote";

export const StreamComposer = React.memo(function StreamComposer() {
  const { t } = useI18n();
  const view = useMoteStore((s) => s.view);
  // 仅在回收站视角订阅轻量的布尔状态，普通视图 0 次无关卡片重绘
  const hasTrashCards = useMoteStore(
    (s) => s.view.kind === "trash" && s.streamOrderIds.length > 0,
  );
  const allTrashSelected = useMoteStore(
    (s) =>
      s.view.kind === "trash" &&
      s.streamOrderIds.length > 0 &&
      s.selectedTrashCount >= s.streamOrderIds.length &&
      s.streamOrderIds.every((id) => Boolean(s.selectedTrashIds[id])),
  );
  const trashSelectMode = useMoteStore((s) => s.view.kind === "trash" && s.trashSelectMode);
  const composerFocusNonce = useMoteStore((s) => s.composerFocusNonce);
  const hasActiveRecording = useMoteStore((s) => Boolean(s.activeRecording));
  const createNewNote = useMoteStore((s) => s.createNewNote);
  const openFocusDraft = useMoteStore((s) => s.openFocusDraft);
  const openFocusModal = useMoteStore((s) => s.openFocusModal);
  const createAndStartRecording = useMoteStore((s) => s.createAndStartRecording);
  const createAndImportAudioFile = useMoteStore((s) => s.createAndImportAudioFile);
  const enterTrashSelectMode = useMoteStore((s) => s.enterTrashSelectMode);
  const exitTrashSelectMode = useMoteStore((s) => s.exitTrashSelectMode);
  const toggleSelectAllTrash = useMoteStore((s) => s.toggleSelectAllTrash);
  const emptyTrashAll = useMoteStore((s) => s.emptyTrashAll);

  const [draft, setDraft] = useState("");
  const [committedDraft, setCommittedDraft] = useState("");
  const [focused, setFocused] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [confirmEmptyTrash, setConfirmEmptyTrash] = useState(false);
  const [emptyingTrash, setEmptyingTrash] = useState(false);
  const [relatedSuggestions, setRelatedSuggestions] = useState<SearchHit[]>([]);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const composingRef = useRef(false);
  const suggestSeqRef = useRef(0);
  const suggestTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    if (view.kind !== "trash" || !hasTrashCards) {
      setConfirmEmptyTrash(false);
    }
  }, [view.kind, hasTrashCards]);

  useEffect(() => {
    if (composerFocusNonce > 0) {
      textareaRef.current?.focus();
    }
  }, [composerFocusNonce]);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(260, Math.max(46, el.scrollHeight))}px`;
  }, [draft]);

  // P3 写作中主动推送：停顿 600ms 静默召回 1~3 条高度相关的旧卡片，严格遵守 IME 与竞态守卫
  useEffect(() => {
    if (suggestTimerRef.current) {
      clearTimeout(suggestTimerRef.current);
      suggestTimerRef.current = null;
    }
    const q = committedDraft.trim();
    if (view.kind === "trash" || !focused || q.length < 8) {
      suggestSeqRef.current += 1;
      if (q.length < 8 || view.kind === "trash") {
        setRelatedSuggestions([]);
      }
      return;
    }

    const seq = ++suggestSeqRef.current;
    suggestTimerRef.current = setTimeout(() => {
      void moteApi
        .searchNotes({ query: q, limit: 3, mode: "hybrid" })
        .then((hits) => {
          if (seq !== suggestSeqRef.current) return;
          setRelatedSuggestions(hits.slice(0, 3));
        })
        .catch(() => {
          // 写作中联想偶发失败静默忽略，绝不打断输入
        });
    }, 600);

    return () => {
      if (suggestTimerRef.current) {
        clearTimeout(suggestTimerRef.current);
        suggestTimerRef.current = null;
      }
    };
  }, [committedDraft, focused, view.kind]);

  if (view.kind === "trash") {
    const hasCards = hasTrashCards;
    const allSelected = allTrashSelected;

    return (
      <div className="mt-5 flex flex-wrap items-center justify-between gap-3 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/85 px-4 py-2.5 text-[12.5px]">
        <span className="min-w-0 flex-1 text-[var(--mote-text-secondary)]">
          {trashSelectMode ? t("trash.selectHint") : t("composer.trashNotice")}
        </span>

        {hasCards && (
          <div className="flex shrink-0 items-center gap-1.5">
            {trashSelectMode ? (
              <>
                <button
                  type="button"
                  onClick={toggleSelectAllTrash}
                  className="rounded-lg px-2.5 py-1 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  {allSelected ? t("trash.deselectAll") : t("trash.selectAll")}
                </button>
                <button
                  type="button"
                  onClick={exitTrashSelectMode}
                  className="rounded-lg bg-[var(--mote-hover)] px-2.5 py-1 text-[12px] font-medium text-[var(--mote-text)] transition-colors hover:opacity-85"
                >
                  {t("trash.doneSelecting")}
                </button>
              </>
            ) : confirmEmptyTrash ? (
              <>
                <button
                  type="button"
                  disabled={emptyingTrash}
                  onClick={async () => {
                    setEmptyingTrash(true);
                    try {
                      await emptyTrashAll();
                      setConfirmEmptyTrash(false);
                    } finally {
                      setEmptyingTrash(false);
                    }
                  }}
                  className="rounded-lg bg-[var(--mote-danger)] px-2.5 py-1 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-50"
                >
                  {emptyingTrash ? t("common.deleting") : t("trash.confirmEmpty")}
                </button>
                <button
                  type="button"
                  disabled={emptyingTrash}
                  onClick={() => setConfirmEmptyTrash(false)}
                  className="rounded-lg px-2 py-1 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  {t("common.cancel")}
                </button>
              </>
            ) : (
              <>
                <button
                  type="button"
                  onClick={enterTrashSelectMode}
                  className="flex items-center gap-1 rounded-lg px-2.5 py-1 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  <CheckSquare className="h-3.5 w-3.5" strokeWidth={1.7} />
                  <span>{t("trash.select")}</span>
                </button>
                <button
                  type="button"
                  onClick={() => setConfirmEmptyTrash(true)}
                  className="flex items-center gap-1 rounded-lg px-2.5 py-1 text-[12px] text-[var(--mote-danger)] transition-colors hover:bg-[var(--mote-danger-soft)]"
                >
                  <Trash2 className="h-3.5 w-3.5" strokeWidth={1.7} />
                  <span>{t("trash.empty")}</span>
                </button>
              </>
            )}
          </div>
        )}
      </div>
    );
  }

  const clearDraftState = () => {
    setDraft("");
    setCommittedDraft("");
    suggestSeqRef.current += 1;
    setRelatedSuggestions([]);
  };

  const handleSubmit = async (openFocus = false) => {
    const text = draft.trim();
    if (!text) {
      if (openFocus) {
        clearDraftState();
        openFocusDraft();
      }
      return;
    }
    if (submitting) return;
    setSubmitting(true);
    try {
      await createNewNote(text, { openFocus });
      clearDraftState();
    } finally {
      setSubmitting(false);
    }
  };

  const handleQuickRecord = async () => {
    if (submitting) return;
    setSubmitting(true);
    try {
      const created = await createAndStartRecording({
        initialBody: draft.trim(),
        openFocus: false,
      });
      if (created) {
        clearDraftState();
      }
    } finally {
      setSubmitting(false);
    }
  };

  const handleQuickImportAudio = async () => {
    if (submitting) return;
    setSubmitting(true);
    try {
      const created = await createAndImportAudioFile({
        initialBody: draft.trim(),
        openFocus: true,
      });
      if (created) {
        clearDraftState();
      }
    } finally {
      setSubmitting(false);
    }
  };

  const currentTopic = getViewTopics(view)[0] ?? null;
  const placeholderText = currentTopic
    ? t("composer.placeholderTopic", { topic: currentTopic })
    : t("composer.placeholderAll");

  return (
    <div
      onMouseDown={(e) => {
        if (e.button !== 0) return;
        const target = e.target as HTMLElement | null;
        if (target && !target.closest("textarea, button, a")) {
          e.preventDefault();
          textareaRef.current?.focus();
        }
      }}
      className={`mt-5 rounded-[14px] bg-[var(--mote-card-fresh)] px-5 py-3.5 transition-shadow duration-150 ${
        focused
          ? "shadow-[var(--mote-card-shadow-focus)]"
          : "shadow-[var(--mote-card-shadow)] hover:shadow-[var(--mote-card-shadow-hover)]"
      }`}
    >
      <textarea
        ref={textareaRef}
        value={draft}
        readOnly={submitting}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        onCompositionStart={() => {
          composingRef.current = true;
        }}
        onCompositionEnd={(e) => {
          composingRef.current = false;
          if (submitting) return;
          const val = e.currentTarget.value;
          setDraft(val);
          setCommittedDraft(val);
        }}
        onChange={(e) => {
          if (submitting) return;
          const val = e.target.value;
          setDraft(val);
          if (!composingRef.current) {
            setCommittedDraft(val);
          }
        }}
        onKeyDown={(e) => {
          if (submitting || isImeComposing(e)) return;
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            void handleSubmit(false);
          } else if (
            (e.metaKey || e.ctrlKey) &&
            e.shiftKey &&
            e.key.toLowerCase() === "f"
          ) {
            e.preventDefault();
            void handleSubmit(true);
          }
        }}
        placeholder={placeholderText}
        rows={2}
        className={`w-full resize-none bg-transparent text-[15px] leading-[1.72] text-[var(--mote-text)] caret-[var(--mote-accent)] outline-none placeholder:text-[var(--mote-text-muted)]/65 ${
          submitting ? "opacity-75" : ""
        }`}
      />

      <div className="mt-1.5 flex items-center justify-between">
        <div className="flex flex-wrap items-center gap-1.5">
          {currentTopic && (
            <span className="rounded-md bg-[var(--mote-active)] px-2 py-0.5 text-[11px] text-[var(--mote-accent)]">
              {currentTopic}
            </span>
          )}
        </div>

        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => void handleQuickRecord()}
            disabled={submitting}
            title={
              hasActiveRecording
                ? t("composer.recordingTooltip")
                : t("composer.quickRecordTooltip")
            }
            aria-label={
              hasActiveRecording
                ? t("composer.recordingTooltip")
                : t("composer.quickRecordTooltip")
            }
            className={`flex h-7 items-center justify-center rounded-lg transition-colors ${
              hasActiveRecording
                ? "gap-1 bg-[var(--mote-danger-soft)] px-2 text-[11.5px] text-[var(--mote-danger)]"
                : "w-7 text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            }`}
          >
            {hasActiveRecording ? (
              <>
                <span className="anim-breathe h-1.5 w-1.5 rounded-full bg-[var(--mote-danger)]" />
                <span>{t("composer.recording")}</span>
              </>
            ) : (
              <Mic className="h-3.5 w-3.5" />
            )}
          </button>

          <button
            type="button"
            onClick={() => void handleQuickImportAudio()}
            disabled={submitting}
            title={t("composer.importAudioTooltip")}
            aria-label={t("composer.importAudioTooltip")}
            className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-40"
          >
            <FileAudio className="h-3.5 w-3.5" />
          </button>

          <button
            type="button"
            onClick={() => void handleSubmit(true)}
            disabled={submitting}
            title={t("composer.focusTooltip")}
            className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <Maximize2 className="h-3.5 w-3.5" />
          </button>

          <button
            type="button"
            onClick={() => void handleSubmit(false)}
            disabled={submitting || !draft.trim()}
            title={t("composer.saveTooltip")}
            className="flex h-7 w-7 items-center justify-center rounded-lg bg-[var(--mote-accent)] text-white transition-opacity hover:opacity-90 disabled:opacity-25"
          >
            <CornerDownLeft className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {focused && relatedSuggestions.length > 0 && (
        <div className="mt-2 flex flex-wrap items-center gap-1.5 border-t border-[var(--mote-border)]/70 pt-2">
          <span className="inline-flex shrink-0 items-center gap-1 text-[11px] text-[var(--mote-text-muted)]">
            <Sparkles className="h-3 w-3 text-[var(--mote-accent)]/80" strokeWidth={1.8} />
            <span>{t("composer.relatedHint")}</span>
          </span>
          {relatedSuggestions.map((hit) => {
            const firstTopic = hit.note.topics?.[0] ?? null;
            return (
              <button
                key={hit.note.id}
                type="button"
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => void openFocusModal(hit.note.id)}
                title={hit.note.title}
                className="inline-flex max-w-[220px] items-center gap-1 rounded-md border border-[var(--mote-border)] bg-[var(--mote-paper)]/80 px-2 py-0.5 text-[11.5px] text-[var(--mote-text-secondary)] transition-colors hover:border-[var(--mote-accent)]/40 hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
              >
                <span className="truncate">{hit.note.title}</span>
                {firstTopic && (
                  <span className="shrink-0 text-[10.5px] text-[var(--mote-accent)]/85">
                    #{firstTopic}
                  </span>
                )}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
});
