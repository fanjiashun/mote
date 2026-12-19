import React, {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { AnimatePresence, m } from "motion/react";
import {
  ArrowUp,
  ChevronsUp,
  GitMerge,
  RotateCcw,
  Trash2,
  X,
} from "lucide-react";
import { Sidebar } from "@/components/layout/Sidebar";
import { TitleBar } from "@/components/layout/TitleBar";
import { StreamLensBar } from "@/components/stream/StreamLensBar";
import { StreamComposer } from "@/components/stream/StreamComposer";
import { StreamCardItem } from "@/components/stream/StreamCardItem";
import { TimelineScrubber } from "@/components/stream/TimelineScrubber";
import { CardMotionOverlay } from "@/components/stream/CardMotionOverlay";
import { ContextMenuHost } from "@/components/overlays/ContextMenu";
import { ErrorBoundary } from "@/components/ErrorBoundary";
import {
  isLensActive,
  isRecentSelfMutation,
  type SettingsTabId,
  useMoteStore,
} from "@/store/useMoteStore";
import { subscribeEvent } from "@/lib/moteApi";
import { isImeComposing } from "@/lib/ime";
import { formatDayHeaderLabel, getDayKeyBoundaries, useI18n } from "@/i18n";
import { getViewTopics, type VaultChangedEvent } from "@/types/mote";

// 重型弹层与全屏 CodeMirror 编辑器按需懒加载，首屏剥离 500KB+ 非关键 JS；
// 首屏渲染稳定后在空闲期静默预热 FocusEditorModal（含 500KB CodeMirror chunk），消除首次放大卡顿
const loadFocusEditorModal = () =>
  import("@/components/stream/FocusEditorModal").then((m) => ({
    default: m.FocusEditorModal,
  }));
const FocusEditorModal = lazy(loadFocusEditorModal);
const QuickSearchModal = lazy(() =>
  import("@/components/overlays/QuickSearchModal").then((m) => ({
    default: m.QuickSearchModal,
  })),
);
const ClassificationAuditModal = lazy(() =>
  import("@/components/overlays/ClassificationAuditModal").then((m) => ({
    default: m.ClassificationAuditModal,
  })),
);
const SettingsView = lazy(() =>
  import("@/components/settings/SettingsView").then((m) => ({
    default: m.SettingsView,
  })),
);
const NoteHistoryDrawer = lazy(() =>
  import("@/components/overlays/NoteHistoryDrawer").then((m) => ({
    default: m.NoteHistoryDrawer,
  })),
);
const StreamExplorerView = lazy(() =>
  import("@/components/explorer/StreamExplorerView").then((m) => ({
    default: m.StreamExplorerView,
  })),
);

type StreamRow =
  | {
      kind: "day-header";
      key: string;
      dayKey: string;
      label: string;
      isFirst: boolean;
    }
  | {
      kind: "card";
      key: string;
      noteId: string;
    };

function extractNoteIdsFromVaultEvent(payload: VaultChangedEvent | undefined): {
  ids: string[];
  hasUnknown: boolean;
} {
  if (!payload || typeof payload !== "object") {
    return { ids: [], hasUnknown: true };
  }
  const ids = new Set<string>();
  let hasUnknown = false;

  if (typeof payload.note_id === "string" && payload.note_id.trim()) {
    ids.add(payload.note_id.trim());
  }
  if (Array.isArray(payload.paths)) {
    if (payload.paths.length === 0 && ids.size === 0) {
      hasUnknown = true;
    }
    for (const rawPath of payload.paths) {
      if (typeof rawPath !== "string") {
        hasUnknown = true;
        continue;
      }
      const normalized = rawPath.replace(/\\/g, "/");
      const match = normalized.match(/(?:^|\/)(?:notes|trash)\/([^/]+)\.md$/);
      if (match?.[1]) {
        ids.add(match[1]);
      } else {
        hasUnknown = true;
      }
    }
  } else if (ids.size === 0) {
    hasUnknown = true;
  }

  return { ids: Array.from(ids), hasUnknown };
}

const isMacPlatform =
  typeof navigator !== "undefined" &&
  /Mac|iPod|iPhone|iPad/i.test(navigator.platform || navigator.userAgent);

function isPrimaryMod(e: KeyboardEvent): boolean {
  return isMacPlatform
    ? e.metaKey && !e.ctrlKey && !e.altKey
    : e.ctrlKey && !e.metaKey && !e.altKey;
}

function hasActiveModalLayer(state: ReturnType<typeof useMoteStore.getState>): boolean {
  if (
    state.historyDrawerNoteId ||
    state.auditModalOpen ||
    state.quickSearchOpen ||
    state.focusModalNoteId ||
    state.focusModalDraft
  ) {
    return true;
  }
  return Boolean(document.querySelector('[role="dialog"]'));
}

/**
 * 独立底部浮条与 Toast 宿主组件：
 * 隔离 noticeToast / undoToast / lastAppliedAuditUndo / 合并条 / 回收站批量条的订阅，
 * 避免系统轻提示与批量勾选触发 MainWindow / Sidebar / TitleBar / 虚拟列表整树重渲染。
 */
const MainWindowFloatingOverlays = React.memo(function MainWindowFloatingOverlays() {
  const { t } = useI18n();
  const isTrashView = useMoteStore((s) => s.view.kind === "trash");
  const mergeSourceId = useMoteStore((s) => s.mergeSourceId);
  const trashSelectMode = useMoteStore((s) => s.trashSelectMode);
  const selectedTrashCount = useMoteStore((s) => s.selectedTrashCount);
  const undoToast = useMoteStore((s) => s.undoToast);
  const noticeToast = useMoteStore((s) => s.noticeToast);
  const lastAppliedAuditUndo = useMoteStore((s) => s.lastAppliedAuditUndo);

  const cancelMerge = useMoteStore((s) => s.cancelMerge);
  const exitTrashSelectMode = useMoteStore((s) => s.exitTrashSelectMode);
  const restoreSelectedTrash = useMoteStore((s) => s.restoreSelectedTrash);
  const purgeSelectedTrash = useMoteStore((s) => s.purgeSelectedTrash);
  const undoLastTrash = useMoteStore((s) => s.undoLastTrash);
  const undoLastClassificationAudit = useMoteStore(
    (s) => s.undoLastClassificationAudit,
  );
  const dismissAuditUndoToast = useMoteStore((s) => s.dismissAuditUndoToast);

  const [confirmBatchPurge, setConfirmBatchPurge] = useState(false);
  const [batchBusy, setBatchBusy] = useState(false);

  useEffect(() => {
    setConfirmBatchPurge(false);
  }, [selectedTrashCount, trashSelectMode, isTrashView]);

  return (
    <>
      {/* 合并模式提示条 */}
      <AnimatePresence>
        {mergeSourceId && (
          <m.div
            key="mote-merge-banner"
            initial={{ opacity: 0, y: 12 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 10 }}
            transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
            className="absolute bottom-6 left-1/2 z-40 flex -translate-x-1/2 items-center gap-3 rounded-full border border-[var(--mote-accent)]/40 bg-[var(--mote-surface-elevated)] py-2 pl-4 pr-2.5 text-[12.5px] text-[var(--mote-text)] shadow-[var(--mote-shadow-float)]"
          >
            <GitMerge className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
            <span>{t("main.mergeBanner")}</span>
            <button
              type="button"
              onClick={cancelMerge}
              className="flex items-center gap-0.5 rounded-full bg-[var(--mote-hover)] px-2.5 py-0.5 text-[11.5px] text-[var(--mote-text-secondary)] hover:text-[var(--mote-text)]"
            >
              <X className="h-3 w-3" />
              <span>{t("common.cancel")}</span>
            </button>
          </m.div>
        )}
      </AnimatePresence>

      {/* 回收站多选批量操作浮条 */}
      <AnimatePresence>
        {isTrashView && trashSelectMode && (
          <m.div
            key="mote-trash-batch-bar"
            initial={{ opacity: 0, y: 12 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 10 }}
            transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
            className="pointer-events-auto absolute bottom-6 left-1/2 z-40 flex -translate-x-1/2 items-center gap-2 rounded-full border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] py-1.5 pl-4 pr-2 text-[12.5px] text-[var(--mote-text)] shadow-[var(--mote-shadow-float)]"
          >
            <span className="shrink-0 tabular-nums text-[var(--mote-text-secondary)]">
              {t("trash.selectedCount", { count: selectedTrashCount })}
            </span>

            <div className="mx-0.5 h-3.5 w-px bg-[var(--mote-border)]" />

            <button
              type="button"
              disabled={batchBusy || selectedTrashCount === 0}
              onClick={async () => {
                setBatchBusy(true);
                try {
                  await restoreSelectedTrash();
                } finally {
                  setBatchBusy(false);
                }
              }}
              className="flex shrink-0 items-center gap-1 rounded-full px-2.5 py-1 text-[12px] font-medium text-[var(--mote-accent)] transition-colors hover:bg-[var(--mote-accent-soft)] disabled:opacity-40"
            >
              <RotateCcw className="h-3 w-3" />
              <span>{t("trash.restoreSelected")}</span>
            </button>

            {confirmBatchPurge ? (
              <button
                type="button"
                disabled={batchBusy || selectedTrashCount === 0}
                onClick={async () => {
                  setBatchBusy(true);
                  try {
                    await purgeSelectedTrash();
                    setConfirmBatchPurge(false);
                  } finally {
                    setBatchBusy(false);
                  }
                }}
                className="flex shrink-0 items-center gap-1 rounded-full bg-[var(--mote-danger)] px-3 py-1 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-50"
              >
                <span>
                  {batchBusy
                    ? t("common.deleting")
                    : t("trash.confirmPurgeSelected", { count: selectedTrashCount })}
                </span>
              </button>
            ) : (
              <button
                type="button"
                disabled={batchBusy || selectedTrashCount === 0}
                onClick={() => setConfirmBatchPurge(true)}
                className="flex shrink-0 items-center gap-1 rounded-full px-2.5 py-1 text-[12px] text-[var(--mote-danger)] transition-colors hover:bg-[var(--mote-danger-soft)] disabled:opacity-40"
              >
                <Trash2 className="h-3 w-3" />
                <span>{t("card.purge")}</span>
              </button>
            )}

            <button
              type="button"
              onClick={exitTrashSelectMode}
              title={t("common.cancel")}
              className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </m.div>
        )}
      </AnimatePresence>

      {/* 删除撤销胶囊 */}
      <AnimatePresence>
        {undoToast && !mergeSourceId && !(isTrashView && trashSelectMode) && (
          <m.div
            key="mote-undo-toast"
            initial={{ opacity: 0, y: 10, scale: 0.96 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 8, scale: 0.97 }}
            transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
            className="pointer-events-auto absolute bottom-6 left-1/2 z-40 flex -translate-x-1/2 items-center gap-3 rounded-full border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] py-2 pl-4 pr-2.5 text-[12.5px] text-[var(--mote-text)] shadow-[var(--mote-shadow-float)]"
          >
            <span className="max-w-[240px] truncate text-[var(--mote-text-secondary)]">
              {t("main.trashedBanner", { title: undoToast.title })}
            </span>
            <button
              type="button"
              onClick={() => void undoLastTrash()}
              className="flex items-center gap-1 rounded-full bg-[var(--mote-accent-soft)] px-2.5 py-0.5 text-[12px] font-medium text-[var(--mote-accent)] transition-opacity hover:opacity-85"
            >
              <RotateCcw className="h-3 w-3" />
              <span>{t("main.undoShortcut")}</span>
            </button>
          </m.div>
        )}
      </AnimatePresence>

      {/* 底部通知堆叠区：分类体检撤销胶囊与系统轻提示解耦并存，互不遮蔽 */}
      <div className="pointer-events-none absolute bottom-6 left-1/2 z-50 flex -translate-x-1/2 flex-col items-center gap-2">
        {noticeToast &&
          !undoToast &&
          !mergeSourceId &&
          !(isTrashView && trashSelectMode) && (
            <div
              key={noticeToast.id}
              className="anim-qc-enter pointer-events-none rounded-full border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] px-4 py-1.5 text-[12px] text-[var(--mote-text-secondary)] shadow-[var(--mote-shadow-subtle)]"
            >
              {noticeToast.message}
            </div>
          )}

        <AnimatePresence>
          {lastAppliedAuditUndo &&
            !undoToast &&
            !mergeSourceId &&
            !(isTrashView && trashSelectMode) && (
              <m.div
                key={`audit-undo-${lastAppliedAuditUndo.auditId}`}
                initial={{ opacity: 0, y: 12 }}
                animate={{ opacity: 1, y: 0 }}
                exit={{ opacity: 0, y: 8 }}
                transition={{ duration: 0.14, ease: [0.22, 1, 0.36, 1] }}
                className="pointer-events-auto flex items-center gap-2.5 rounded-full border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] py-1.5 pl-4 pr-2 text-[12.5px] text-[var(--mote-text)] shadow-[var(--mote-shadow-float)]"
              >
                <span>
                  {t("audit.appliedNotice", {
                    updated: lastAppliedAuditUndo.updatedNotes,
                    merged: lastAppliedAuditUndo.mergedStreams,
                  })}
                </span>
                <button
                  type="button"
                  onClick={() => void undoLastClassificationAudit()}
                  className="flex items-center gap-1 rounded-full bg-[var(--mote-accent-soft)] px-2.5 py-0.5 text-[12px] font-medium text-[var(--mote-accent)] transition-opacity hover:opacity-85"
                >
                  <RotateCcw className="h-3 w-3" />
                  <span>{t("audit.undoAction")}</span>
                </button>
                <button
                  type="button"
                  onClick={dismissAuditUndoToast}
                  aria-label={t("common.close")}
                  className="flex h-5 w-5 items-center justify-center rounded-full text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  <X className="h-3 w-3" />
                </button>
              </m.div>
            )}
        </AnimatePresence>
      </div>
    </>
  );
});

export function MainWindow() {
  const { t, locale } = useI18n();
  const initialized = useMoteStore((s) => s.initialized);
  const loading = useMoteStore((s) => s.loading);
  const loadingMore = useMoteStore((s) => s.loadingMore);
  const loadingNewer = useMoteStore((s) => s.loadingNewer);
  const view = useMoteStore((s) => s.view);
  const lens = useMoteStore((s) => s.lens);
  const density = useMoteStore((s) => s.density);
  const sidebarOpen = useMoteStore((s) => s.sidebarOpen);
  const settingsOpen = useMoteStore((s) => s.settingsOpen);
  const quickSearchOpen = useMoteStore((s) => s.quickSearchOpen);
  const auditModalOpen = useMoteStore((s) => s.auditModalOpen);
  const historyDrawerOpen = useMoteStore((s) => Boolean(s.historyDrawerNoteId));
  const focusModalOpen = useMoteStore((s) =>
    Boolean(s.focusModalNote || s.focusModalDraft),
  );
  // 仅订阅 streamOrderIds，单卡正文编辑/保存/touch 绝不触发 MainWindow 整树重渲染
  const streamOrderIds = useMoteStore((s) => s.streamOrderIds);
  const hasMore = useMoteStore((s) => s.hasMore);
  const hasNewer = useMoteStore((s) => s.hasNewer);
  const editingCardId = useMoteStore((s) => s.editingCardId);
  const scrollToCardRequest = useMoteStore((s) => s.scrollToCardRequest);
  const explorerData = useMoteStore((s) => s.explorerData);
  const explorerLoading = useMoteStore((s) => s.explorerLoading);
  const explorerQuery = useMoteStore((s) => s.explorerQuery);
  const explorerSelectedTopics = useMoteStore((s) => s.explorerSelectedTopics);
  const explorerIncludeArchived = useMoteStore((s) => s.explorerIncludeArchived);
  const explorerSince = useMoteStore((s) => s.explorerSince);
  const explorerUntil = useMoteStore((s) => s.explorerUntil);

  const bootstrap = useMoteStore((s) => s.bootstrap);
  const refreshAll = useMoteStore((s) => s.refreshAll);
  const patchStreamCardsByIds = useMoteStore((s) => s.patchStreamCardsByIds);
  const selectNote = useMoteStore((s) => s.selectNote);
  const openFocusModal = useMoteStore((s) => s.openFocusModal);
  const toggleExplorerTopic = useMoteStore((s) => s.toggleExplorerTopic);
  const selectExplorerTopics = useMoteStore((s) => s.selectExplorerTopics);
  const setExplorerQuery = useMoteStore((s) => s.setExplorerQuery);
  const setExplorerTimeRange = useMoteStore((s) => s.setExplorerTimeRange);
  const toggleExplorerIncludeArchived = useMoteStore(
    (s) => s.toggleExplorerIncludeArchived,
  );
  const enterStreamFromExplorer = useMoteStore((s) => s.enterStreamFromExplorer);
  const updateExplorerNoteTopics = useMoteStore((s) => s.updateExplorerNoteTopics);
  const renameStream = useMoteStore((s) => s.renameStream);
  const togglePinStream = useMoteStore((s) => s.togglePinStream);
  const loadMoreStream = useMoteStore((s) => s.loadMoreStream);
  const loadNewerStream = useMoteStore((s) => s.loadNewerStream);
  const resetToLatestStream = useMoteStore((s) => s.resetToLatestStream);
  const focusComposer = useMoteStore((s) => s.focusComposer);
  const cancelMerge = useMoteStore((s) => s.cancelMerge);
  const setQuickSearchOpen = useMoteStore((s) => s.setQuickSearchOpen);
  const setLensOpen = useMoteStore((s) => s.setLensOpen);
  const openSettings = useMoteStore((s) => s.openSettings);
  const closeSettings = useMoteStore((s) => s.closeSettings);
  const undoLastTrash = useMoteStore((s) => s.undoLastTrash);
  const clearLens = useMoteStore((s) => s.clearLens);
  const toggleSidebar = useMoteStore((s) => s.toggleSidebar);
  const exitTrashSelectMode = useMoteStore((s) => s.exitTrashSelectMode);
  const toggleSelectAllTrash = useMoteStore((s) => s.toggleSelectAllTrash);

  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const topHeaderWrapRef = useRef<HTMLDivElement | null>(null);
  const listContainerRef = useRef<HTMLDivElement | null>(null);
  const lastHandledScrollNonceRef = useRef<number>(0);
  const [scrollMargin, setScrollMargin] = useState(0);
  const [isNarrow, setIsNarrow] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth < 840 : false,
  );

  useEffect(() => {
    const mq = window.matchMedia("(max-width: 839px)");
    const onChange = (e: MediaQueryListEvent) => setIsNarrow(e.matches);
    setIsNarrow(mq.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  // 首屏初始化稳定后在空闲期静默预热全屏编辑器（CodeMirror 6 chunk），避免首次点放大时现场解析 500KB+ JS
  useEffect(() => {
    if (!initialized) return;
    let cancelled = false;
    let idleId: number | null = null;
    const w = window as Window & {
      requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number;
      cancelIdleCallback?: (id: number) => void;
    };
    const triggerPreload = () => {
      if (cancelled) return;
      void loadFocusEditorModal().catch(() => {});
    };
    const timer = window.setTimeout(() => {
      if (typeof w.requestIdleCallback === "function") {
        idleId = w.requestIdleCallback(triggerPreload, { timeout: 1500 });
      } else {
        triggerPreload();
      }
    }, 900);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
      if (idleId !== null && typeof w.cancelIdleCallback === "function") {
        w.cancelIdleCallback(idleId);
      }
    };
  }, [initialized]);

  useEffect(() => {
    document.body.classList.add("mode-main");
    const bootstrapPromise = bootstrap();

    let refreshTimer: ReturnType<typeof setTimeout> | null = null;
    const pendingChangedIds = new Set<string>();
    let needFullRefresh = false;

    const unsubVault = subscribeEvent<VaultChangedEvent>("vault-changed", (payload) => {
      if (isRecentSelfMutation()) return;
      const { ids, hasUnknown } = extractNoteIdsFromVaultEvent(payload);
      for (const id of ids) pendingChangedIds.add(id);
      if (hasUnknown || pendingChangedIds.size > 5) {
        needFullRefresh = true;
      }
      if (refreshTimer) clearTimeout(refreshTimer);
      refreshTimer = setTimeout(() => {
        const idsSnapshot = Array.from(pendingChangedIds);
        const shouldFull =
          needFullRefresh || idsSnapshot.length === 0 || idsSnapshot.length > 5;
        pendingChangedIds.clear();
        needFullRefresh = false;
        if (shouldFull) {
          void refreshAll(true);
        } else {
          void patchStreamCardsByIds(idsSnapshot);
        }
      }, 260);
    });

    const unsubQuickSearch = subscribeEvent("open-quick-search", () => {
      setQuickSearchOpen(true);
    });

    const unsubTrayStartRecording = subscribeEvent("tray-start-recording", () => {
      void (async () => {
        if (!useMoteStore.getState().initialized) {
          await bootstrapPromise;
        }
        await useMoteStore.getState().createAndStartRecording({
          openFocus: false,
          fromGlobalEntry: true,
        });
      })();
    });

    const unsubTrayStopRecording = subscribeEvent("tray-stop-recording", () => {
      void (async () => {
        if (!useMoteStore.getState().initialized) {
          await bootstrapPromise;
        }
        const beforeState = useMoteStore.getState();
        const targetNoteId = beforeState.activeRecording?.note_id ?? null;
        await beforeState.stopRecording();
        const afterState = useMoteStore.getState();
        if (targetNoteId && !afterState.cardsById[targetNoteId]) {
          await afterState.selectNote(targetNoteId, false);
        }
      })();
    });

    const unsubSelectNote = subscribeEvent<{ note_id?: string } | string>(
      "select-note",
      (payload) => {
        const noteId =
          typeof payload === "string" ? payload : (payload?.note_id ?? null);
        if (noteId) {
          void selectNote(noteId, false);
        }
      },
    );

    const unsubOpenSettingsTab = subscribeEvent<{
      tab?: SettingsTabId;
      check?: boolean;
    }>("open-settings-tab", (payload) => {
      const targetTab = payload?.tab ?? "about";
      openSettings(targetTab);
      if (payload?.check) {
        const curStatus = useMoteStore.getState().updateState?.status;
        if (
          curStatus !== "checking" &&
          curStatus !== "downloading" &&
          curStatus !== "installing"
        ) {
          void useMoteStore.getState().checkForUpdates(true);
        }
      }
    });

    return () => {
      document.body.classList.remove("mode-main");
      if (refreshTimer) clearTimeout(refreshTimer);
      unsubVault();
      unsubQuickSearch();
      unsubTrayStartRecording();
      unsubTrayStopRecording();
      unsubSelectNote();
      unsubOpenSettingsTab();
    };
  }, [
    bootstrap,
    openSettings,
    patchStreamCardsByIds,
    refreshAll,
    selectNote,
    setQuickSearchOpen,
  ]);

  // 全局快捷键（严格中文 IME 防误触）
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      const state = useMoteStore.getState();

      if (e.key === "Escape" && state.mergeSourceId) {
        e.preventDefault();
        cancelMerge();
        return;
      }

      if (e.key === "Escape" && state.view.kind === "trash" && state.trashSelectMode) {
        e.preventDefault();
        exitTrashSelectMode();
        return;
      }

      if (e.key === "/" && !e.metaKey && !e.ctrlKey && !e.altKey) {
        const target = e.target as HTMLElement | null;
        const isEditing =
          target &&
          (target.tagName === "INPUT" ||
            target.tagName === "TEXTAREA" ||
            target.isContentEditable ||
            Boolean(target.closest(".cm-editor")));
        if (
          !isEditing &&
          state.view.kind !== "explorer" &&
          !state.settingsOpen &&
          !hasActiveModalLayer(state)
        ) {
          e.preventDefault();
          setLensOpen(true);
          return;
        }
      }

      if (!isPrimaryMod(e)) return;
      const key = e.key.toLowerCase();
      const modalOpen = hasActiveModalLayer(state);

      if (key === "0") {
        if (modalOpen) return;
        e.preventDefault();
        if (state.view.kind !== "all") {
          void state.setView({ kind: "all" });
        } else if (state.settingsOpen) {
          closeSettings();
        }
        return;
      }

      if (e.key === "\\") {
        if (modalOpen) return;
        e.preventDefault();
        toggleSidebar();
        return;
      }

      if (e.key === "[" && !e.shiftKey && !e.altKey) {
        if (modalOpen) return;
        const target = e.target as HTMLElement | null;
        const isEditing =
          target &&
          (target.tagName === "INPUT" ||
            target.tagName === "TEXTAREA" ||
            target.isContentEditable ||
            Boolean(target.closest(".cm-editor")));
        if (!isEditing) {
          e.preventDefault();
          void state.goBack();
          return;
        }
      }

      if (e.key === "]" && !e.shiftKey && !e.altKey) {
        if (modalOpen) return;
        const target = e.target as HTMLElement | null;
        const isEditing =
          target &&
          (target.tagName === "INPUT" ||
            target.tagName === "TEXTAREA" ||
            target.isContentEditable ||
            Boolean(target.closest(".cm-editor")));
        if (!isEditing) {
          e.preventDefault();
          void state.goForward();
          return;
        }
      }

      if (key === "k") {
        if (
          state.historyDrawerNoteId ||
          state.auditModalOpen ||
          (!state.quickSearchOpen && Boolean(document.querySelector('[role="dialog"]')))
        ) {
          return;
        }
        e.preventDefault();
        setQuickSearchOpen(!state.quickSearchOpen);
        return;
      }

      if (key === ",") {
        if (modalOpen) return;
        e.preventDefault();
        if (state.settingsOpen) closeSettings();
        else openSettings("general");
        return;
      }

      if (key === "n" && !e.shiftKey) {
        if (
          state.historyDrawerNoteId ||
          state.auditModalOpen ||
          state.quickSearchOpen ||
          Boolean(document.querySelector('[role="dialog"]'))
        ) {
          return;
        }
        e.preventDefault();
        if (state.focusModalNoteId || state.focusModalDraft) {
          state.closeFocusModal();
        }
        focusComposer();
        return;
      }

      if (key === "a" && !e.shiftKey && state.view.kind === "trash") {
        const target = e.target as HTMLElement | null;
        const isEditing =
          target &&
          (target.tagName === "INPUT" ||
            target.tagName === "TEXTAREA" ||
            target.isContentEditable ||
            Boolean(target.closest(".cm-editor")));
        if (!isEditing && !modalOpen && !state.settingsOpen) {
          e.preventDefault();
          toggleSelectAllTrash();
          return;
        }
      }

      if (key === "z" && !e.shiftKey && state.undoToast) {
        if (modalOpen) return;
        const target = e.target as HTMLElement | null;
        const isEditing =
          target &&
          (target.tagName === "INPUT" ||
            target.tagName === "TEXTAREA" ||
            target.isContentEditable ||
            Boolean(target.closest(".cm-editor")));
        if (!isEditing) {
          e.preventDefault();
          void undoLastTrash();
        }
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    cancelMerge,
    closeSettings,
    exitTrashSelectMode,
    focusComposer,
    openSettings,
    toggleSelectAllTrash,
    setLensOpen,
    setQuickSearchOpen,
    toggleSidebar,
    undoLastTrash,
  ]);

  const { streamRows, noteIdToRowIndex } = useMemo(() => {
    const cardsById = useMoteStore.getState().cardsById;
    const boundaries = getDayKeyBoundaries();
    const rows: StreamRow[] = [];
    const indexByNoteId = new Map<string, number>();
    let lastDayKey: string | null = null;
    let groupCount = 0;

    for (let i = 0; i < streamOrderIds.length; i += 1) {
      const noteId = streamOrderIds[i];
      const card = cardsById[noteId];
      if (!card) continue;
      const { key, label } = formatDayHeaderLabel(
        card.note.created_at,
        locale,
        boundaries,
      );
      if (key !== lastDayKey) {
        rows.push({
          kind: "day-header",
          key: `day:${key}`,
          dayKey: key,
          label,
          isFirst: groupCount === 0,
        });
        lastDayKey = key;
        groupCount += 1;
      }
      indexByNoteId.set(noteId, rows.length);
      rows.push({
        kind: "card",
        key: `card:${noteId}`,
        noteId,
      });
    }
    return { streamRows: rows, noteIdToRowIndex: indexByNoteId };
  }, [streamOrderIds, locale]);

  const isExplorer = view.kind === "explorer";
  const currentTopic = useMemo(() => getViewTopics(view)[0] ?? null, [view]);

  // 测量虚拟列表容器相对滚动容器顶部的偏移量
  const recomputeScrollMargin = useCallback(() => {
    const scroller = scrollContainerRef.current;
    const listEl = listContainerRef.current;
    if (!scroller || !listEl || settingsOpen || isExplorer) return;
    const scrollerRect = scroller.getBoundingClientRect();
    const listRect = listEl.getBoundingClientRect();
    if (scrollerRect.height === 0 && listRect.height === 0) return;
    const next = Math.max(0, Math.round(listRect.top - scrollerRect.top + scroller.scrollTop));
    setScrollMargin((prev) => (prev === next ? prev : next));
  }, [settingsOpen, isExplorer]);

  // 移除 streamRows.length 依赖，仅在顶部容器结构可能变化时绑定一次 ResizeObserver
  useLayoutEffect(() => {
    if (!initialized || settingsOpen || isExplorer) return;
    recomputeScrollMargin();
    const headerWrap = topHeaderWrapRef.current;
    if (!headerWrap || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      recomputeScrollMargin();
    });
    ro.observe(headerWrap);
    return () => ro.disconnect();
  }, [initialized, settingsOpen, isExplorer, hasNewer, recomputeScrollMargin]);

  const estimateSize = useCallback(
    (index: number) => {
      const row = streamRows[index];
      if (!row) return 120;
      if (row.kind === "day-header") {
        return row.isFirst ? 30 : 50;
      }
      if (density === "compact") return 54;
      const card = useMoteStore.getState().cardsById[row.noteId];
      if (!card) return 118;
      const bodyLen = card.body.length;
      if (card.note.has_image || card.note.has_audio) return 248;
      if (bodyLen > 360) return 260;
      if (bodyLen > 120) return 156;
      return 118;
    },
    [streamRows, density],
  );

  const getItemKey = useCallback(
    (index: number) => streamRows[index]?.key ?? index,
    [streamRows],
  );

  const measureElement = useCallback(
    (
      el: Element,
      _entry: ResizeObserverEntry | undefined,
      instance: { measurementsCache: Array<{ size: number } | undefined> },
    ) => {
      const h = el.getBoundingClientRect().height;
      if (h > 0) return h;
      const idxAttr = el.getAttribute("data-index");
      if (idxAttr !== null) {
        const cached = instance.measurementsCache[Number(idxAttr)];
        if (cached && cached.size > 0) return cached.size;
      }
      return 118;
    },
    [],
  );

  const virtualizer = useVirtualizer({
    count: streamRows.length,
    getScrollElement: () => scrollContainerRef.current,
    estimateSize,
    getItemKey,
    overscan: 6,
    scrollMargin,
    enabled: initialized && !settingsOpen && !isExplorer,
    measureElement,
  });

  const virtualItems = virtualizer.getVirtualItems();
  const lastVirtualIndex =
    virtualItems.length > 0 ? virtualItems[virtualItems.length - 1].index : -1;

  // 底部触底自动加载下一页
  useEffect(() => {
    if (settingsOpen || isExplorer || loading || loadingMore || !hasMore) return;
    if (streamRows.length === 0 || lastVirtualIndex < 0) return;
    if (lastVirtualIndex >= streamRows.length - 4) {
      void loadMoreStream();
    }
  }, [
    lastVirtualIndex,
    streamRows.length,
    hasMore,
    loadingMore,
    loading,
    settingsOpen,
    isExplorer,
    loadMoreStream,
  ]);

  // 响应真锚点跳转或搜索选中：通过 virtualizer.scrollToIndex 精准滚动居中
  useEffect(() => {
    if (!scrollToCardRequest || settingsOpen) return;
    if (scrollToCardRequest.nonce === lastHandledScrollNonceRef.current) return;
    const targetIdx = noteIdToRowIndex.get(scrollToCardRequest.noteId);
    if (targetIdx === undefined) return;
    lastHandledScrollNonceRef.current = scrollToCardRequest.nonce;
    requestAnimationFrame(() => {
      virtualizer.scrollToIndex(targetIdx, { align: "center", behavior: "smooth" });
    });
  }, [scrollToCardRequest, noteIdToRowIndex, settingsOpen, virtualizer]);

  if (!initialized) {
    return (
      <div className="flex h-full w-full items-center justify-center bg-[var(--mote-paper)] text-[13px] text-[var(--mote-text-muted)]">
        <span className="anim-breathe mr-2 h-2 w-2 rounded-full bg-[var(--mote-accent)]" />
        {t("main.opening")}
      </div>
    );
  }

  const isTrash = view.kind === "trash";
  const lensOn = isLensActive(lens);
  const sidebarVisible = sidebarOpen && !isNarrow;

  return (
    <div className="relative flex h-full w-full overflow-hidden bg-[var(--mote-paper)]">
      {sidebarVisible && <Sidebar />}

      <div className="relative flex min-w-0 flex-1 flex-col overflow-hidden">
        {settingsOpen && (
          <ErrorBoundary>
            <Suspense
              fallback={
                <div className="flex flex-1 items-center justify-center bg-[var(--mote-paper)] text-[12.5px] text-[var(--mote-text-muted)]">
                  {t("main.loadingCards")}
                </div>
              }
            >
              <SettingsView
                sidebarVisible={sidebarVisible}
                canToggleSidebar={!isNarrow}
              />
            </Suspense>
          </ErrorBoundary>
        )}

        <div
          className={
            settingsOpen
              ? "hidden"
              : "relative flex min-h-0 flex-1 flex-col overflow-hidden"
          }
        >
          <TitleBar sidebarVisible={sidebarVisible} canToggleSidebar={!isNarrow} />

          {isExplorer ? (
            <ErrorBoundary>
              <Suspense
                fallback={
                  <div className="flex flex-1 items-center justify-center bg-[var(--mote-paper)] text-[12.5px] text-[var(--mote-text-muted)]">
                    {t("main.loadingCards")}
                  </div>
                }
              >
                <div className="min-h-0 flex-1 overflow-hidden">
                  <StreamExplorerView
                    data={explorerData}
                    loading={explorerLoading}
                    selectedTopics={explorerSelectedTopics}
                    query={explorerQuery}
                    includeArchived={explorerIncludeArchived}
                    since={explorerSince}
                    until={explorerUntil}
                    onToggleTopic={toggleExplorerTopic}
                    onSelectTopics={selectExplorerTopics}
                    onQueryChange={setExplorerQuery}
                    onTimeRangeChange={setExplorerTimeRange}
                    onToggleIncludeArchived={toggleExplorerIncludeArchived}
                    onEnterStream={(topics: string[], q: string) => {
                      void enterStreamFromExplorer(topics, q);
                    }}
                    onOpenNote={(noteId: string) => {
                      void openFocusModal(noteId);
                    }}
                    onUpdateNoteTopics={updateExplorerNoteTopics}
                    onMergeTopics={renameStream}
                    onTogglePin={(topic: string) => {
                      void togglePinStream(topic);
                    }}
                  />
                </div>
              </Suspense>
            </ErrorBoundary>
          ) : (
            <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
              <div
                ref={scrollContainerRef}
                id="mote-stream-scroll"
                className="mote-scroll relative min-h-0 flex-1 overflow-y-auto"
              >
                <div ref={topHeaderWrapRef}>
                  <StreamLensBar />

                  <div className="mx-auto w-full max-w-[760px] px-6">
                    <StreamComposer />

                    {hasNewer && (
                      <div className="mt-4 flex items-center justify-between gap-3 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-surface)] px-3.5 py-2 text-[12px] text-[var(--mote-text-secondary)] shadow-[var(--mote-shadow-subtle)]">
                        <span className="truncate text-[var(--mote-text-muted)]">
                          {t("main.historyWindowHint")}
                        </span>
                        <div className="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            disabled={loadingNewer}
                            onClick={() => void loadNewerStream()}
                            className="inline-flex items-center gap-1 rounded-lg bg-[var(--mote-hover)] px-2.5 py-1 text-[11.5px] font-medium text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-active)] disabled:opacity-50"
                          >
                            <ArrowUp className="h-3 w-3" />
                            <span>
                              {loadingNewer ? t("main.loadingNewer") : t("main.loadNewer")}
                            </span>
                          </button>
                          <button
                            type="button"
                            onClick={() => void resetToLatestStream()}
                            className="inline-flex items-center gap-1 rounded-lg bg-[var(--mote-accent-soft)] px-2.5 py-1 text-[11.5px] font-medium text-[var(--mote-accent)] transition-opacity hover:opacity-85"
                          >
                            <ChevronsUp className="h-3 w-3" />
                            <span>{t("main.backToLatest")}</span>
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                </div>

                <main className="mx-auto w-full max-w-[760px] px-6 pb-28">
                  {loading && streamOrderIds.length === 0 ? (
                    <div className="py-16 text-center text-[13px] text-[var(--mote-text-muted)]">
                      {t("main.loadingCards")}
                    </div>
                  ) : streamRows.length === 0 ? (
                    <div className="py-20 text-center">
                      <p className="text-[14px] text-[var(--mote-text-secondary)]">
                        {lensOn
                          ? t("main.emptyLens")
                          : isTrash
                            ? t("main.emptyTrash")
                            : currentTopic
                              ? t("main.emptyTopic", { topic: currentTopic })
                              : t("main.emptyAll")}
                      </p>
                      {lensOn && (
                        <button
                          type="button"
                          onClick={() => void clearLens()}
                          className="mt-3 rounded-lg bg-[var(--mote-accent-soft)] px-3 py-1 text-[12px] text-[var(--mote-accent)]"
                        >
                          {t("main.clearFilter")}
                        </button>
                      )}
                    </div>
                  ) : (
                    <div
                      ref={listContainerRef}
                      className="relative mt-5 w-full"
                      style={{ height: `${virtualizer.getTotalSize()}px` }}
                    >
                      {virtualItems.map((virtualRow) => {
                        const row = streamRows[virtualRow.index];
                        if (!row) return null;
                        const isCardEditing =
                          row.kind === "card" && editingCardId === row.noteId;
                        return (
                          <div
                            key={virtualRow.key}
                            data-index={virtualRow.index}
                            ref={virtualizer.measureElement}
                            className={`absolute left-0 top-0 w-full ${
                              row.kind === "card"
                                ? isCardEditing
                                  ? "z-20 pb-2.5"
                                  : "z-0 pb-2.5 hover:z-20 focus-within:z-20"
                                : row.isFirst
                                  ? "pt-0 pb-2.5"
                                  : "pt-5 pb-2.5"
                            }`}
                            style={{
                              transform: `translateY(${virtualRow.start - virtualizer.options.scrollMargin}px)`,
                            }}
                          >
                            {row.kind === "day-header" ? (
                              <div
                                id={`stream-day-${row.dayKey}`}
                                className="flex items-center gap-3 px-1 select-none"
                              >
                                <span className="text-[11.5px] font-medium tracking-wide text-[var(--mote-text-muted)]">
                                  {row.label}
                                </span>
                                <div className="h-px flex-1 bg-[var(--mote-border)]" />
                              </div>
                            ) : (
                              <StreamCardItem noteId={row.noteId} isTrash={isTrash} />
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}

                  <div className="py-8 text-center text-[12px] text-[var(--mote-text-muted)]/80">
                    {loadingMore
                      ? t("main.loadingMore")
                      : hasMore
                        ? t("main.scrollForMore")
                        : streamOrderIds.length > 0
                          ? t("main.reachedBottom", { count: streamOrderIds.length })
                          : null}
                  </div>
                </main>
              </div>

              <TimelineScrubber />
            </div>
          )}
        </div>

        <MainWindowFloatingOverlays />
      </div>

      <CardMotionOverlay />

      {focusModalOpen && (
        <ErrorBoundary>
          <Suspense fallback={null}>
            <FocusEditorModal />
          </Suspense>
        </ErrorBoundary>
      )}
      {quickSearchOpen && (
        <ErrorBoundary>
          <Suspense fallback={null}>
            <QuickSearchModal />
          </Suspense>
        </ErrorBoundary>
      )}
      {auditModalOpen && (
        <ErrorBoundary>
          <Suspense fallback={null}>
            <ClassificationAuditModal />
          </Suspense>
        </ErrorBoundary>
      )}
      {historyDrawerOpen && (
        <ErrorBoundary>
          <Suspense fallback={null}>
            <NoteHistoryDrawer />
          </Suspense>
        </ErrorBoundary>
      )}
      <ContextMenuHost />
    </div>
  );
}
