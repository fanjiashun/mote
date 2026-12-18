import { useRef, useState } from "react";
import { ChevronsUp } from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";

interface HoverTooltip {
  label: string;
  top: number;
}

// 悬停波峰宽度衰减（距离 0 -> 3），其余保持统一默认短横杠
const WAVE_WIDTHS = [28, 20, 14, 10] as const;
const BASE_WIDTH = 7;

export function TimelineScrubber() {
  const { t } = useI18n();
  const navRef = useRef<HTMLElement | null>(null);
  const [hoveredIndex, setHoveredIndex] = useState<number | null>(null);
  const [tooltip, setTooltip] = useState<HoverTooltip | null>(null);
  const months = useMoteStore((s) => s.timelineMonths);
  const anchoredMode = useMoteStore((s) => s.anchoredMode);
  const hasNewer = useMoteStore((s) => s.hasNewer);
  const activeMonth = useMoteStore((s) => {
    const firstId = s.streamOrderIds[0];
    return firstId ? (s.cardsById[firstId]?.note.created_at.slice(0, 7) ?? null) : null;
  });
  const jumpToMonth = useMoteStore((s) => s.jumpToMonth);
  const resetToLatestStream = useMoteStore((s) => s.resetToLatestStream);

  if (months.length <= 1) return null;

  const showTooltip = (el: HTMLElement, label: string) => {
    const nav = navRef.current;
    if (!nav) return;
    const navRect = nav.getBoundingClientRect();
    const elRect = el.getBoundingClientRect();
    setTooltip({
      label,
      top: elRect.top - navRect.top + elRect.height / 2,
    });
  };

  const clearHover = () => {
    setHoveredIndex(null);
    setTooltip(null);
  };

  return (
    <nav
      ref={navRef}
      aria-label={t("timeline.aria")}
      onMouseLeave={clearHover}
      className="pointer-events-auto absolute left-3 top-1/2 z-30 hidden max-h-[calc(100%-32px)] -translate-y-1/2 flex-col items-start select-none md:flex"
    >
      {(anchoredMode || hasNewer) && (
        <button
          type="button"
          aria-label={t("timeline.backToLatestTooltip")}
          onMouseEnter={(e) => {
            setHoveredIndex(null);
            showTooltip(e.currentTarget, t("timeline.backToLatest"));
          }}
          onFocus={(e) => {
            setHoveredIndex(null);
            showTooltip(e.currentTarget, t("timeline.backToLatest"));
          }}
          onBlur={clearHover}
          onClick={() => void resetToLatestStream()}
          className="mb-1 flex h-5 w-5 shrink-0 items-center justify-start rounded text-[var(--mote-accent)] transition-colors hover:opacity-80"
        >
          <ChevronsUp className="h-3 w-3" />
        </button>
      )}

      <div
        onScroll={clearHover}
        className="flex min-h-0 flex-col items-start overflow-y-auto py-1 no-scrollbar"
      >
        {months.map((item, idx) => {
          const label = item.month.replace("-", ".");
          const isCurrent = activeMonth === item.month;
          const dist = hoveredIndex === null ? null : Math.abs(idx - hoveredIndex);
          const isHovered = dist === 0;
          const tickWidth =
            dist !== null && dist < WAVE_WIDTHS.length ? WAVE_WIDTHS[dist] : BASE_WIDTH;

          let barColorClass = "bg-[var(--mote-text-muted)]/30";
          if (isHovered) {
            barColorClass = "bg-[var(--mote-text)]";
          } else if (isCurrent) {
            barColorClass = "bg-[var(--mote-accent)]";
          } else if (dist === 1) {
            barColorClass = "bg-[var(--mote-text-muted)]/58";
          } else if (dist === 2) {
            barColorClass = "bg-[var(--mote-text-muted)]/46";
          } else if (dist === 3) {
            barColorClass = "bg-[var(--mote-text-muted)]/36";
          }

          return (
            <button
              key={item.month}
              type="button"
              aria-label={t("timeline.monthTooltip", { month: item.month, count: item.count })}
              onMouseEnter={(e) => {
                setHoveredIndex(idx);
                showTooltip(e.currentTarget, label);
              }}
              onFocus={(e) => {
                setHoveredIndex(idx);
                showTooltip(e.currentTarget, label);
              }}
              onBlur={clearHover}
              onClick={() => void jumpToMonth(item.month)}
              className="flex h-3 w-8 shrink-0 items-center justify-start focus:outline-none"
            >
              <span
                style={{ width: `${tickWidth}px` }}
                className={`block rounded-full transition-[width,height,background-color] duration-150 ease-out ${
                  isHovered ? "h-[2.5px]" : "h-[2px]"
                } ${barColorClass}`}
              />
            </button>
          );
        })}
      </div>

      {tooltip && (
        <div
          role="tooltip"
          style={{ top: `${tooltip.top}px` }}
          className="pointer-events-none absolute left-full ml-1.5 -translate-y-1/2 whitespace-nowrap rounded-md border border-[var(--mote-border)] bg-[var(--mote-surface-elevated)] px-2 py-0.5 text-[11px] font-medium leading-tight tabular-nums text-[var(--mote-text)] shadow-[var(--mote-shadow-subtle)]"
        >
          {tooltip.label}
        </div>
      )}
    </nav>
  );
}
