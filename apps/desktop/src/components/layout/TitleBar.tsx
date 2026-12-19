import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Search,
  Plus,
  MoreHorizontal,
  Settings,
  Sun,
  Moon,
  ShieldCheck,
  Trash2,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Pin,
  Pencil,
  Check,
  AlignJustify,
  Rows3,
  PanelLeft,
  ArrowUpCircle,
  Compass,
} from "lucide-react";
import { hasUnignoredUpdate, useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import { getViewTopics, type ThemePreference } from "@/types/mote";

interface StreamMenuOption {
  kind: "all" | "explorer" | "topic";
  name: string;
  count: number;
  pinned: boolean;
  archived: boolean;
}

interface TitleBarProps {
  sidebarVisible: boolean;
  canToggleSidebar: boolean;
}

export const TitleBar = React.memo(function TitleBar({
  sidebarVisible,
  canToggleSidebar,
}: TitleBarProps) {
  const { t } = useI18n();
  const view = useMoteStore((s) => s.view);
  const density = useMoteStore((s) => s.density);
  const config = useMoteStore((s) => s.config);
  const updateState = useMoteStore((s) => s.updateState);
  const taxonomy = useMoteStore((s) => s.taxonomy);
  const hasUpdateBadge = hasUnignoredUpdate(updateState, config);
  const availableVersion = updateState?.available?.version ?? "";
  const isUpdateReady = updateState?.status === "ready_to_install";

  const setView = useMoteStore((s) => s.setView);
  const setDensity = useMoteStore((s) => s.setDensity);
  const setSidebarOpen = useMoteStore((s) => s.setSidebarOpen);
  const canGoBack = useMoteStore((s) => s.navHistoryIndex > 0);
  const canGoForward = useMoteStore(
    (s) => s.navHistoryIndex < s.navHistory.length - 1,
  );
  const goBack = useMoteStore((s) => s.goBack);
  const goForward = useMoteStore((s) => s.goForward);
  const pinStream = useMoteStore((s) => s.pinStream);
  const unpinStream = useMoteStore((s) => s.unpinStream);
  const deleteStream = useMoteStore((s) => s.deleteStream);
  const renameStream = useMoteStore((s) => s.renameStream);
  const setQuickSearchOpen = useMoteStore((s) => s.setQuickSearchOpen);
  const openSettings = useMoteStore((s) => s.openSettings);
  const setThemePreference = useMoteStore((s) => s.setThemePreference);
  const startClassificationAudit = useMoteStore((s) => s.startClassificationAudit);

  const [switcherOpen, setSwitcherOpen] = useState(false);
  const [newStreamName, setNewStreamName] = useState("");
  const [renamingStream, setRenamingStream] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [confirmDeleteStream, setConfirmDeleteStream] = useState<string | null>(null);
  const [activeIdx, setActiveIdx] = useState(0);
  const [menuOpen, setMenuOpen] = useState(false);
  const [systemPrefersDark, setSystemPrefersDark] = useState(() =>
    typeof window !== "undefined" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches,
  );

  useEffect(() => {
    if (typeof window === "undefined") return;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = (e: MediaQueryListEvent) => setSystemPrefersDark(e.matches);
    setSystemPrefersDark(mq.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  const switcherRef = useRef<HTMLDivElement | null>(null);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const newInputRef = useRef<HTMLInputElement | null>(null);
  const renameInputRef = useRef<HTMLInputElement | null>(null);
  const renameCommitGuardRef = useRef(false);
  const prevSwitcherOpenRef = useRef(false);

  useEffect(() => {
    if (!menuOpen && !switcherOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setMenuOpen(false);
      }
      if (switcherRef.current && !switcherRef.current.contains(e.target as Node)) {
        setSwitcherOpen(false);
      }
    };
    document.addEventListener("mousedown", onDocClick);
    return () => document.removeEventListener("mousedown", onDocClick);
  }, [menuOpen, switcherOpen]);

  const pinnedStreams = config?.pinned_streams ?? [];
  const currentTopic = useMemo(() => getViewTopics(view)[0] ?? null, [view]);

  const totalStreamCount = useMemo(() => {
    const names = new Set<string>();
    for (const name of pinnedStreams) names.add(name);
    for (const item of taxonomy?.active_topics ?? []) names.add(item.name);
    for (const item of taxonomy?.archived_topics ?? []) names.add(item.name);
    return names.size;
  }, [pinnedStreams, taxonomy]);

  const options = useMemo<StreamMenuOption[]>(() => {
    const list: StreamMenuOption[] = [
      {
        kind: "all",
        name: t("common.all"),
        count: taxonomy?.total_notes ?? 0,
        pinned: false,
        archived: false,
      },
      {
        kind: "explorer",
        name: t("sidebar.allStreams"),
        count: totalStreamCount,
        pinned: false,
        archived: false,
      },
    ];

    const countMap = new Map<string, number>();
    const archivedSet = new Set<string>();
    for (const item of taxonomy?.active_topics ?? []) {
      countMap.set(item.name, item.note_count);
    }
    for (const item of taxonomy?.archived_topics ?? []) {
      countMap.set(item.name, item.note_count);
      archivedSet.add(item.name);
    }

    const seen = new Set<string>();
    for (const name of pinnedStreams) {
      if (seen.has(name)) continue;
      seen.add(name);
      list.push({
        kind: "topic",
        name,
        count: countMap.get(name) ?? 0,
        pinned: true,
        archived: archivedSet.has(name),
      });
    }
    for (const item of taxonomy?.active_topics ?? []) {
      if (seen.has(item.name)) continue;
      seen.add(item.name);
      list.push({
        kind: "topic",
        name: item.name,
        count: item.note_count,
        pinned: false,
        archived: false,
      });
    }
    for (const item of taxonomy?.archived_topics ?? []) {
      if (seen.has(item.name)) continue;
      seen.add(item.name);
      list.push({
        kind: "topic",
        name: item.name,
        count: item.note_count,
        pinned: false,
        archived: true,
      });
    }
    if (currentTopic && !seen.has(currentTopic)) {
      seen.add(currentTopic);
      list.push({
        kind: "topic",
        name: currentTopic,
        count: 0,
        pinned: false,
        archived: false,
      });
    }

    return list;
  }, [pinnedStreams, taxonomy, currentTopic, totalStreamCount, t]);

  // 仅在下拉刚打开时默认高亮当前所在瀑布流；菜单打开期间 Pin/Unpin 刷新列表不再重置 activeIdx
  useEffect(() => {
    const wasOpen = prevSwitcherOpenRef.current;
    prevSwitcherOpenRef.current = switcherOpen;

    if (!switcherOpen) {
      setConfirmDeleteStream(null);
      setRenamingStream(null);
      setRenameDraft("");
      return;
    }

    if (!wasOpen) {
      const idx = options.findIndex((opt) =>
        opt.kind === "all"
          ? view.kind === "all"
          : opt.kind === "explorer"
            ? view.kind === "explorer"
            : currentTopic === opt.name,
      );
      setActiveIdx(idx >= 0 ? idx : 0);
    }
  }, [switcherOpen, options, view, currentTopic]);

  // 列表条目减少时仅做越界夹紧
  useEffect(() => {
    if (!switcherOpen || options.length === 0) return;
    setActiveIdx((prev) => (prev >= options.length ? options.length - 1 : prev));
  }, [switcherOpen, options.length]);

  // 下拉面板键盘导航
  useEffect(() => {
    if (!switcherOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (document.activeElement === renameInputRef.current) return;
      if (e.key === "Escape") {
        e.preventDefault();
        setSwitcherOpen(false);
        return;
      }
      if (document.activeElement === newInputRef.current) return;
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveIdx((i) => (i + 1) % options.length);
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveIdx((i) => (i - 1 + options.length) % options.length);
      } else if (e.key === "Enter") {
        e.preventDefault();
        const opt = options[activeIdx];
        if (opt) {
          setSwitcherOpen(false);
          void setView(
            opt.kind === "all"
              ? { kind: "all" }
              : opt.kind === "explorer"
                ? { kind: "explorer" }
                : { kind: "topic", topic: opt.name },
          );
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [switcherOpen, options, activeIdx, setView]);

  const handleCreateStream = async () => {
    const trimmed = newStreamName.trim();
    if (!trimmed) return;
    setNewStreamName("");
    setSwitcherOpen(false);
    await pinStream(trimmed);
  };

  const startRenameStream = (name: string) => {
    renameCommitGuardRef.current = false;
    setConfirmDeleteStream(null);
    setRenamingStream(name);
    setRenameDraft(name);
    requestAnimationFrame(() => {
      renameInputRef.current?.focus();
      renameInputRef.current?.select();
    });
  };

  const cancelRenameStream = () => {
    renameCommitGuardRef.current = true;
    setRenamingStream(null);
    setRenameDraft("");
  };

  const commitRenameStream = async (fromName: string) => {
    if (renameCommitGuardRef.current) return;
    renameCommitGuardRef.current = true;
    const next = renameDraft.trim();
    setRenamingStream(null);
    setRenameDraft("");
    if (!next || next === fromName) return;
    await renameStream(fromName, next);
  };

  const currentLabel =
    view.kind === "all"
      ? t("common.all")
      : view.kind === "explorer"
        ? t("titlebar.explorerTitle")
        : view.kind === "trash"
          ? t("common.trash")
          : (currentTopic ?? t("common.all"));

  const currentCount =
    view.kind === "all"
      ? taxonomy?.total_notes
      : view.kind === "explorer"
        ? totalStreamCount
        : view.kind === "trash"
          ? undefined
          : currentTopic
            ? options.find((o) => o.kind === "topic" && o.name === currentTopic)?.count
            : undefined;

  const currentTheme: ThemePreference = config?.theme ?? "system";
  const isEffectiveDark =
    currentTheme === "dark" ||
    (currentTheme === "system" && systemPrefersDark);
  const nextTheme: ThemePreference = isEffectiveDark ? "light" : "dark";
  const themeLabel = isEffectiveDark ? t("theme.dark") : t("theme.light");

  return (
    <header
      data-tauri-drag-region
      className="relative z-20 flex h-[42px] shrink-0 select-none items-center justify-between gap-2 bg-[var(--mote-paper)] px-3"
    >
      {/* 左侧：边栏展开时仅展示当前视图眉标；边栏收起/窄屏时预留红绿灯位并恢复下拉切换器 */}
      <div
        className={`flex min-w-0 items-center gap-1 ${sidebarVisible ? "pl-1" : "pl-[72px]"}`}
        data-tauri-drag-region
      >
        {!sidebarVisible && (
          <div className="flex items-center gap-0.5">
            <button
              type="button"
              disabled={!canGoBack}
              onClick={() => void goBack()}
              title={t("nav.back")}
              aria-label={t("nav.back")}
              className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:pointer-events-none disabled:opacity-30"
            >
              <ChevronLeft className="h-4 w-4" strokeWidth={1.8} />
            </button>
            <button
              type="button"
              disabled={!canGoForward}
              onClick={() => void goForward()}
              title={t("nav.forward")}
              aria-label={t("nav.forward")}
              className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:pointer-events-none disabled:opacity-30"
            >
              <ChevronRight className="h-4 w-4" strokeWidth={1.8} />
            </button>
          </div>
        )}

        {!sidebarVisible && canToggleSidebar && (
          <button
            type="button"
            onClick={() => setSidebarOpen(true)}
            title={t("sidebar.expand")}
            aria-label={t("sidebar.expand")}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <PanelLeft className="h-4 w-4" strokeWidth={1.7} />
          </button>
        )}

        {sidebarVisible ? (
          <div className="flex min-w-0 items-center gap-1.5 px-1" data-tauri-drag-region>
            <span className="max-w-[260px] truncate text-[13px] font-medium text-[var(--mote-text)]">
              {currentLabel}
            </span>

            {typeof currentCount === "number" && (
              <span className="shrink-0 text-[11.5px] font-normal tabular-nums text-[var(--mote-text-muted)]">
                {view.kind === "explorer"
                  ? t("titlebar.explorerCount", { count: currentCount })
                  : currentCount}
              </span>
            )}
          </div>
        ) : (
        <div className="relative" ref={switcherRef}>
          <button
            type="button"
            onClick={() => setSwitcherOpen((o) => !o)}
            title={t("titlebar.switchStreamTooltip")}
            className={`flex h-[28px] items-center gap-1.5 rounded-lg px-2.5 text-[13px] font-medium transition-colors ${
              switcherOpen
                ? "bg-[var(--mote-card-fresh)] text-[var(--mote-text)] shadow-[0_1px_2px_rgba(0,0,0,0.06)] ring-1 ring-[var(--mote-border)]"
                : "text-[var(--mote-text)] hover:bg-[var(--mote-hover)]"
            }`}
          >
            <span className="max-w-[180px] truncate">{currentLabel}</span>
            {typeof currentCount === "number" && (
              <span className="text-[11.5px] font-normal tabular-nums text-[var(--mote-text-muted)]">
                {currentCount}
              </span>
            )}
            <ChevronDown
              className={`h-3.5 w-3.5 text-[var(--mote-text-muted)] transition-transform duration-150 ${
                switcherOpen ? "rotate-180" : ""
              }`}
              strokeWidth={1.8}
            />
          </button>

          {switcherOpen && (
            <div className="anim-qc-enter absolute left-0 top-9 z-40 w-60 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] p-1.5 shadow-[var(--mote-shadow-float)]">
              <div className="mote-scroll max-h-72 space-y-0.5 overflow-y-auto">
                {options.map((opt, idx) => {
                  const selected =
                    opt.kind === "all"
                      ? view.kind === "all"
                      : opt.kind === "explorer"
                        ? view.kind === "explorer"
                        : currentTopic === opt.name;
                  const isHighlighted = idx === activeIdx;
                  return (
                    <div
                      key={
                        opt.kind === "all"
                          ? "__all__"
                          : opt.kind === "explorer"
                            ? "__explorer__"
                            : opt.name
                      }
                    >
                      {idx === 2 && (
                        <div className="my-1 h-px bg-[var(--mote-border)]" />
                      )}
                      {renamingStream === opt.name && opt.kind === "topic" ? (
                        <div className="flex items-center gap-1.5 rounded-lg bg-[var(--mote-card-fresh)] px-2 py-1 ring-1 ring-[var(--mote-accent)]/60">
                          <input
                            ref={renameInputRef}
                            type="text"
                            value={renameDraft}
                            placeholder={t("sidebar.renameStreamPlaceholder")}
                            onChange={(e) => setRenameDraft(e.target.value)}
                            onBlur={() => void commitRenameStream(opt.name)}
                            onKeyDown={(e) => {
                              if (isImeComposing(e)) return;
                              if (e.key === "Enter") {
                                e.preventDefault();
                                void commitRenameStream(opt.name);
                              } else if (e.key === "Escape") {
                                e.preventDefault();
                                cancelRenameStream();
                              }
                            }}
                            className="h-5 min-w-0 flex-1 bg-transparent text-[12.5px] text-[var(--mote-text)] outline-none placeholder:text-[var(--mote-text-muted)]"
                          />
                        </div>
                      ) : (
                      <div
                        onMouseEnter={() => setActiveIdx(idx)}
                        className={`group flex items-center justify-between rounded-lg px-2 py-1.5 text-[12.5px] transition-colors ${
                          isHighlighted
                            ? "bg-[var(--mote-hover)] text-[var(--mote-text)]"
                            : "text-[var(--mote-text)]"
                        }`}
                      >
                        <button
                          type="button"
                          onClick={() => {
                            setSwitcherOpen(false);
                            void setView(
                              opt.kind === "all"
                                ? { kind: "all" }
                                : opt.kind === "explorer"
                                  ? { kind: "explorer" }
                                  : { kind: "topic", topic: opt.name },
                            );
                          }}
                          className="flex min-w-0 flex-1 items-center gap-2 text-left"
                        >
                          <span className="flex h-3.5 w-3.5 shrink-0 items-center justify-center">
                            {selected ? (
                              <Check className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
                            ) : opt.kind === "explorer" ? (
                              <Compass className="h-3.5 w-3.5 text-[var(--mote-text-muted)]" />
                            ) : null}
                          </span>
                          <span
                            className={`truncate ${
                              selected
                                ? "font-medium text-[var(--mote-accent)]"
                                : opt.archived
                                  ? "text-[var(--mote-text-muted)]"
                                  : ""
                            }`}
                          >
                            {opt.name}
                          </span>
                        </button>

                        <div className="flex shrink-0 items-center gap-0.5 pl-2">
                          {confirmDeleteStream === opt.name ? (
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                setConfirmDeleteStream(null);
                                void deleteStream(opt.name);
                              }}
                              className="rounded bg-[var(--mote-danger)] px-1.5 py-0.5 text-[10.5px] text-white"
                            >
                              {t("common.confirmDeleteShort")}
                            </button>
                          ) : (
                            <>
                              <span className="mr-0.5 text-[11px] tabular-nums text-[var(--mote-text-muted)]">
                                {opt.count}
                              </span>
                              {opt.kind === "topic" && (
                                <>
                                  <button
                                    type="button"
                                    title={t("sidebar.renameStreamTooltip")}
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      startRenameStream(opt.name);
                                    }}
                                    className="flex h-5 w-5 items-center justify-center rounded text-[var(--mote-text-muted)] opacity-0 transition-opacity hover:text-[var(--mote-text)] group-hover:opacity-80"
                                  >
                                    <Pencil className="h-3 w-3" />
                                  </button>
                                  <button
                                    type="button"
                                    title={opt.pinned ? t("sidebar.unpin") : t("sidebar.pin")}
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      if (opt.pinned) {
                                        void unpinStream(opt.name);
                                      } else {
                                        void pinStream(opt.name);
                                      }
                                    }}
                                    className={`flex h-5 w-5 items-center justify-center rounded transition-opacity ${
                                      opt.pinned
                                        ? "text-[var(--mote-accent)] opacity-80 hover:opacity-100"
                                        : "text-[var(--mote-text-muted)] opacity-0 hover:text-[var(--mote-text)] group-hover:opacity-80"
                                    }`}
                                  >
                                    <Pin className="h-3 w-3" />
                                  </button>
                                  <button
                                    type="button"
                                    title={t("sidebar.deleteStreamTooltip")}
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      if (opt.count === 0) {
                                        void deleteStream(opt.name);
                                      } else {
                                        setConfirmDeleteStream(opt.name);
                                      }
                                    }}
                                    className="flex h-5 w-5 items-center justify-center rounded text-[var(--mote-text-muted)] opacity-0 transition-opacity hover:bg-[var(--mote-danger-soft)] hover:text-[var(--mote-danger)] group-hover:opacity-80"
                                  >
                                    <Trash2 className="h-3 w-3" />
                                  </button>
                                </>
                              )}
                            </>
                          )}
                        </div>
                      </div>
                      )}
                    </div>
                  );
                })}
              </div>

              {/* 底部直建新瀑布流 */}
              <div className="mt-1.5 border-t border-[var(--mote-border)] pt-1.5">
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    void handleCreateStream();
                  }}
                  className="flex items-center gap-1 px-1"
                >
                  <Plus className="h-3.5 w-3.5 shrink-0 text-[var(--mote-text-muted)]" />
                  <input
                    ref={newInputRef}
                    value={newStreamName}
                    onChange={(e) => setNewStreamName(e.target.value)}
                    onKeyDown={(e) => {
                      if (isImeComposing(e) && e.key === "Enter") {
                        e.preventDefault();
                      }
                    }}
                    placeholder={t("titlebar.newStreamPlaceholder")}
                    className="h-7 min-w-0 flex-1 bg-transparent text-[12px] text-[var(--mote-text)] outline-none placeholder:text-[var(--mote-text-muted)]"
                  />
                </form>
              </div>
            </div>
          )}
        </div>
        )}
      </div>

      {/* 右侧：有新版本时的更新提示 / 搜索 / 外观切换 / 更多 */}
      <div className="flex shrink-0 items-center gap-1">
        {hasUpdateBadge && availableVersion && (
          <button
            type="button"
            onClick={() => openSettings("about")}
            title={
              isUpdateReady
                ? t("titlebar.updateReadyTooltip", { version: availableVersion })
                : t("titlebar.updateAvailableTooltip", { version: availableVersion })
            }
            aria-label={
              isUpdateReady
                ? t("titlebar.updateReadyTooltip", { version: availableVersion })
                : t("titlebar.updateAvailableTooltip", { version: availableVersion })
            }
            className="relative flex h-7 w-7 items-center justify-center rounded-lg bg-[var(--mote-accent-soft)] text-[var(--mote-accent)] transition-opacity hover:opacity-85"
          >
            <ArrowUpCircle className="h-3.5 w-3.5" strokeWidth={1.9} />
            <span
              className="absolute right-1 top-1 h-1.5 w-1.5 rounded-full bg-[var(--mote-accent)] ring-2 ring-[var(--mote-paper)]"
              aria-hidden="true"
            />
          </button>
        )}

        <button
          type="button"
          onClick={() => setQuickSearchOpen(true)}
          title={
            currentTopic
              ? t("titlebar.searchInStreamTooltip", { topic: currentTopic })
              : t("titlebar.searchTooltip")
          }
          className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
        >
          <Search className="h-3.5 w-3.5" strokeWidth={1.8} />
        </button>

        <button
          type="button"
          onClick={() => void setThemePreference(nextTheme)}
          title={t("theme.toggleTooltip", { label: themeLabel })}
          className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
        >
          {isEffectiveDark ? (
            <Moon className="h-3.5 w-3.5" strokeWidth={1.7} />
          ) : (
            <Sun className="h-3.5 w-3.5" strokeWidth={1.7} />
          )}
        </button>

        <div className="relative" ref={menuRef}>
          <button
            type="button"
            onClick={() => setMenuOpen((o) => !o)}
            title={t("titlebar.moreTooltip")}
            className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <MoreHorizontal className="h-4 w-4" strokeWidth={1.8} />
          </button>

          {menuOpen && (
            <div className="anim-qc-enter absolute right-0 top-9 z-40 w-56 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] p-1.5 shadow-[var(--mote-shadow-float)]">
              <div className="mb-1 flex items-center justify-between rounded-lg bg-[var(--mote-hover)]/70 p-0.5">
                <button
                  type="button"
                  onClick={() => setDensity("comfortable")}
                  className={`flex flex-1 items-center justify-center gap-1 rounded-md py-1 text-[11px] transition-colors ${
                    density === "comfortable"
                      ? "bg-[var(--mote-surface-elevated)] text-[var(--mote-text)] shadow-xs"
                      : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                  }`}
                >
                  <Rows3 className="h-3 w-3" />
                  <span>{t("titlebar.densityComfortable")}</span>
                </button>
                <button
                  type="button"
                  onClick={() => setDensity("compact")}
                  className={`flex flex-1 items-center justify-center gap-1 rounded-md py-1 text-[11px] transition-colors ${
                    density === "compact"
                      ? "bg-[var(--mote-surface-elevated)] text-[var(--mote-text)] shadow-xs"
                      : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                  }`}
                >
                  <AlignJustify className="h-3 w-3" />
                  <span>{t("titlebar.densityCompact")}</span>
                </button>
              </div>

              <button
                type="button"
                onClick={() => {
                  setMenuOpen(false);
                  void startClassificationAudit();
                }}
                className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12.5px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
              >
                <ShieldCheck className="h-3.5 w-3.5 shrink-0 text-[var(--mote-text-secondary)]" />
                <span className="truncate">{t("audit.menuEntry")}</span>
              </button>

              <div className="my-1 h-px bg-[var(--mote-border)]" />

              <button
                type="button"
                onClick={() => {
                  setMenuOpen(false);
                  void setView(view.kind === "trash" ? { kind: "all" } : { kind: "trash" });
                }}
                className={`flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-[12.5px] transition-colors ${
                  view.kind === "trash"
                    ? "bg-[var(--mote-danger-soft)] font-medium text-[var(--mote-danger)]"
                    : "text-[var(--mote-text)] hover:bg-[var(--mote-hover)]"
                }`}
              >
                <span className="flex items-center gap-2">
                  <Trash2
                    className={`h-3.5 w-3.5 shrink-0 ${
                      view.kind === "trash"
                        ? "text-[var(--mote-danger)]"
                        : "text-[var(--mote-text-secondary)]"
                    }`}
                  />
                  <span>{t("common.trash")}</span>
                </span>
                {view.kind === "trash" && <Check className="h-3.5 w-3.5 shrink-0" />}
              </button>

              {!sidebarVisible && (
                <button
                  type="button"
                  onClick={() => {
                    setMenuOpen(false);
                    openSettings("general");
                  }}
                  className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-[12.5px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                >
                  <span className="flex items-center gap-2">
                    <Settings className="h-3.5 w-3.5 text-[var(--mote-text-secondary)]" />
                    <span>{t("common.settings")}</span>
                  </span>
                  <span className="text-[11px] text-[var(--mote-text-muted)]">⌘,</span>
                </button>
              )}
            </div>
          )}
        </div>
      </div>
    </header>
  );
});
