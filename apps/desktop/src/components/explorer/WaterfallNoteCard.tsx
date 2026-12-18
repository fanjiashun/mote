import { useEffect, useMemo, useRef, type MutableRefObject } from "react";
import { CheckSquare, Loader2, Mic, Plus, X } from "lucide-react";
import {
  formatRelativeTime,
  isImeComposing,
  stripMarkdownPreview,
} from "@/lib/ime";
import type { NoteSummary } from "@/types/mote";
import { getStreamSpectrumColor, type ExplorerCopy } from "./explorerUtils";

export interface WaterfallNoteCardProps {
  note: NoteSummary;
  accentMain: string;
  isDark: boolean;
  allStreamNames: string[];
  armedTagKey: string | null;
  isAdding: boolean;
  addTagQuery: string;
  isBusy: boolean;
  addTagComposingRef: MutableRefObject<boolean>;
  copy: ExplorerCopy;
  onOpen: () => void;
  onArmTag: (key: string) => void;
  onRemoveTag: (topic: string) => void;
  onToggleAdd: () => void;
  onCloseAdd: () => void;
  onAddQueryChange: (q: string) => void;
  onPickAddTopic: (topic: string) => void;
}

/**
 * 右侧星光瀑布笔记卡片：
 * 遵循“不要求用户维护”，`+` 添加标签按钮仅在悬停或编辑态显现，点击已有标签露 `×` 删除。
 */
export function WaterfallNoteCard({
  note,
  accentMain,
  isDark,
  allStreamNames,
  armedTagKey,
  isAdding,
  addTagQuery,
  isBusy,
  addTagComposingRef,
  copy,
  onOpen,
  onArmTag,
  onRemoveTag,
  onToggleAdd,
  onCloseAdd,
  onAddQueryChange,
  onPickAddTopic,
}: WaterfallNoteCardProps) {
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (isAdding) {
      inputRef.current?.focus();
    }
  }, [isAdding]);

  const leftCol = note.topics[0]
    ? getStreamSpectrumColor(note.topics[0], isDark)
    : accentMain;

  const trimmedAdd = addTagQuery.trim();
  const lowerAdd = trimmedAdd.toLowerCase();

  const candidateStreams = useMemo(() => {
    return allStreamNames
      .filter(
        (name) =>
          !note.topics.includes(name) &&
          (!lowerAdd || name.toLowerCase().includes(lowerAdd)),
      )
      .slice(0, 7);
  }, [allStreamNames, note.topics, lowerAdd]);

  const exactExists = useMemo(
    () =>
      lowerAdd.length > 0 &&
      (allStreamNames.some((n) => n.toLowerCase() === lowerAdd) ||
        note.topics.some((t) => t.toLowerCase() === lowerAdd)),
    [allStreamNames, note.topics, lowerAdd],
  );

  const summaryText = note.summary ? stripMarkdownPreview(note.summary) : "";

  return (
    <article
      onClick={(e) => {
        e.stopPropagation();
        onOpen();
      }}
      className="group relative cursor-pointer rounded-xl border border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/86 p-3 pl-3.5 shadow-sm backdrop-blur-md transition-all hover:border-[var(--mote-accent)]/55 hover:bg-[var(--mote-card-fresh)]"
    >
      <span
        aria-hidden="true"
        className="absolute top-2.5 bottom-2.5 left-0 w-[3px] rounded-full"
        style={{
          background: `linear-gradient(180deg, ${leftCol}, ${accentMain})`,
        }}
      />

      <div className="flex items-start justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5">
          <h4 className="truncate text-[12.5px] font-semibold text-[var(--mote-text)]">
            {note.title.trim() || copy.untitledNote}
          </h4>
          {note.has_audio && (
            <Mic className="h-3 w-3 shrink-0 text-[var(--mote-text-muted)]" />
          )}
          {note.has_todo && (
            <CheckSquare className="h-3 w-3 shrink-0 text-[var(--mote-text-muted)]" />
          )}
        </div>
        <span className="shrink-0 font-mono text-[10.5px] text-[var(--mote-text-muted)]">
          {formatRelativeTime(note.updated_at || note.created_at)}
        </span>
      </div>

      {summaryText && (
        <p className="mt-1 line-clamp-2 text-[11.5px] leading-relaxed text-[var(--mote-text-secondary)]">
          {summaryText}
        </p>
      )}

      <div
        onClick={(e) => e.stopPropagation()}
        className="mt-2 flex flex-wrap items-center gap-1.5"
      >
        {note.topics.map((topic) => {
          const tagKey = `${note.id}||${topic}`;
          const armed = armedTagKey === tagKey;
          const col = getStreamSpectrumColor(topic, isDark);
          return (
            <span
              key={topic}
              role="button"
              tabIndex={0}
              title={armed ? copy.clickCrossToRemove : copy.clickTagToArm}
              onClick={() => onArmTag(tagKey)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onArmTag(tagKey);
                }
              }}
              className={`inline-flex cursor-pointer items-center gap-1 rounded-md border px-1.5 py-0.5 text-[11px] transition-colors ${
                armed
                  ? "border-[var(--mote-danger)]/60 bg-[var(--mote-danger-soft)] text-[var(--mote-text)]"
                  : "border-[var(--mote-border)] bg-[var(--mote-surface)]/80 text-[var(--mote-text-secondary)] hover:border-[var(--mote-border-strong)]"
              }`}
            >
              <span
                className="h-1.5 w-1.5 shrink-0 rounded-full"
                style={{ backgroundColor: col }}
              />
              <span className="max-w-[110px] truncate">#{topic}</span>
              {armed && (
                <button
                  type="button"
                  disabled={isBusy}
                  onClick={(e) => {
                    e.stopPropagation();
                    onRemoveTag(topic);
                  }}
                  aria-label={`${copy.clickCrossToRemove} #${topic}`}
                  className="-mr-0.5 ml-0.5 inline-flex h-4 w-4 items-center justify-center rounded text-[var(--mote-danger)] transition-colors hover:bg-[var(--mote-danger)]/20"
                >
                  <X className="h-2.5 w-2.5" strokeWidth={2.4} />
                </button>
              )}
            </span>
          );
        })}

        <button
          type="button"
          disabled={isBusy}
          onClick={onToggleAdd}
          title={copy.addTagTooltip}
          aria-label={copy.addTagTooltip}
          className={`inline-flex h-5 w-5 items-center justify-center rounded-md border border-dashed text-[11px] transition-all ${
            isAdding
              ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)] text-[var(--mote-accent)] opacity-100"
              : "border-[var(--mote-border-strong)] text-[var(--mote-text-muted)] opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:border-[var(--mote-accent)] hover:text-[var(--mote-accent)]"
          }`}
        >
          {isBusy ? (
            <Loader2 className="h-2.5 w-2.5 animate-spin" />
          ) : (
            <Plus className="h-3 w-3" strokeWidth={2} />
          )}
        </button>
      </div>

      {isAdding && (
        <div
          onClick={(e) => e.stopPropagation()}
          className="mt-2 space-y-1.5 rounded-xl border border-[var(--mote-accent)]/40 bg-[var(--mote-surface-elevated)] p-2 shadow-xl"
        >
          <div className="flex items-center gap-1.5">
            <input
              ref={inputRef}
              type="text"
              value={addTagQuery}
              onCompositionStart={() => {
                addTagComposingRef.current = true;
              }}
              onCompositionEnd={(e) => {
                addTagComposingRef.current = false;
                onAddQueryChange(e.currentTarget.value);
              }}
              onChange={(e) => onAddQueryChange(e.target.value)}
              onKeyDown={(e) => {
                if (isImeComposing(e) || addTagComposingRef.current) return;
                if (e.key === "Enter") {
                  e.preventDefault();
                  if (candidateStreams.length > 0) {
                    const exactMatch = trimmedAdd
                      ? candidateStreams.find((n) => n.toLowerCase() === lowerAdd)
                      : undefined;
                    onPickAddTopic(exactMatch ?? candidateStreams[0]);
                  } else if (trimmedAdd) {
                    onPickAddTopic(trimmedAdd);
                  }
                } else if (e.key === "Escape") {
                  e.stopPropagation();
                  onCloseAdd();
                }
              }}
              placeholder={copy.addTagPlaceholder}
              className="h-7 flex-1 rounded-lg border border-[var(--mote-border)] bg-[var(--mote-card-fresh)] px-2.5 text-[11.5px] text-[var(--mote-text)] outline-none placeholder:text-[var(--mote-text-muted)] focus:border-[var(--mote-accent)]"
            />
            <button
              type="button"
              onClick={onCloseAdd}
              aria-label={copy.cancelBtn}
              className="flex h-6 w-6 items-center justify-center rounded-lg text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            >
              <X className="h-3 w-3" />
            </button>
          </div>

          <div className="mote-scroll max-h-[144px] space-y-0.5 overflow-y-auto">
            {candidateStreams.map((name) => (
              <button
                key={name}
                type="button"
                onClick={() => onPickAddTopic(name)}
                className="flex w-full items-center justify-between gap-2 rounded-lg px-2 py-1.5 text-left text-[11.5px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-accent-soft)]"
              >
                <span className="inline-flex min-w-0 items-center gap-1.5 truncate">
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full"
                    style={{
                      backgroundColor: getStreamSpectrumColor(name, isDark),
                    }}
                  />
                  <span className="truncate">#{name}</span>
                </span>
                <Plus className="h-3 w-3 shrink-0 text-[var(--mote-text-muted)]" />
              </button>
            ))}

            {trimmedAdd && !exactExists && (
              <button
                type="button"
                onClick={() => onPickAddTopic(trimmedAdd)}
                className="flex w-full items-center gap-1.5 rounded-lg px-2 py-1.5 text-left text-[11.5px] font-medium text-[var(--mote-accent)] transition-colors hover:bg-[var(--mote-accent-soft)]"
              >
                <span>{copy.createAndAddTag(trimmedAdd)}</span>
              </button>
            )}

            {candidateStreams.length === 0 && (!trimmedAdd || exactExists) && (
              <div className="px-2 py-1.5 text-[11px] text-[var(--mote-text-muted)]">
                {copy.noMoreCandidateStreams}
              </div>
            )}
          </div>
        </div>
      )}
    </article>
  );
}
