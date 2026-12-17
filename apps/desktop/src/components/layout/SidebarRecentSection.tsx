import React, { useCallback, useMemo, useRef, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Copy,
  FileText,
  Layers,
  Maximize2,
  Mic,
  Trash2,
} from "lucide-react";
import { RECENT_DEFAULT_LIMIT, useMoteStore } from "@/store/useMoteStore";
import { openContextMenu } from "@/components/overlays/ContextMenu";
import { moteApi } from "@/lib/moteApi";
import { formatRelativeTime } from "@/lib/ime";
import { useI18n } from "@/i18n";
import type { NoteSummary } from "@/types/mote";

interface SidebarRecentSectionProps {
  open: boolean;
  onToggleOpen: () => void;
}

function getRecentDisplayTitle(note: NoteSummary, untitledLabel: string): string {
  const title = (note.title ?? "").trim();
  if (title) return title;
  const summary = (note.summary ?? "").trim();
  if (summary) return summary;
  return untitledLabel;
}

export function SidebarRecentSection({
  open,
  onToggleOpen,
}: SidebarRecentSectionProps) {
  const { t } = useI18n();

  const recentNotes = useMoteStore((s) => s.recentNotes);
  const recentHasMore = useMoteStore((s) => s.recentHasMore);
  const recentLoadingMore = useMoteStore((s) => s.recentLoadingMore);
  const settingsOpen = useMoteStore((s) => s.settingsOpen);
  const editingCardId = useMoteStore((s) => s.editingCardId);
  const focusModalNoteId = useMoteStore((s) => s.focusModalNoteId);
  const highlightedCardId = useMoteStore((s) => s.highlightedCardId);

  const selectNote = useMoteStore((s) => s.selectNote);
  const openFocusModal = useMoteStore((s) => s.openFocusModal);
  const trashNoteById = useMoteStore((s) => s.trashNoteById);
  const loadMoreRecentNotes = useMoteStore((s) => s.loadMoreRecentNotes);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [expandedAll, setExpandedAll] = useState(false);
  const scrollRef = useRef<HTMLDivElement | null>(null);

  const displayedNotes = useMemo(() => {
    if (expandedAll) {
      return recentNotes;
    }
    return recentNotes.slice(0, RECENT_DEFAULT_LIMIT);
  }, [recentNotes, expandedAll]);

  const hasOverflowBeyondDefault =
    recentNotes.length > RECENT_DEFAULT_LIMIT || recentHasMore;

  const activeNoteId = !settingsOpen
    ? (focusModalNoteId ?? editingCardId ?? highlightedCardId)
    : null;

  const handleExpandMore = () => {
    setExpandedAll(true);
    if (recentNotes.length <= RECENT_DEFAULT_LIMIT && recentHasMore) {
      void loadMoreRecentNotes();
    }
  };

  const handleCollapseToDefault = () => {
    setExpandedAll(false);
    scrollRef.current?.scrollTo({ top: 0, behavior: "smooth" });
  };

  const handleScroll = useCallback(
    (e: React.UIEvent<HTMLDivElement>) => {
      if (!expandedAll || !recentHasMore || recentLoadingMore) {
        return;
      }
      const el = e.currentTarget;
      const distanceToBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
      if (distanceToBottom < 48) {
        void loadMoreRecentNotes();
      }
    },
    [expandedAll, recentHasMore, recentLoadingMore, loadMoreRecentNotes],
  );

  const handleSelectRow = useCallback(
    (note: NoteSummary) => {
      void selectNote(note.id, false, { preferTopic: true });
    },
    [selectNote],
  );

  const handleRowContextMenu = useCallback(
    (e: React.MouseEvent<HTMLButtonElement>, note: NoteSummary) => {
      const primaryTopic = note.topics.find((topic) => Boolean(topic.trim()));
      const locateLabel = primaryTopic
        ? t("ctx.locateInNamedStream", { stream: primaryTopic })
        : t("ctx.locateInStream");

      openContextMenu(e, [
        {
          type: "item",
          id: "recent-locate-stream",
          label: locateLabel,
          icon: <Layers className="h-3.5 w-3.5" />,
          onSelect: () => selectNote(note.id, false, { preferTopic: true }),
        },
        {
          type: "item",
          id: "recent-open-fullscreen",
          label: t("ctx.openFullscreen"),
          icon: <Maximize2 className="h-3.5 w-3.5" />,
          onSelect: () => openFocusModal(note.id),
        },
        { type: "separator", id: "sep-recent-1" },
        {
          type: "item",
          id: "recent-copy-full",
          label: t("ctx.copyFull"),
          icon: <Copy className="h-3.5 w-3.5" />,
          onSelect: async () => {
            try {
              const full = await moteApi.getNote(note.id);
              await navigator.clipboard.writeText(full.body);
              showNotice(t("ctx.copiedMarkdown"));
            } catch {
              showNotice(t("ctx.copyFailed"));
            }
          },
        },
        {
          type: "item",
          id: "recent-trash-note",
          label: t("card.trashTooltip"),
          danger: true,
          icon: <Trash2 className="h-3.5 w-3.5" />,
          onSelect: () => trashNoteById(note.id),
        },
      ]);
    },
    [openFocusModal, selectNote, showNotice, t, trashNoteById],
  );

  const untitledLabel = t("common.untitled");

  return (
    <section
      aria-label={t("sidebar.recent")}
      className={`flex flex-col px-2 pt-2.5 ${
        open ? "min-h-0 flex-1 pb-1.5" : "shrink-0 pb-1.5"
      }`}
    >
      {/* 标题栏：折叠开关 + 展开态快捷收起 */}
      <div className="mb-1 flex shrink-0 items-center justify-between gap-1 px-1">
        <button
          type="button"
          onClick={onToggleOpen}
          title={open ? t("sidebar.recentCollapse") : t("sidebar.recentExpand")}
          className="flex min-w-0 items-center gap-1 rounded-md px-1 py-0.5 text-[11px] font-medium tracking-wide text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text-secondary)]"
        >
          <ChevronRight
            className={`h-3 w-3 shrink-0 transition-transform duration-150 ${
              open ? "rotate-90" : ""
            }`}
          />
          <span className="truncate">{t("sidebar.recent")}</span>
        </button>

        {open && expandedAll && (
          <button
            type="button"
            onClick={handleCollapseToDefault}
            title={t("sidebar.recentShowLess")}
            className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <ChevronUp className="h-3.5 w-3.5" strokeWidth={1.8} />
          </button>
        )}
      </div>

      {/* 独立滚动列表区 */}
      {open && (
        <div
          ref={scrollRef}
          onScroll={handleScroll}
          className="mote-scroll min-h-0 flex-1 overflow-y-auto"
        >
          {displayedNotes.length === 0 ? (
            <p className="px-2 py-2 text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
              {t("sidebar.recentEmpty")}
            </p>
          ) : (
            <div className="space-y-0.5 pb-1">
              {displayedNotes.map((note) => (
                <RecentNoteRow
                  key={note.id}
                  note={note}
                  displayTitle={getRecentDisplayTitle(note, untitledLabel)}
                  active={activeNoteId === note.id}
                  onSelect={handleSelectRow}
                  onContextMenu={handleRowContextMenu}
                />
              ))}

              {/* 默认 10 条截断后的「展开更多」入口 */}
              {!expandedAll && hasOverflowBeyondDefault && (
                <button
                  type="button"
                  onClick={handleExpandMore}
                  className="mt-0.5 flex w-full items-center gap-1.5 rounded-lg px-2 py-1 text-[11.5px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text-secondary)]"
                >
                  <ChevronDown className="h-3 w-3 shrink-0" />
                  <span>{t("sidebar.recentShowMore")}</span>
                </button>
              )}

              {/* 展开后滚动触底加载状态 / 收起按钮 */}
              {expandedAll && (
                <>
                  {recentLoadingMore ? (
                    <div className="px-2 py-1 text-[11px] text-[var(--mote-text-muted)]">
                      {t("sidebar.recentLoadingMore")}
                    </div>
                  ) : recentHasMore ? (
                    <button
                      type="button"
                      onClick={() => void loadMoreRecentNotes()}
                      className="mt-0.5 flex w-full items-center gap-1.5 rounded-lg px-2 py-1 text-[11.5px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text-secondary)]"
                    >
                      <ChevronDown className="h-3 w-3 shrink-0" />
                      <span>{t("sidebar.recentShowMore")}</span>
                    </button>
                  ) : null}

                  {recentNotes.length > RECENT_DEFAULT_LIMIT && (
                    <button
                      type="button"
                      onClick={handleCollapseToDefault}
                      className="flex w-full items-center gap-1.5 rounded-lg px-2 py-1 text-[11px] text-[var(--mote-text-muted)]/85 transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text-secondary)]"
                    >
                      <ChevronUp className="h-3 w-3 shrink-0" />
                      <span>{t("sidebar.recentShowLess")}</span>
                    </button>
                  )}
                </>
              )}
            </div>
          )}
        </div>
      )}
    </section>
  );
}

const RecentNoteRow = React.memo(function RecentNoteRow({
  note,
  displayTitle,
  active,
  onSelect,
  onContextMenu,
}: {
  note: NoteSummary;
  displayTitle: string;
  active: boolean;
  onSelect: (note: NoteSummary) => void;
  onContextMenu: (e: React.MouseEvent<HTMLButtonElement>, note: NoteSummary) => void;
}) {
  const primaryTopic = note.topics.find((topic) => Boolean(topic.trim()));
  const relTime = formatRelativeTime(note.updated_at);
  const tooltip = [
    displayTitle,
    [primaryTopic ? `#${primaryTopic}` : "", relTime].filter(Boolean).join(" · "),
  ]
    .filter(Boolean)
    .join("\n");

  return (
    <button
      type="button"
      onClick={() => onSelect(note)}
      onContextMenu={(e) => onContextMenu(e, note)}
      title={tooltip}
      className={`group flex h-8 w-full items-center gap-2 rounded-lg px-2 text-left text-[12.5px] transition-colors ${
        active
          ? "bg-[var(--mote-active)] font-medium text-[var(--mote-accent)]"
          : "text-[var(--mote-text)] hover:bg-[var(--mote-hover)]"
      }`}
    >
      {note.has_audio ? (
        <Mic
          className={`h-3.5 w-3.5 shrink-0 ${
            active ? "text-[var(--mote-accent)]" : "text-[var(--mote-text-muted)]"
          }`}
          strokeWidth={1.7}
        />
      ) : (
        <FileText
          className={`h-3.5 w-3.5 shrink-0 ${
            active ? "text-[var(--mote-accent)]" : "text-[var(--mote-text-muted)]"
          }`}
          strokeWidth={1.7}
        />
      )}
      <span className="min-w-0 flex-1 truncate">{displayTitle}</span>
    </button>
  );
});
