import { useEffect, useRef, useState } from "react";
import { Maximize2, CornerDownLeft, Mic, CheckSquare, Trash2 } from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";

export function StreamComposer() {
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
  const createAndStartRecording = useMoteStore((s) => s.createAndStartRecording);
  const enterTrashSelectMode = useMoteStore((s) => s.enterTrashSelectMode);
  const exitTrashSelectMode = useMoteStore((s) => s.exitTrashSelectMode);
  const toggleSelectAllTrash = useMoteStore((s) => s.toggleSelectAllTrash);
  const emptyTrashAll = useMoteStore((s) => s.emptyTrashAll);

  const [draft, setDraft] = useState("");
  const [focused, setFocused] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [confirmEmptyTrash, setConfirmEmptyTrash] = useState(false);
  const [emptyingTrash, setEmptyingTrash] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);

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

  const handleSubmit = async (openFocus = false) => {
    const text = draft.trim();
    if (!text) {
      if (openFocus) {
        setDraft("");
        openFocusDraft();
      }
      return;
    }
    if (submitting) return;
    setSubmitting(true);
    try {
      await createNewNote(text, { openFocus });
      setDraft("");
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
        setDraft("");
      }
    } finally {
      setSubmitting(false);
    }
  };

  const placeholderText =
    view.kind === "topic"
      ? t("composer.placeholderTopic", { topic: view.topic })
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
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (isImeComposing(e)) return;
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
        className="w-full resize-none bg-transparent text-[15px] leading-[1.72] text-[var(--mote-text)] caret-[var(--mote-accent)] outline-none placeholder:text-[var(--mote-text-muted)]/65"
      />

      <div className="mt-1.5 flex items-center justify-between">
        <div className="flex items-center">
          {view.kind === "topic" && (
            <span className="rounded-md bg-[var(--mote-active)] px-2 py-0.5 text-[11px] text-[var(--mote-accent)]">
              {view.topic}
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
    </div>
  );
}
