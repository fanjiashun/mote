import { useMemo } from "react";
import { ChevronsUp } from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";

export function TimelineScrubber() {
  const { t } = useI18n();
  const months = useMoteStore((s) => s.timelineMonths);
  const anchoredMode = useMoteStore((s) => s.anchoredMode);
  const hasNewer = useMoteStore((s) => s.hasNewer);
  const activeMonth = useMoteStore((s) => {
    const firstId = s.streamOrderIds[0];
    return firstId ? (s.cardsById[firstId]?.note.created_at.slice(0, 7) ?? null) : null;
  });
  const jumpToMonth = useMoteStore((s) => s.jumpToMonth);
  const resetToLatestStream = useMoteStore((s) => s.resetToLatestStream);

  const maxCount = useMemo(
    () => (months.length > 0 ? Math.max(1, ...months.map((m) => m.count)) : 1),
    [months],
  );

  if (months.length <= 1) return null;

  return (
    <nav
      aria-label={t("timeline.aria")}
      className="pointer-events-auto absolute right-2 top-[116px] bottom-8 z-10 hidden w-14 flex-col items-end justify-start gap-1.5 overflow-y-auto py-2 pr-1 select-none md:flex no-scrollbar"
    >
      {(anchoredMode || hasNewer) && (
        <button
          type="button"
          title={t("timeline.backToLatestTooltip")}
          onClick={() => void resetToLatestStream()}
          className="mb-1 flex items-center gap-0.5 rounded-md bg-[var(--mote-accent-soft)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--mote-accent)] transition-opacity hover:opacity-85"
        >
          <ChevronsUp className="h-2.5 w-2.5" />
          <span>{t("timeline.backToLatest")}</span>
        </button>
      )}
      {months.map((item) => {
        const label = item.month.slice(2).replace("-", ".");
        const dotSize = 3 + Math.round((item.count / maxCount) * 4);
        const isCurrent = activeMonth === item.month;
        return (
          <button
            key={item.month}
            type="button"
            title={t("timeline.monthTooltip", { month: item.month, count: item.count })}
            onClick={() => void jumpToMonth(item.month)}
            className={`group flex items-center gap-1.5 rounded px-1 py-0.5 text-[10.5px] tabular-nums transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] ${
              isCurrent
                ? "font-medium text-[var(--mote-accent)]"
                : "text-[var(--mote-text-muted)]"
            }`}
          >
            <span
              className={`transition-opacity group-hover:opacity-100 ${
                isCurrent ? "opacity-100" : "opacity-70"
              }`}
            >
              {label}
            </span>
            <span
              className={`rounded-full bg-[var(--mote-accent)] transition-opacity group-hover:opacity-100 ${
                isCurrent ? "opacity-100" : "opacity-45"
              }`}
              style={{ width: `${dotSize}px`, height: `${dotSize}px` }}
            />
          </button>
        );
      })}
    </nav>
  );
}
