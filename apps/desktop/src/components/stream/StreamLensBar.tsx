import { useEffect, useMemo, useRef, useState } from "react";
import {
  Search,
  X,
  CheckSquare,
  Image as ImageIcon,
  Code2,
  Inbox,
  Mic,
} from "lucide-react";
import { isLensActive, useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import { getViewTopics } from "@/types/mote";

export function StreamLensBar() {
  const { t } = useI18n();
  const view = useMoteStore((s) => s.view);
  const lens = useMoteStore((s) => s.lens);
  const lensOpen = useMoteStore((s) => s.lensOpen);
  const totalMatched = useMoteStore((s) => s.totalMatched);
  const setLens = useMoteStore((s) => s.setLens);
  const clearLens = useMoteStore((s) => s.clearLens);
  const setLensOpen = useMoteStore((s) => s.setLensOpen);

  const [queryDraft, setQueryDraft] = useState(lens.query);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const composingRef = useRef(false);

  const currentTopic = useMemo(() => getViewTopics(view)[0] ?? null, [view]);
  const active = isLensActive(lens);
  const visible = lensOpen || active;

  useEffect(() => {
    setQueryDraft(lens.query);
  }, [lens.query]);

  useEffect(() => {
    if (lensOpen) {
      inputRef.current?.focus();
    }
  }, [lensOpen]);

  useEffect(() => {
    return () => {
      if (timerRef.current) clearTimeout(timerRef.current);
    };
  }, []);

  if (!visible || view.kind === "explorer") return null;

  const scheduleLensQuery = (val: string) => {
    if (timerRef.current) clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => {
      void setLens({ query: val });
    }, 180);
  };

  const handleQueryChange = (val: string) => {
    setQueryDraft(val);
    if (composingRef.current) return;
    scheduleLensQuery(val);
  };

  const isTrash = view.kind === "trash";

  return (
    <div className="sticky top-0 z-10 border-b border-[var(--mote-border)] bg-[var(--mote-paper)]">
      {/* 关键词与形态筛选栏 */}
      <div className="mx-auto flex w-full max-w-[760px] flex-wrap items-center gap-2 px-6 py-2">
        <div className="relative flex min-w-[160px] flex-1 items-center">
          <Search
            className="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-[var(--mote-text-muted)]"
            strokeWidth={1.8}
          />
          <input
            ref={inputRef}
            type="text"
            value={queryDraft}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={(e) => {
              composingRef.current = false;
              scheduleLensQuery(e.currentTarget.value);
            }}
            onChange={(e) => handleQueryChange(e.target.value)}
            onKeyDown={(e) => {
              if (isImeComposing(e)) return;
              if (e.key === "Escape") {
                if (queryDraft) {
                  handleQueryChange("");
                } else {
                  setLensOpen(false);
                }
              }
            }}
            placeholder={
              currentTopic
                ? t("lens.placeholderTopic", { topic: currentTopic })
                : view.kind === "trash"
                  ? t("lens.placeholderTrash")
                  : t("lens.placeholderAll")
            }
            className="h-7 w-full rounded-lg border border-[var(--mote-border)] bg-[var(--mote-card-fresh)] pl-8 pr-7 text-[12.5px] text-[var(--mote-text)] outline-none transition-colors placeholder:text-[var(--mote-text-muted)] focus:border-[var(--mote-accent)]"
          />
          {queryDraft && (
            <button
              type="button"
              onClick={() => handleQueryChange("")}
              className="absolute right-2 rounded p-0.5 text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
            >
              <X className="h-3 w-3" />
            </button>
          )}
        </div>

        {!isTrash && (
          <div className="flex flex-wrap items-center gap-1">
            <LensChip
              active={lens.noteKind === "meeting"}
              onClick={() =>
                void setLens({
                  noteKind: lens.noteKind === "meeting" ? null : "meeting",
                })
              }
              icon={<Mic className="h-3 w-3" />}
              label={t("filter.meeting")}
            />
            <LensChip
              active={lens.hasTodo}
              onClick={() => void setLens({ hasTodo: !lens.hasTodo })}
              icon={<CheckSquare className="h-3 w-3" />}
              label={t("filter.todo")}
            />
            <LensChip
              active={lens.hasImage}
              onClick={() => void setLens({ hasImage: !lens.hasImage })}
              icon={<ImageIcon className="h-3 w-3" />}
              label={t("filter.image")}
            />
            <LensChip
              active={lens.hasCode}
              onClick={() => void setLens({ hasCode: !lens.hasCode })}
              icon={<Code2 className="h-3 w-3" />}
              label={t("filter.code")}
            />
            {view.kind === "all" && (
              <LensChip
                active={lens.uncategorizedOnly}
                onClick={() =>
                  void setLens({ uncategorizedOnly: !lens.uncategorizedOnly })
                }
                icon={<Inbox className="h-3 w-3" />}
                label={t("filter.uncategorized")}
              />
            )}
          </div>
        )}

        <div className="ml-auto flex items-center gap-1">
          {active && (
            <span className="px-1 text-[11.5px] tabular-nums text-[var(--mote-accent)]">
              {t("lens.matchedCount", { count: totalMatched })}
            </span>
          )}
          <button
            type="button"
            onClick={() => (active ? void clearLens() : setLensOpen(false))}
            title={active ? t("lens.clearAndClose") : t("lens.close")}
            className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  );
}

function LensChip({
  active,
  onClick,
  icon,
  label,
}: {
  active: boolean;
  onClick: () => void;
  icon: React.ReactNode;
  label: string;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`flex h-7 items-center gap-1 rounded-lg border px-2 text-[11.5px] transition-colors ${
        active
          ? "border-[var(--mote-accent)]/50 bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]"
          : "border-transparent text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
      }`}
    >
      {icon}
      <span className="hidden sm:inline">{label}</span>
    </button>
  );
}
