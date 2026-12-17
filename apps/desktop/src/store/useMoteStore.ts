import { create } from "zustand";
import { moteApi, subscribeEvent } from "@/lib/moteApi";
import { audioPlayer } from "@/lib/audioPlayer";
import { translate } from "@/i18n";
import {
  captureCardRect,
  emitMergeMotion,
  emitSplitMotion,
} from "@/components/stream/CardMotionOverlay";
import type {
  ActiveRecordingState,
  AppInfoDto,
  AsrDownloadAndCheckResult,
  AsrDownloadProgress,
  AsrModelStatus,
  AsrPreset,
  AsrPresetsSnapshot,
  AsrSmokeTestResult,
  AudioPermissionStatus,
  GlobalConfig,
  MeetingSummaryDeltaEvent,
  MeetingTemplate,
  Note,
  NoteSummary,
  ReclusterMapping,
  ReclusterProgress,
  RecordingErrorEvent,
  RecordingLevelEvent,
  RecordingMeta,
  RecordingSegmentEvent,
  RelatedNotesResult,
  SaveTemplateInput,
  SidebarView,
  StreamCard,
  StreamDensity,
  StreamLens,
  StreamQueryParams,
  SummaryApplyMode,
  TaxonomyOverview,
  ThemePreference,
  TimelineMonth,
  TranscriptResponse,
  TranscriptSegment,
  UpdateStateDto,
} from "@/types/mote";

export type SettingsTabId =
  | "general"
  | "vault"
  | "ai"
  | "voice"
  | "templates"
  | "ecosystem"
  | "about";

export function hasUnignoredUpdate(
  updateState: UpdateStateDto | null,
  config: GlobalConfig | null,
): boolean {
  if (!updateState) return false;
  if (
    updateState.status !== "available" &&
    updateState.status !== "ready_to_install"
  ) {
    return false;
  }
  const ver = updateState.available?.version?.trim();
  if (!ver) return false;
  const ignored = config?.ignored_update_version?.trim();
  return !ignored || ignored !== ver;
}

export interface GeneratingSummaryState {
  noteId: string;
  recordingId: string;
  templateId: string;
  preview: string;
}

export interface AudioSeekTarget {
  noteId: string;
  seconds: number;
  nonce: number;
}

export interface UndoToastState {
  noteId: string;
  title: string;
}

export interface NoticeToastState {
  id: number;
  message: string;
}

export interface ScrollToCardRequest {
  noteId: string;
  nonce: number;
}

export interface FocusDraftState {
  sessionId: string;
  topics: string[];
  topicsLocked: boolean;
}

export const EMPTY_LENS: StreamLens = {
  query: "",
  hasTodo: false,
  hasImage: false,
  hasCode: false,
  hasLink: false,
  uncategorizedOnly: false,
};

function noteToSummary(meta: Note["meta"]): NoteSummary {
  return {
    id: meta.id,
    title: meta.title,
    title_source: meta.title_source,
    summary: meta.summary,
    created_at: meta.created_at,
    updated_at: meta.updated_at,
    deleted_at: meta.deleted_at,
    version: meta.version,
    topics: meta.topics,
    topics_locked: meta.topics_locked,
    tags: meta.tags,
    has_image: meta.has_image,
    has_code: meta.has_code,
    has_todo: meta.has_todo,
    has_link: meta.has_link,
    has_audio: Boolean(meta.has_audio || (meta.recordings && meta.recordings.length > 0)),
    recording_count: meta.recordings?.length ?? 0,
  };
}

function buildStreamParams(
  view: SidebarView,
  lens: StreamLens,
  extra?: Partial<StreamQueryParams>,
): StreamQueryParams {
  return {
    topic: view.kind === "topic" ? view.topic : null,
    inTrash: view.kind === "trash",
    query: lens.query.trim() || null,
    hasTodo: lens.hasTodo ? true : null,
    hasImage: lens.hasImage ? true : null,
    hasCode: lens.hasCode ? true : null,
    hasLink: lens.hasLink ? true : null,
    uncategorizedOnly: view.kind === "all" && lens.uncategorizedOnly,
    limit: 36,
    ...extra,
  };
}

export function isLensActive(lens: StreamLens): boolean {
  return Boolean(
    lens.query.trim() ||
      lens.hasTodo ||
      lens.hasImage ||
      lens.hasCode ||
      lens.hasLink ||
      lens.uncategorizedOnly,
  );
}

function bumpIsoByMs(iso: string, deltaMs = 1000): string | null {
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return null;
  return new Date(ms + deltaMs).toISOString();
}

function cardMatchesViewAndSimpleLens(
  card: StreamCard,
  view: SidebarView,
  lens: StreamLens,
): boolean {
  const isTrashed = Boolean(card.note.deleted_at);
  if (view.kind === "trash") {
    if (!isTrashed) return false;
  } else {
    if (isTrashed) return false;
    if (view.kind === "topic" && !card.note.topics.includes(view.topic)) {
      return false;
    }
  }
  if (view.kind === "all" && lens.uncategorizedOnly && card.note.topics.length > 0) {
    return false;
  }
  if (lens.hasTodo && !card.note.has_todo) return false;
  if (lens.hasImage && !card.note.has_image) return false;
  if (lens.hasCode && !card.note.has_code) return false;
  if (lens.hasLink && !card.note.has_link) return false;
  return true;
}

function compareStreamCardsDesc(a: StreamCard, b: StreamCard): number {
  const cmp = b.note.created_at.localeCompare(a.note.created_at);
  return cmp !== 0 ? cmp : b.note.id.localeCompare(a.note.id);
}

export const RECENT_DEFAULT_LIMIT = 10;
const RECENT_PAGE_SIZE = 20;
const RECENT_MAX_ITEMS = 200;

function removeRecentList(list: NoteSummary[], ids: string[]): NoteSummary[] {
  if (list.length === 0 || ids.length === 0) return list;
  const idSet = new Set(ids);
  if (!list.some((item) => idSet.has(item.id))) return list;
  return list.filter((item) => !idSet.has(item.id));
}

function upsertRecentList(list: NoteSummary[], summary: NoteSummary): NoteSummary[] {
  if (summary.deleted_at) {
    return removeRecentList(list, [summary.id]);
  }
  const head = list[0];
  if (head && head.id === summary.id) {
    if (
      head.title === summary.title &&
      head.summary === summary.summary &&
      head.updated_at === summary.updated_at &&
      head.has_audio === summary.has_audio &&
      head.topics.length === summary.topics.length &&
      head.topics.every((topic, i) => topic === summary.topics[i])
    ) {
      return list;
    }
    return [summary, ...list.slice(1)];
  }
  const cap = Math.min(RECENT_MAX_ITEMS, Math.max(list.length, RECENT_PAGE_SIZE));
  const rest = list.filter((item) => item.id !== summary.id);
  return [summary, ...rest].slice(0, cap);
}

function normalizeStreamItems(items: StreamCard[]): {
  cardsById: Record<string, StreamCard>;
  streamOrderIds: string[];
} {
  const cardsById: Record<string, StreamCard> = {};
  const streamOrderIds: string[] = [];
  for (const card of items) {
    const id = card.note.id;
    if (!(id in cardsById)) {
      streamOrderIds.push(id);
    }
    cardsById[id] = card;
  }
  return { cardsById, streamOrderIds };
}

interface MoteStoreState {
  initialized: boolean;
  loading: boolean;
  loadingMore: boolean;
  loadingNewer: boolean;
  vaultPath: string;
  config: GlobalConfig | null;
  taxonomy: TaxonomyOverview | null;
  trashCount: number;

  // 多流视图（模式 A：流 = 主题切片，全部流永远汇总）
  view: SidebarView;
  lens: StreamLens;
  density: StreamDensity;
  sidebarOpen: boolean;
  sidebarWidth: number;

  // 侧边栏「最近」编辑列表（按 updated_at 倒序，独立于主瀑布流视图）
  recentNotes: NoteSummary[];
  recentHasMore: boolean;
  recentLoadingMore: boolean;

  // 归一化无限流卡片与游标分页（单卡编辑仅更新 cardsById[id]，绝不改动 streamOrderIds 引用）
  cardsById: Record<string, StreamCard>;
  streamOrderIds: string[];
  hasMore: boolean;
  nextCursorCreatedAt: string | null;
  nextCursorId: string | null;
  hasNewer: boolean;
  prevCursorCreatedAt: string | null;
  prevCursorId: string | null;
  anchoredMode: boolean;
  totalMatched: number;
  timelineMonths: TimelineMonth[];
  scrollToCardRequest: ScrollToCardRequest | null;

  // 交互状态（全流同时最多 1 个原地编辑器 + 1 个放大专注浮层）
  editingCardId: string | null;
  focusModalNoteId: string | null;
  focusModalNote: Note | null;
  focusModalDraft: FocusDraftState | null;
  focusModalSessionKey: string | null;
  expandedCardIds: Record<string, boolean>;
  relatedByNoteId: Record<string, RelatedNotesResult>;
  openRelatedIds: Record<string, boolean>;
  highlightedCardId: string | null;
  newlyCreatedId: string | null;
  composerFocusNonce: number;
  mergeSourceId: string | null;
  mergingSourceIds: Record<string, boolean>;

  // 回收站多选（Record O(1) 查找）
  trashSelectMode: boolean;
  selectedTrashIds: Record<string, true>;
  selectedTrashCount: number;
  lastSelectedTrashId: string | null;

  // 兼容弹窗/设置状态
  lensOpen: boolean;
  quickSearchOpen: boolean;
  settingsOpen: boolean;
  settingsInitialTab: SettingsTabId;
  organizingNoteId: string | null;
  reclustering: boolean;
  reclusterProgress: ReclusterProgress | null;

  // 离线语音录制（ASR）与会议纪要模板状态
  asrModelStatus: AsrModelStatus | null;
  asrPresetsSnapshot: AsrPresetsSnapshot | null;
  asrDownloadProgress: AsrDownloadProgress | null;
  asrDownloading: boolean;
  asrDownloadingPreset: AsrPreset | null;
  asrSmokeTestByPreset: Partial<Record<AsrPreset, AsrSmokeTestResult>>;
  retranscribingByRecording: Record<string, AsrPreset>;
  audioPermissions: AudioPermissionStatus | null;
  activeRecording: ActiveRecordingState | null;
  recordingLevels: { mic_level: number; system_level: number; elapsed_secs: number };
  liveSegments: TranscriptSegment[];
  noteRecordingsByNoteId: Record<string, RecordingMeta[]>;
  templates: MeetingTemplate[];
  generatingSummary: GeneratingSummaryState | null;
  audioSeekTarget: AudioSeekTarget | null;
  focusBodySyncNonce: number;

  undoToast: UndoToastState | null;
  noticeToast: NoticeToastState | null;

  // 应用版本与软件更新状态
  appInfo: AppInfoDto | null;
  updateState: UpdateStateDto | null;

  // 核心动作
  bootstrap: () => Promise<void>;
  refreshAll: (preserveStream?: boolean) => Promise<void>;
  refreshRecentNotes: () => Promise<void>;
  loadMoreRecentNotes: () => Promise<void>;
  patchStreamCardsByIds: (ids: string[]) => Promise<void>;
  setView: (view: SidebarView, lensPatch?: Partial<StreamLens>) => Promise<void>;
  setLens: (patch: Partial<StreamLens>) => Promise<void>;
  clearLens: () => Promise<void>;
  setLensOpen: (open: boolean) => void;
  setDensity: (density: StreamDensity) => void;
  setSidebarOpen: (open: boolean) => void;
  toggleSidebar: () => void;
  setSidebarWidth: (width: number, persist?: boolean) => void;
  loadMoreStream: () => Promise<void>;
  loadNewerStream: () => Promise<void>;
  resetToLatestStream: () => Promise<void>;
  jumpToMonth: (month: string) => Promise<void>;
  requestScrollToCard: (noteId: string) => void;

  // 多流 Tab 固定与创建
  pinStream: (name: string) => Promise<void>;
  unpinStream: (name: string) => Promise<void>;
  deleteStream: (name: string) => Promise<void>;
  renameStream: (fromName: string, toName: string) => Promise<void>;

  // 卡片读写（串行保存防冲突）
  createNewNote: (
    initialBody?: string,
    opts?: {
      openFocus?: boolean;
      title?: string | null;
      topics?: string[] | null;
      lockTopics?: boolean;
      fromDraftSessionId?: string;
    },
  ) => Promise<Note>;
  selectNote: (
    id: string,
    fromTrash?: boolean,
    opts?: { preferTopic?: boolean },
  ) => Promise<void>;
  setEditingCardId: (id: string | null) => void;
  openFocusModal: (id: string) => Promise<void>;
  openFocusDraft: () => void;
  updateFocusDraftMeta: (patch: { topics?: string[]; topicsLocked?: boolean }) => void;
  closeFocusModal: () => void;
  toggleCardExpanded: (id: string) => void;
  toggleCardRelated: (id: string) => Promise<void>;
  touchCard: (id: string) => void;
  focusComposer: () => void;

  saveCardContent: (id: string, body: string, title?: string | null) => Promise<void>;
  updateCardMeta: (
    id: string,
    patch: {
      title?: string | null;
      topics?: string[] | null;
      tags?: string[] | null;
      lockTopics?: boolean | null;
      forceOverrideLocked?: boolean;
    },
  ) => Promise<void>;

  // 合并与拆分
  startMergeFrom: (sourceId: string) => void;
  cancelMerge: () => void;
  mergeCards: (targetId: string, sourceId: string) => Promise<void>;
  splitCard: (id: string, firstBody: string, secondBody: string) => Promise<void>;

  // AI 整理与无损重洗
  triggerAiOrganize: (noteId: string) => Promise<void>;
  triggerRecluster: (mappings?: ReclusterMapping[]) => Promise<void>;

  // 回收站
  trashNoteById: (id: string) => Promise<void>;
  restoreNoteById: (id: string) => Promise<void>;
  purgeNoteById: (id: string) => Promise<void>;
  undoLastTrash: () => Promise<void>;
  enterTrashSelectMode: () => void;
  exitTrashSelectMode: () => void;
  toggleTrashSelection: (id: string, shiftKey?: boolean) => void;
  toggleSelectAllTrash: () => void;
  restoreSelectedTrash: () => Promise<void>;
  purgeSelectedTrash: () => Promise<void>;
  emptyTrashAll: () => Promise<void>;

  // 配置与主题
  setQuickSearchOpen: (open: boolean) => void;
  openSettings: (tab?: SettingsTabId) => void;
  setSettingsTab: (tab: SettingsTabId) => void;
  closeSettings: () => void;
  saveConfig: (next: GlobalConfig) => Promise<void>;
  patchConfig: (patch: Partial<GlobalConfig>) => Promise<GlobalConfig>;
  setThemePreference: (theme: ThemePreference) => Promise<void>;
  showNotice: (message: string) => void;

  // 离线语音录制、ASR 多档模型与会议纪要模板动作
  refreshAsrModelStatus: () => Promise<void>;
  refreshAsrPresetsSnapshot: () => Promise<AsrPresetsSnapshot | null>;
  downloadAsrModel: () => Promise<void>;
  deleteAsrModel: () => Promise<void>;
  downloadAsrPreset: (
    preset: AsrPreset,
    opts?: { force?: boolean },
  ) => Promise<AsrDownloadAndCheckResult | null>;
  deleteAsrPreset: (preset: AsrPreset) => Promise<AsrPresetsSnapshot | null>;
  smokeTestAsrPreset: (preset: AsrPreset) => Promise<AsrSmokeTestResult | null>;
  retranscribeRecording: (params: {
    noteId: string;
    recordingId: string;
    presetOverride?: AsrPreset | null;
  }) => Promise<TranscriptResponse | null>;
  refreshTemplates: () => Promise<void>;
  saveMeetingTemplate: (input: SaveTemplateInput) => Promise<MeetingTemplate>;
  deleteMeetingTemplate: (id: string) => Promise<void>;
  resetBuiltinTemplate: (id: string) => Promise<MeetingTemplate>;
  loadNoteRecordings: (noteId: string, force?: boolean) => Promise<RecordingMeta[]>;
  startRecordingForNote: (
    noteId: string,
    opts?: { captureMic?: boolean; captureSystem?: boolean },
  ) => Promise<boolean>;
  createAndStartRecording: (opts?: {
    initialBody?: string;
    openFocus?: boolean;
  }) => Promise<Note | null>;
  pauseRecording: () => Promise<void>;
  resumeRecording: () => Promise<void>;
  stopRecording: () => Promise<void>;
  deleteRecording: (noteId: string, recordingId: string) => Promise<void>;
  generateSummary: (params: {
    noteId: string;
    recordingId: string;
    templateId: string;
    applyMode?: SummaryApplyMode;
  }) => Promise<Note | null>;
  seekCardAudio: (noteId: string, seconds: number) => void;

  // 应用版本与软件更新动作
  refreshAppInfo: () => Promise<void>;
  checkForUpdates: (manual?: boolean) => Promise<UpdateStateDto | null>;
  downloadUpdate: () => Promise<UpdateStateDto | null>;
  installUpdateAndRestart: () => Promise<boolean>;
  ignoreAvailableUpdate: (version: string) => Promise<void>;
  openReleasePage: (url?: string | null) => Promise<void>;
}

let undoTimer: ReturnType<typeof setTimeout> | null = null;
let noticeTimer: ReturnType<typeof setTimeout> | null = null;
let highlightTimer: ReturnType<typeof setTimeout> | null = null;
let autoUpdateTimer: ReturnType<typeof setTimeout> | null = null;
let selfMutationIgnoreUntil = 0;
let voiceEventUnsubscribers: Array<() => void> = [];
const AUTO_UPDATE_CHECK_DELAY_MS = 8_000;
const AUTO_UPDATE_COOLDOWN_MS = 12 * 60 * 60 * 1000;
const LAST_AUTO_UPDATE_KEY = "mote.lastAutoUpdateCheckAt";
const noteRecordingsInFlight = new Map<string, Promise<RecordingMeta[]>>();
let configSaveChain: Promise<unknown> = Promise.resolve();

// 全链路异步竞态版本号：任何视图/筛选/锚点切换递增 streamEpoch，过期 IPC 返回一律丢弃
let streamEpoch = 0;
let recentEpoch = 0;
let focusModalEpoch = 0;
let noticeSeq = 0;

export function markSelfMutation(windowMs = 650) {
  selfMutationIgnoreUntil = Math.max(selfMutationIgnoreUntil, Date.now() + windowMs);
}

export function isRecentSelfMutation(): boolean {
  return Date.now() < selfMutationIgnoreUntil;
}

function waitMs(ms: number): Promise<void> {
  if (ms <= 0) return Promise.resolve();
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// 按 noteId 串行化保存队列，根治快速连续输入触发的自版本冲突
const saveChainByNote = new Map<string, Promise<void>>();
const pendingDraftByNote = new Map<string, { body: string; title?: string | null }>();

export function applyThemeToDocument(theme?: ThemePreference) {
  const pref = theme ?? "system";
  try {
    if (typeof window !== "undefined") {
      window.localStorage.setItem("mote.theme", pref);
    }
  } catch {
    // 忽略无存储权限场景
  }
  const prefersDark =
    typeof window !== "undefined" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches;
  const shouldDark = pref === "dark" || (pref === "system" && prefersDark);
  if (typeof document !== "undefined") {
    document.documentElement.classList.toggle("dark", shouldDark);
  }
}

function pulseCard(
  set: (partial: Partial<MoteStoreState>) => void,
  cardId: string,
) {
  set({ highlightedCardId: cardId });
  if (highlightTimer) clearTimeout(highlightTimer);
  highlightTimer = setTimeout(() => {
    set({ highlightedCardId: null });
  }, 1400);
}

function isAsrSnapshotReadyForActive(
  snapshot: AsrPresetsSnapshot | null,
  config: GlobalConfig | null,
): boolean {
  const active = config?.asr_preset ?? snapshot?.active_preset ?? "sense-voice-small-int8";
  if (active === "disabled") return false;
  if (active === "remote-api") {
    return Boolean(
      snapshot?.remote_configured ||
        (config?.asr_api_base_url?.trim() && config?.asr_api_model?.trim()),
    );
  }
  const presetInfo = snapshot?.presets.find((p) => p.preset === active);
  return Boolean(presetInfo?.downloaded);
}

export const SIDEBAR_DEFAULT_WIDTH = 232;
export const SIDEBAR_MIN_WIDTH = 184;
export const SIDEBAR_MAX_WIDTH = 360;

export function clampSidebarWidth(width: number): number {
  if (!Number.isFinite(width)) return SIDEBAR_DEFAULT_WIDTH;
  const maxByViewport =
    typeof window !== "undefined"
      ? Math.max(SIDEBAR_MIN_WIDTH, Math.min(SIDEBAR_MAX_WIDTH, window.innerWidth - 520))
      : SIDEBAR_MAX_WIDTH;
  return Math.round(Math.max(SIDEBAR_MIN_WIDTH, Math.min(maxByViewport, width)));
}

function readInitialSidebarOpen(): boolean {
  try {
    const raw = window.localStorage.getItem("mote.sidebarOpen");
    if (raw === "false") return false;
    if (raw === "true") return true;
  } catch {
    // 忽略无存储权限场景
  }
  return true;
}

function readInitialSidebarWidth(): number {
  try {
    const raw = window.localStorage.getItem("mote.sidebarWidth");
    if (raw) {
      const parsed = Number(raw);
      if (Number.isFinite(parsed)) {
        return clampSidebarWidth(parsed);
      }
    }
  } catch {
    // 忽略无存储权限场景
  }
  return SIDEBAR_DEFAULT_WIDTH;
}

// Vite HMR 时清理残留全局事件监听，防止开发态重复注册
const viteHot = (
  import.meta as ImportMeta & { hot?: { dispose: (cb: () => void) => void } }
).hot;
if (viteHot) {
  viteHot.dispose(() => {
    for (const unsub of voiceEventUnsubscribers) unsub();
    voiceEventUnsubscribers = [];
    if (autoUpdateTimer) {
      clearTimeout(autoUpdateTimer);
      autoUpdateTimer = null;
    }
  });
}

export const useMoteStore = create<MoteStoreState>((set, get) => ({
  initialized: false,
  loading: false,
  loadingMore: false,
  loadingNewer: false,
  vaultPath: "",
  config: null,
  taxonomy: null,
  trashCount: 0,

  view: { kind: "all" },
  lens: { ...EMPTY_LENS },
  density: "comfortable",
  sidebarOpen: readInitialSidebarOpen(),
  sidebarWidth: readInitialSidebarWidth(),

  recentNotes: [],
  recentHasMore: false,
  recentLoadingMore: false,

  cardsById: {},
  streamOrderIds: [],
  hasMore: false,
  nextCursorCreatedAt: null,
  nextCursorId: null,
  hasNewer: false,
  prevCursorCreatedAt: null,
  prevCursorId: null,
  anchoredMode: false,
  totalMatched: 0,
  timelineMonths: [],
  scrollToCardRequest: null,

  editingCardId: null,
  focusModalNoteId: null,
  focusModalNote: null,
  focusModalDraft: null,
  focusModalSessionKey: null,
  expandedCardIds: {},
  relatedByNoteId: {},
  openRelatedIds: {},
  highlightedCardId: null,
  newlyCreatedId: null,
  composerFocusNonce: 0,
  mergeSourceId: null,
  mergingSourceIds: {},

  trashSelectMode: false,
  selectedTrashIds: {},
  selectedTrashCount: 0,
  lastSelectedTrashId: null,

  lensOpen: false,
  quickSearchOpen: false,
  settingsOpen: false,
  settingsInitialTab: "general",
  organizingNoteId: null,
  reclustering: false,
  reclusterProgress: null,

  asrModelStatus: null,
  asrPresetsSnapshot: null,
  asrDownloadProgress: null,
  asrDownloading: false,
  asrDownloadingPreset: null,
  asrSmokeTestByPreset: {},
  retranscribingByRecording: {},
  audioPermissions: null,
  activeRecording: null,
  recordingLevels: { mic_level: 0, system_level: 0, elapsed_secs: 0 },
  liveSegments: [],
  noteRecordingsByNoteId: {},
  templates: [],
  generatingSummary: null,
  audioSeekTarget: null,
  focusBodySyncNonce: 0,

  undoToast: null,
  noticeToast: null,

  appInfo: null,
  updateState: null,

  async bootstrap() {
    // 幂等注册 6 个语音录制 / ASR / 重洗 / 流式纪要安全事件监听（处理异步卸载防泄漏）
    if (voiceEventUnsubscribers.length === 0) {
      voiceEventUnsubscribers = [
        subscribeEvent<AsrDownloadProgress>(
          "asr-model-download-progress",
          (payload) => {
            set({
              asrDownloadProgress: payload,
              asrDownloading: payload.stage === "downloading",
              asrDownloadingPreset:
                payload.stage === "downloading" ? payload.preset : null,
            });
            if (payload.stage === "completed") {
              void get().refreshAsrPresetsSnapshot();
              void get().refreshAsrModelStatus();
            }
          },
        ),
        subscribeEvent<RecordingLevelEvent>("recording-level", (payload) => {
          const cur = get().activeRecording;
          if (!cur || cur.recording_id !== payload.recording_id) return;
          // 仅更新不可变的 recordingLevels（绝不原地 mutate activeRecording，也避免重绘非录制卡片）
          set({
            recordingLevels: {
              mic_level: payload.mic_level,
              system_level: payload.system_level,
              elapsed_secs: payload.elapsed_secs,
            },
          });
        }),
        subscribeEvent<ReclusterProgress>("recluster-progress", (payload) => {
          set({ reclusterProgress: payload });
        }),
        subscribeEvent<RecordingSegmentEvent>(
          "recording-segment",
          (payload) => {
            const cur = get().activeRecording;
            if (!cur || cur.recording_id !== payload.recording_id) return;
            set((s) => ({
              liveSegments: [...s.liveSegments, payload.segment],
            }));
          },
        ),
        subscribeEvent<RecordingErrorEvent>("recording-error", (payload) => {
          get().showNotice(payload.message || "录制过程发生异常");
        }),
        subscribeEvent<MeetingSummaryDeltaEvent>(
          "meeting-summary-delta",
          (payload) => {
            set((s) => {
              const cur = s.generatingSummary;
              if (
                !cur ||
                cur.noteId !== payload.note_id ||
                cur.recordingId !== payload.recording_id ||
                payload.done
              ) {
                return s;
              }
              return {
                generatingSummary: {
                  ...cur,
                  preview: cur.preview + payload.delta,
                },
              };
            });
          },
        ),
        subscribeEvent<UpdateStateDto>("update-state-changed", (payload) => {
          set({ updateState: payload });
        }),
      ];
    }

    const epoch = ++streamEpoch;
    set({ loading: true });
    try {
      const params = buildStreamParams(get().view, get().lens);
      // 关键路径并行直出：仅等待 getAppState + 首屏 listStream 即可立即解除白屏
      const [appState, page] = await Promise.all([
        moteApi.getAppState(),
        moteApi.listStream(params),
      ]);
      if (epoch !== streamEpoch) return;

      applyThemeToDocument(appState.config.theme);
      const { cardsById, streamOrderIds } = normalizeStreamItems(page.items);
      set({
        initialized: true,
        loading: false,
        vaultPath: appState.vault_path,
        config: appState.config,
        taxonomy: appState.taxonomy,
        trashCount: appState.trash_count,
        cardsById,
        streamOrderIds,
        hasMore: page.has_more,
        nextCursorCreatedAt: page.next_cursor_created_at ?? null,
        nextCursorId: page.next_cursor_id ?? null,
        hasNewer: Boolean(page.has_newer),
        prevCursorCreatedAt: page.prev_cursor_created_at ?? null,
        prevCursorId: page.prev_cursor_id ?? null,
        anchoredMode: Boolean(page.has_newer),
        totalMatched: page.total_matched,
      });

      // 非首屏关键数据延迟并行补齐（最近编辑 / 硬件探测 / 时间轴聚合 / 语音状态 / 模板 / 应用版本与更新状态）
      const recentReqEpoch = ++recentEpoch;
      void Promise.all([
        moteApi.listTimelineMonths(params).catch(() => null),
        moteApi.getAsrModelStatus().catch(() => null),
        moteApi.getAsrPresetsSnapshot().catch(() => null),
        moteApi.getActiveRecordingState().catch(() => null),
        moteApi.listMeetingTemplates().catch(() => [] as MeetingTemplate[]),
        moteApi.listNotes({ limit: RECENT_PAGE_SIZE + 1, offset: 0 }).catch(() => null),
        moteApi.getAppInfo().catch(() => null),
        moteApi.getUpdateState().catch(() => null),
      ]).then(
        ([
          months,
          asrStatus,
          asrSnapshot,
          activeRec,
          templates,
          recentRows,
          appInfo,
          updateState,
        ]) => {
          set((s) => ({
            ...(months && epoch === streamEpoch ? { timelineMonths: months } : {}),
            ...(recentRows && recentReqEpoch === recentEpoch
              ? {
                  recentNotes: recentRows.slice(0, RECENT_PAGE_SIZE),
                  recentHasMore: recentRows.length > RECENT_PAGE_SIZE,
                }
              : {}),
            asrModelStatus: asrStatus,
            asrPresetsSnapshot: asrSnapshot,
            activeRecording: activeRec ?? s.activeRecording,
            recordingLevels: activeRec
              ? {
                  ...s.recordingLevels,
                  elapsed_secs: activeRec.elapsed_secs,
                }
              : s.recordingLevels,
            templates,
            ...(appInfo ? { appInfo } : {}),
            ...(updateState ? { updateState } : {}),
          }));
        },
      );

      // 冷启动稳定后延迟静默检查更新（遵循自动检查开关与 12 小时节流冷却，绝不阻塞首屏）
      if (appState.config.auto_check_updates !== false) {
        let shouldAutoCheck = true;
        try {
          const lastRaw = window.localStorage.getItem(LAST_AUTO_UPDATE_KEY);
          if (lastRaw) {
            const lastMs = Number(lastRaw);
            if (Number.isFinite(lastMs) && Date.now() - lastMs < AUTO_UPDATE_COOLDOWN_MS) {
              shouldAutoCheck = false;
            }
          }
        } catch {
          // 忽略无存储权限场景
        }
        if (shouldAutoCheck) {
          if (autoUpdateTimer) clearTimeout(autoUpdateTimer);
          autoUpdateTimer = setTimeout(() => {
            autoUpdateTimer = null;
            const latestCfg = get().config;
            if (latestCfg?.auto_check_updates === false) return;
            try {
              window.localStorage.setItem(LAST_AUTO_UPDATE_KEY, String(Date.now()));
            } catch {
              // 忽略无存储权限场景
            }
            void get().checkForUpdates(false);
          }, AUTO_UPDATE_CHECK_DELAY_MS);
        }
      }
    } catch (err) {
      if (epoch !== streamEpoch) return;
      set({ initialized: true, loading: false });
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.initFailed"),
      );
    }
  },

  async refreshAll(preserveStream = true) {
    const epoch = streamEpoch;
    const {
      view,
      lens,
      streamOrderIds,
      cardsById,
      anchoredMode,
      hasNewer,
    } = get();
    // 单次后端上限 200；若用户已向下滚动加载超过 200 条，刷新首窗后平滑保留尾部避免丢失阅读位置
    const loadedLen = streamOrderIds.length;
    const limit = preserveStream ? Math.min(Math.max(36, loadedLen), 200) : 36;
    const anchorExtra: Partial<StreamQueryParams> = { limit };
    if (preserveStream && anchoredMode && loadedLen > 0) {
      const firstCard = cardsById[streamOrderIds[0]];
      if (firstCard) {
        const beforeIso = bumpIsoByMs(firstCard.note.created_at, 1000);
        if (beforeIso) {
          anchorExtra.beforeCreatedAt = beforeIso;
        } else {
          anchorExtra.anchorMonth = firstCard.note.created_at.slice(0, 7);
        }
      }
    }
    const params = buildStreamParams(view, lens, anchorExtra);
    try {
      const [appState, page, months] = await Promise.all([
        moteApi.getAppState(),
        moteApi.listStream(params),
        moteApi.listTimelineMonths(buildStreamParams(view, lens)),
      ]);
      // 若期间视图/筛选/锚点已切换，静默丢弃过期刷新结果
      if (epoch !== streamEpoch) return;

      applyThemeToDocument(appState.config.theme);

      set((s) => {
        if (epoch !== streamEpoch) return s;

        // 如果正在编辑某张卡且有未提交草稿，保留前端正在输入中的版本，避免后台刷新打断打字
        const mergedPageItems = page.items.map((item) => {
          if (item.note.id === s.editingCardId && pendingDraftByNote.has(item.note.id)) {
            return s.cardsById[item.note.id] ?? item;
          }
          return item;
        });

        const nextCardsById: Record<string, StreamCard> = {};
        const nextOrderIds: string[] = [];
        const seen = new Set<string>();

        for (const item of mergedPageItems) {
          const id = item.note.id;
          nextCardsById[id] = item;
          if (!seen.has(id)) {
            seen.add(id);
            nextOrderIds.push(id);
          }
        }

        // 若 preserveStream 且本地加载条数超过本次 200 上限，保留尾部已加载卡片（过滤仍在当前视图匹配的项）防止滚动跳回顶部
        let keepTail = false;
        if (preserveStream && s.streamOrderIds.length > limit && mergedPageItems.length > 0) {
          const oldestFresh = mergedPageItems[mergedPageItems.length - 1];
          for (const oldId of s.streamOrderIds) {
            if (seen.has(oldId)) continue;
            const oldCard = s.cardsById[oldId];
            if (
              oldCard &&
              compareStreamCardsDesc(oldCard, oldestFresh) > 0 &&
              cardMatchesViewAndSimpleLens(oldCard, s.view, s.lens)
            ) {
              seen.add(oldId);
              nextOrderIds.push(oldId);
              nextCardsById[oldId] = oldCard;
              keepTail = true;
            }
          }
        }

        let focusModalNote = s.focusModalNote;
        if (s.focusModalNoteId && !pendingDraftByNote.has(s.focusModalNoteId)) {
          const fresh = nextCardsById[s.focusModalNoteId];
          if (fresh && focusModalNote) {
            focusModalNote = {
              ...focusModalNote,
              meta: { ...focusModalNote.meta, ...fresh.note },
              body: fresh.body,
            };
          }
        }

        const nextHasNewer =
          preserveStream && anchoredMode
            ? (page.has_newer ?? hasNewer)
            : Boolean(page.has_newer);
        const firstMerged = nextOrderIds.length > 0 ? nextCardsById[nextOrderIds[0]] : undefined;
        const lastMerged =
          nextOrderIds.length > 0
            ? nextCardsById[nextOrderIds[nextOrderIds.length - 1]]
            : undefined;

        return {
          vaultPath: appState.vault_path,
          config: appState.config,
          taxonomy: appState.taxonomy,
          trashCount: appState.trash_count,
          cardsById: nextCardsById,
          streamOrderIds: nextOrderIds,
          hasMore: keepTail ? s.hasMore : page.has_more,
          nextCursorCreatedAt: keepTail
            ? (s.nextCursorCreatedAt ?? lastMerged?.note.created_at ?? null)
            : (page.next_cursor_created_at ?? null),
          nextCursorId: keepTail
            ? (s.nextCursorId ?? lastMerged?.note.id ?? null)
            : (page.next_cursor_id ?? null),
          hasNewer: nextHasNewer,
          prevCursorCreatedAt:
            page.prev_cursor_created_at ??
            (nextHasNewer && firstMerged ? firstMerged.note.created_at : null),
          prevCursorId:
            page.prev_cursor_id ??
            (nextHasNewer && firstMerged ? firstMerged.note.id : null),
          anchoredMode: nextHasNewer,
          totalMatched: page.total_matched,
          timelineMonths: months,
          focusModalNote,
        };
      });
      void get().refreshRecentNotes();
    } catch {
      // 后台刷新偶发失败静默忽略
    }
  },

  async refreshRecentNotes() {
    const reqEpoch = ++recentEpoch;
    const targetLimit = Math.min(
      RECENT_MAX_ITEMS,
      Math.max(RECENT_PAGE_SIZE, get().recentNotes.length),
    );
    try {
      const rows = await moteApi.listNotes({ limit: targetLimit + 1, offset: 0 });
      if (reqEpoch !== recentEpoch) return;
      set({
        recentNotes: rows.slice(0, targetLimit),
        recentHasMore: rows.length > targetLimit && targetLimit < RECENT_MAX_ITEMS,
      });
    } catch {
      // 静默忽略后台刷新异常
    }
  },

  async loadMoreRecentNotes() {
    const { recentHasMore, recentLoadingMore, recentNotes } = get();
    if (!recentHasMore || recentLoadingMore) return;
    if (recentNotes.length >= RECENT_MAX_ITEMS) {
      set({ recentHasMore: false });
      return;
    }
    const reqEpoch = recentEpoch;
    const offset = recentNotes.length;
    set({ recentLoadingMore: true });
    try {
      const rows = await moteApi.listNotes({
        limit: RECENT_PAGE_SIZE + 1,
        offset,
      });
      if (reqEpoch !== recentEpoch) {
        set({ recentLoadingMore: false });
        return;
      }
      set((s) => {
        if (reqEpoch !== recentEpoch) {
          return { recentLoadingMore: false };
        }
        const seen = new Set(s.recentNotes.map((item) => item.id));
        const appended = rows
          .slice(0, RECENT_PAGE_SIZE)
          .filter((item) => !seen.has(item.id));
        const nextList = [...s.recentNotes, ...appended].slice(0, RECENT_MAX_ITEMS);
        return {
          recentNotes: nextList,
          recentHasMore:
            rows.length > RECENT_PAGE_SIZE && nextList.length < RECENT_MAX_ITEMS,
          recentLoadingMore: false,
        };
      });
    } catch {
      set({ recentLoadingMore: false });
    }
  },

  async patchStreamCardsByIds(ids) {
    const uniqueIds = Array.from(new Set(ids.map((id) => id.trim()).filter(Boolean)));
    if (uniqueIds.length === 0) return;
    if (uniqueIds.length > 5) {
      await get().refreshAll(true);
      return;
    }

    const epoch = streamEpoch;
    const { lens } = get();
    // 处于文本搜索态时无法仅在前端准确判定新卡是否命中 FTS5/语义查询，直接回退精准刷新
    if (lens.query.trim()) {
      await get().refreshAll(true);
      return;
    }

    try {
      const [freshCards, taxonomy] = await Promise.all([
        moteApi.getStreamCardsByIds(uniqueIds),
        moteApi.listTaxonomy(),
      ]);
      if (epoch !== streamEpoch) return;

      const freshById = new Map(freshCards.map((c) => [c.note.id, c]));
      let structuralChange = false;
      let viewSnapshot = get().view;
      let lensSnapshot = get().lens;

      set((s) => {
        if (epoch !== streamEpoch) return s;
        viewSnapshot = s.view;
        lensSnapshot = s.lens;

        const nextCardsById = { ...s.cardsById };
        let nextOrderIds = s.streamOrderIds;
        let orderMutated = false;

        const ensureMutableOrder = () => {
          if (!orderMutated) {
            nextOrderIds = [...s.streamOrderIds];
            orderMutated = true;
          }
        };

        for (const id of uniqueIds) {
          if (id === s.editingCardId && pendingDraftByNote.has(id)) {
            continue;
          }
          const fresh = freshById.get(id);
          const existed = id in nextCardsById;

          if (!fresh) {
            if (existed) {
              delete nextCardsById[id];
              ensureMutableOrder();
              nextOrderIds = nextOrderIds.filter((x) => x !== id);
              structuralChange = true;
            }
            continue;
          }

          const matches = cardMatchesViewAndSimpleLens(fresh, s.view, s.lens);
          if (existed) {
            if (matches) {
              nextCardsById[id] = fresh;
            } else {
              delete nextCardsById[id];
              ensureMutableOrder();
              nextOrderIds = nextOrderIds.filter((x) => x !== id);
              structuralChange = true;
            }
          } else if (matches && !s.anchoredMode) {
            const oldestId = nextOrderIds[nextOrderIds.length - 1];
            const oldestLoaded = oldestId ? nextCardsById[oldestId] : undefined;
            const fitsWindow =
              nextOrderIds.length === 0 ||
              !s.hasMore ||
              (oldestLoaded && compareStreamCardsDesc(fresh, oldestLoaded) <= 0);
            if (fitsWindow) {
              nextCardsById[id] = fresh;
              ensureMutableOrder();
              nextOrderIds.push(id);
              nextOrderIds.sort((aId, bId) =>
                compareStreamCardsDesc(nextCardsById[aId], nextCardsById[bId]),
              );
              structuralChange = true;
            }
          }
        }

        let focusModalNote = s.focusModalNote;
        if (
          s.focusModalNoteId &&
          !pendingDraftByNote.has(s.focusModalNoteId) &&
          freshById.has(s.focusModalNoteId) &&
          focusModalNote
        ) {
          const freshFocus = freshById.get(s.focusModalNoteId)!;
          focusModalNote = {
            ...focusModalNote,
            meta: { ...focusModalNote.meta, ...freshFocus.note },
            body: freshFocus.body,
          };
        }

        const delta = nextOrderIds.length - s.streamOrderIds.length;
        return {
          taxonomy,
          cardsById: nextCardsById,
          streamOrderIds: nextOrderIds,
          totalMatched: Math.max(0, s.totalMatched + delta),
          focusModalNote,
        };
      });

      if (structuralChange && epoch === streamEpoch) {
        void moteApi
          .listTimelineMonths(buildStreamParams(viewSnapshot, lensSnapshot))
          .then((timelineMonths) => {
            if (epoch === streamEpoch) {
              set({ timelineMonths });
            }
          })
          .catch(() => {});
      }
      void get().refreshRecentNotes();
    } catch {
      if (epoch === streamEpoch) {
        await get().refreshAll(true);
      }
    }
  },

  async setView(view, lensPatch) {
    const epoch = ++streamEpoch;
    const baseLens =
      view.kind === "trash"
        ? { ...EMPTY_LENS }
        : { ...get().lens, uncategorizedOnly: false };
    const nextLens: StreamLens = lensPatch ? { ...baseLens, ...lensPatch } : baseLens;
    set({
      view,
      lens: nextLens,
      loading: true,
      loadingMore: false,
      loadingNewer: false,
      settingsOpen: false,
      editingCardId: null,
      mergeSourceId: null,
      trashSelectMode: false,
      selectedTrashIds: {},
      selectedTrashCount: 0,
      lastSelectedTrashId: null,
    });
    const params = buildStreamParams(view, nextLens);
    try {
      const [page, months] = await Promise.all([
        moteApi.listStream(params),
        moteApi.listTimelineMonths(params),
      ]);
      if (epoch !== streamEpoch) return;
      const { cardsById, streamOrderIds } = normalizeStreamItems(page.items);
      set({
        loading: false,
        cardsById,
        streamOrderIds,
        hasMore: page.has_more,
        nextCursorCreatedAt: page.next_cursor_created_at ?? null,
        nextCursorId: page.next_cursor_id ?? null,
        hasNewer: Boolean(page.has_newer),
        prevCursorCreatedAt: page.prev_cursor_created_at ?? null,
        prevCursorId: page.prev_cursor_id ?? null,
        anchoredMode: Boolean(page.has_newer),
        totalMatched: page.total_matched,
        timelineMonths: months,
      });
    } catch (err) {
      if (epoch !== streamEpoch) return;
      set({ loading: false });
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.initFailed"),
      );
    }
  },

  async setLens(patch) {
    const epoch = ++streamEpoch;
    const nextLens: StreamLens = { ...get().lens, ...patch };
    const { view } = get();
    set({
      lens: nextLens,
      loading: true,
      loadingMore: false,
      loadingNewer: false,
      settingsOpen: false,
    });
    const params = buildStreamParams(view, nextLens);
    try {
      const [page, months] = await Promise.all([
        moteApi.listStream(params),
        moteApi.listTimelineMonths(params),
      ]);
      if (epoch !== streamEpoch) return;
      const { cardsById, streamOrderIds } = normalizeStreamItems(page.items);
      set({
        loading: false,
        cardsById,
        streamOrderIds,
        hasMore: page.has_more,
        nextCursorCreatedAt: page.next_cursor_created_at ?? null,
        nextCursorId: page.next_cursor_id ?? null,
        hasNewer: Boolean(page.has_newer),
        prevCursorCreatedAt: page.prev_cursor_created_at ?? null,
        prevCursorId: page.prev_cursor_id ?? null,
        anchoredMode: Boolean(page.has_newer),
        totalMatched: page.total_matched,
        timelineMonths: months,
      });
    } catch (err) {
      if (epoch !== streamEpoch) return;
      set({ loading: false });
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.initFailed"),
      );
    }
  },

  async clearLens() {
    await get().setLens({ ...EMPTY_LENS });
    set({ lensOpen: false });
  },

  setLensOpen(open) {
    set({ lensOpen: open });
  },

  setDensity(density) {
    set({ density });
  },

  setSidebarOpen(open) {
    try {
      window.localStorage.setItem("mote.sidebarOpen", open ? "true" : "false");
    } catch {
      // 忽略存储异常
    }
    set({ sidebarOpen: open });
  },

  toggleSidebar() {
    get().setSidebarOpen(!get().sidebarOpen);
  },

  setSidebarWidth(width, persist = false) {
    const next = clampSidebarWidth(width);
    if (persist) {
      try {
        window.localStorage.setItem("mote.sidebarWidth", String(next));
      } catch {
        // 忽略存储异常
      }
    }
    set({ sidebarWidth: next });
  },

  async loadMoreStream() {
    const epoch = streamEpoch;
    const { hasMore, loadingMore, view, lens, nextCursorCreatedAt, nextCursorId } = get();
    if (!hasMore || loadingMore || !nextCursorCreatedAt) return;
    set({ loadingMore: true });
    try {
      const params = buildStreamParams(view, lens, {
        beforeCreatedAt: nextCursorCreatedAt,
        beforeId: nextCursorId,
        limit: 36,
      });
      const page = await moteApi.listStream(params);
      if (epoch !== streamEpoch) return;
      set((s) => {
        if (epoch !== streamEpoch) return s;
        const nextCardsById = { ...s.cardsById };
        const appendedIds: string[] = [];
        for (const item of page.items) {
          const id = item.note.id;
          if (!(id in nextCardsById)) {
            appendedIds.push(id);
          }
          nextCardsById[id] = item;
        }
        return {
          loadingMore: false,
          cardsById: nextCardsById,
          streamOrderIds:
            appendedIds.length > 0
              ? [...s.streamOrderIds, ...appendedIds]
              : s.streamOrderIds,
          hasMore: page.has_more,
          nextCursorCreatedAt: page.next_cursor_created_at ?? null,
          nextCursorId: page.next_cursor_id ?? null,
          totalMatched: page.total_matched,
        };
      });
    } catch {
      if (epoch === streamEpoch) {
        set({ loadingMore: false });
      }
    }
  },

  async loadNewerStream() {
    const epoch = streamEpoch;
    const {
      hasNewer,
      loadingNewer,
      view,
      lens,
      prevCursorCreatedAt,
      prevCursorId,
      streamOrderIds,
      cardsById,
    } = get();
    const firstCard = streamOrderIds.length > 0 ? cardsById[streamOrderIds[0]] : undefined;
    const cursorCreatedAt = prevCursorCreatedAt ?? firstCard?.note.created_at ?? null;
    const cursorId = prevCursorId ?? firstCard?.note.id ?? null;
    if (!hasNewer || loadingNewer || !cursorCreatedAt) return;
    set({ loadingNewer: true });
    try {
      const params = buildStreamParams(view, lens, {
        afterCreatedAt: cursorCreatedAt,
        afterId: cursorId,
        limit: 36,
      });
      const page = await moteApi.listStream(params);
      if (epoch !== streamEpoch) return;
      set((s) => {
        if (epoch !== streamEpoch) return s;
        const nextCardsById = { ...s.cardsById };
        const prependedIds: string[] = [];
        for (const item of page.items) {
          const id = item.note.id;
          if (!(id in nextCardsById)) {
            prependedIds.push(id);
          }
          nextCardsById[id] = item;
        }
        const nextOrderIds =
          prependedIds.length > 0
            ? [...prependedIds, ...s.streamOrderIds]
            : s.streamOrderIds;
        const nextHasNewer = Boolean(page.has_newer);
        const first = nextOrderIds.length > 0 ? nextCardsById[nextOrderIds[0]] : undefined;
        return {
          loadingNewer: false,
          cardsById: nextCardsById,
          streamOrderIds: nextOrderIds,
          hasNewer: nextHasNewer,
          prevCursorCreatedAt:
            page.prev_cursor_created_at ?? (nextHasNewer && first ? first.note.created_at : null),
          prevCursorId:
            page.prev_cursor_id ?? (nextHasNewer && first ? first.note.id : null),
          anchoredMode: nextHasNewer,
          totalMatched: page.total_matched || s.totalMatched,
        };
      });
    } catch {
      if (epoch === streamEpoch) {
        set({ loadingNewer: false });
      }
    }
  },

  async resetToLatestStream() {
    const epoch = ++streamEpoch;
    const { view, lens } = get();
    set({ loading: true, loadingMore: false, loadingNewer: false });
    try {
      const params = buildStreamParams(view, lens, { limit: 36 });
      const [page, months] = await Promise.all([
        moteApi.listStream(params),
        moteApi.listTimelineMonths(params),
      ]);
      if (epoch !== streamEpoch) return;
      const { cardsById, streamOrderIds } = normalizeStreamItems(page.items);
      set({
        loading: false,
        cardsById,
        streamOrderIds,
        hasMore: page.has_more,
        nextCursorCreatedAt: page.next_cursor_created_at ?? null,
        nextCursorId: page.next_cursor_id ?? null,
        hasNewer: false,
        prevCursorCreatedAt: null,
        prevCursorId: null,
        anchoredMode: false,
        totalMatched: page.total_matched,
        timelineMonths: months,
      });
      const el = document.getElementById("mote-stream-scroll");
      el?.scrollTo({ top: 0, behavior: "smooth" });
    } catch {
      if (epoch === streamEpoch) {
        set({ loading: false });
      }
    }
  },

  requestScrollToCard(noteId) {
    set((s) => ({
      scrollToCardRequest: {
        noteId,
        nonce: (s.scrollToCardRequest?.nonce ?? 0) + 1,
      },
    }));
  },

  async jumpToMonth(month) {
    // 1. 目标月份已在当前流中：直接通过虚拟列表 scrollToIndex 定位
    const { streamOrderIds, cardsById } = get();
    const existingId = streamOrderIds.find((id) =>
      cardsById[id]?.note.created_at.startsWith(month),
    );
    if (existingId) {
      get().requestScrollToCard(existingId);
      pulseCard(set, existingId);
      return;
    }

    // 2. 真锚点一步直达任意历史月份
    const epoch = ++streamEpoch;
    const { view, lens } = get();
    set({ loading: true, loadingMore: false, loadingNewer: false });
    try {
      const params = buildStreamParams(view, lens, {
        anchorMonth: month,
        limit: 36,
      });
      const page = await moteApi.listStream(params);
      if (epoch !== streamEpoch) return;

      const { cardsById: nextById, streamOrderIds: nextOrder } = normalizeStreamItems(
        page.items,
      );
      const nextHasNewer = Boolean(page.has_newer);
      const firstItem = page.items[0];
      const target =
        page.items.find((c) => c.note.created_at.startsWith(month)) ?? firstItem;

      set((s) => ({
        loading: false,
        cardsById: nextById,
        streamOrderIds: nextOrder,
        hasMore: page.has_more,
        nextCursorCreatedAt: page.next_cursor_created_at ?? null,
        nextCursorId: page.next_cursor_id ?? null,
        hasNewer: nextHasNewer,
        prevCursorCreatedAt:
          page.prev_cursor_created_at ??
          (nextHasNewer && firstItem ? firstItem.note.created_at : null),
        prevCursorId:
          page.prev_cursor_id ??
          (nextHasNewer && firstItem ? firstItem.note.id : null),
        anchoredMode: nextHasNewer,
        totalMatched: page.total_matched,
        scrollToCardRequest: target
          ? {
              noteId: target.note.id,
              nonce: (s.scrollToCardRequest?.nonce ?? 0) + 1,
            }
          : s.scrollToCardRequest,
      }));
      if (target) {
        pulseCard(set, target.note.id);
      }
    } catch {
      if (epoch === streamEpoch) {
        set({ loading: false });
      }
    }
  },

  async pinStream(name) {
    const cleaned = name.trim();
    if (!cleaned) return;
    try {
      const prev = get().config?.pinned_streams ?? [];
      if (!prev.includes(cleaned)) {
        const nextCfg = await moteApi.updatePinnedStreams([...prev, cleaned]);
        set({ config: nextCfg });
      }
      await get().setView({ kind: "topic", topic: cleaned });
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.updateTopicsFailed"),
      );
    }
  },

  async unpinStream(name) {
    try {
      const prev = get().config?.pinned_streams ?? [];
      const nextList = prev.filter((s) => s !== name);
      const nextCfg = await moteApi.updatePinnedStreams(nextList);
      set({ config: nextCfg });
      const currentView = get().view;
      if (currentView.kind === "topic" && currentView.topic === name) {
        await get().setView({ kind: "all" });
      }
      get().showNotice(translate("toast.unpinnedStream", { name }));
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.updateTopicsFailed"),
      );
    }
  },

  async deleteStream(name) {
    const cleaned = name.trim();
    if (!cleaned) return;
    try {
      markSelfMutation();
      const res = await moteApi.deleteStream(cleaned);
      set({ config: res.config });
      const currentView = get().view;
      if (currentView.kind === "topic" && currentView.topic === cleaned) {
        // 切回全部流已重新拉取 stream + months，只需顺带刷新 taxonomy，无需重复全量 refreshAll
        await get().setView({ kind: "all" });
        void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
        void get().refreshRecentNotes();
      } else {
        await get().refreshAll(true);
      }
      get().showNotice(
        res.updated_notes > 0
          ? translate("toast.deletedStreamWithNotes", {
              name: cleaned,
              count: res.updated_notes,
            })
          : translate("toast.deletedStream", { name: cleaned }),
      );
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.deleteStreamFailed"),
      );
    }
  },

  async renameStream(fromName, toName) {
    const from = fromName.trim();
    const to = toName.trim();
    if (!from || !to || from === to) return;
    try {
      markSelfMutation();
      const res = await moteApi.renameStream(from, to);
      set({ config: res.config });
      const currentView = get().view;
      if (currentView.kind === "topic" && currentView.topic === from) {
        await get().setView({ kind: "topic", topic: to });
        void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
        void get().refreshRecentNotes();
      } else {
        await get().refreshAll(true);
      }
      get().showNotice(
        res.updated_notes > 0
          ? translate("toast.renamedStreamWithNotes", {
              from,
              to,
              count: res.updated_notes,
            })
          : translate("toast.renamedStream", { to }),
      );
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.renameStreamFailed"),
      );
    }
  },

  async createNewNote(initialBody = "", opts) {
    markSelfMutation();
    const currentView = get().view;
    const hasExplicitTopics = opts?.topics !== undefined;
    const targetTopics = hasExplicitTopics
      ? opts.topics
      : currentView.kind === "topic"
        ? [currentView.topic]
        : null;
    const lockTopics = hasExplicitTopics
      ? (opts?.lockTopics ?? Boolean(targetTopics && targetTopics.length > 0))
      : Boolean(targetTopics);
    const created = await moteApi.createNote({
      body: initialBody,
      title: opts?.title ?? null,
      topics: targetTopics,
      lockTopics,
    });

    const nextView: SidebarView =
      currentView.kind === "trash" ? { kind: "all" } : currentView;
    const nextLens = isLensActive(get().lens) ? { ...EMPTY_LENS } : get().lens;

    const newCard: StreamCard = {
      note: noteToSummary(created.meta),
      body: created.body,
      last_touched_at: created.meta.updated_at,
      touch_count: 0,
      patina_level: 0,
    };

    const resolveFocusPatch = (s: MoteStoreState) => {
      if (opts?.fromDraftSessionId) {
        // 仅当同一草稿会话仍在打开时平滑接管并保持 sessionKey 不变，避免关闭后再弹回或重建编辑器
        if (s.focusModalDraft?.sessionId === opts.fromDraftSessionId) {
          return {
            focusModalNoteId: created.meta.id,
            focusModalNote: created,
            focusModalDraft: null,
          };
        }
        return {};
      }
      if (opts?.openFocus) {
        return {
          focusModalNoteId: created.meta.id,
          focusModalNote: created,
          focusModalDraft: null,
          focusModalSessionKey: created.meta.id,
        };
      }
      return {};
    };

    const inPlaceInsert =
      nextView.kind === currentView.kind &&
      !isLensActive(get().lens) &&
      !get().anchoredMode;

    if (inPlaceInsert) {
      const epoch = streamEpoch;
      set((s) => ({
        cardsById: { ...s.cardsById, [created.meta.id]: newCard },
        streamOrderIds: [
          created.meta.id,
          ...s.streamOrderIds.filter((id) => id !== created.meta.id),
        ],
        recentNotes: upsertRecentList(s.recentNotes, newCard.note),
        totalMatched: s.totalMatched + 1,
        newlyCreatedId: created.meta.id,
        editingCardId: opts?.openFocus ? null : initialBody.trim() ? null : created.meta.id,
        ...resolveFocusPatch(s),
      }));

      // 原地插入时后台刷新分类与时间轴
      void Promise.all([
        moteApi.listTaxonomy(),
        moteApi.listTimelineMonths(buildStreamParams(nextView, nextLens)),
      ])
        .then(([taxonomy, timelineMonths]) => {
          set((s) => ({
            taxonomy,
            ...(epoch === streamEpoch ? { timelineMonths } : {}),
            ...(s ? {} : {}),
          }));
        })
        .catch(() => {});
    } else {
      const epoch = ++streamEpoch;
      const params = buildStreamParams(nextView, nextLens);
      const [page, months, taxonomy] = await Promise.all([
        moteApi.listStream(params),
        moteApi.listTimelineMonths(params),
        moteApi.listTaxonomy().catch(() => null),
      ]);
      if (epoch === streamEpoch) {
        const { cardsById, streamOrderIds } = normalizeStreamItems(page.items);
        set((s) => ({
          view: nextView,
          lens: nextLens,
          cardsById,
          streamOrderIds,
          hasMore: page.has_more,
          nextCursorCreatedAt: page.next_cursor_created_at ?? null,
          nextCursorId: page.next_cursor_id ?? null,
          hasNewer: false,
          prevCursorCreatedAt: null,
          prevCursorId: null,
          anchoredMode: false,
          totalMatched: page.total_matched,
          timelineMonths: months,
          taxonomy: taxonomy ?? s.taxonomy,
          recentNotes: upsertRecentList(s.recentNotes, newCard.note),
          newlyCreatedId: created.meta.id,
          editingCardId: opts?.openFocus ? null : initialBody.trim() ? null : created.meta.id,
          ...resolveFocusPatch(s),
        }));
      }
    }

    setTimeout(() => {
      if (get().newlyCreatedId === created.meta.id) {
        set({ newlyCreatedId: null });
      }
    }, 360);

    const autoOrg = get().config?.auto_organize_enabled ?? true;
    if (
      autoOrg &&
      !created.meta.topics_locked &&
      created.meta.topics.length === 0 &&
      created.body.trim().length >= 12
    ) {
      void get().triggerAiOrganize(created.meta.id);
    }

    return created;
  },

  async selectNote(id, fromTrash = false, opts) {
    if (get().settingsOpen) {
      set({ settingsOpen: false });
    }
    if (fromTrash) {
      if (get().view.kind !== "trash") {
        await get().setView({ kind: "trash" });
      }
      await get().openFocusModal(id);
      return;
    }

    const preferTopic = Boolean(opts?.preferTopic);
    const currentState = get();

    // 若指定按所属瀑布流定位（如侧边栏「最近」左键/右键定位）：
    // 有主题则进入对应主题瀑布流，无主题则进入「全部」瀑布流
    if (preferTopic) {
      let noteMeta: NoteSummary | null =
        currentState.recentNotes.find((n) => n.id === id) ??
        currentState.cardsById[id]?.note ??
        null;
      if (!noteMeta) {
        const fetched = await moteApi.getNote(id).catch(() => null);
        if (fetched) {
          noteMeta = noteToSummary(fetched.meta);
        }
      }
      const topics = (noteMeta?.topics ?? []).filter((t) => Boolean(t.trim()));
      const curView = get().view;
      const targetView: SidebarView =
        topics.length > 0
          ? curView.kind === "topic" && topics.includes(curView.topic)
            ? curView
            : { kind: "topic", topic: topics[0] }
          : { kind: "all" };

      const alreadyInTargetView =
        (targetView.kind === "all" && curView.kind === "all") ||
        (targetView.kind === "topic" &&
          curView.kind === "topic" &&
          curView.topic === targetView.topic);

      if (alreadyInTargetView && Boolean(get().cardsById[id])) {
        get().touchCard(id);
        get().requestScrollToCard(id);
        pulseCard(set, id);
        return;
      }

      const epoch = ++streamEpoch;
      const targetLens: StreamLens = { ...EMPTY_LENS };
      set({
        view: targetView,
        lens: targetLens,
        loading: true,
        loadingMore: false,
        loadingNewer: false,
        editingCardId: null,
        mergeSourceId: null,
        trashSelectMode: false,
        selectedTrashIds: {},
        selectedTrashCount: 0,
        lastSelectedTrashId: null,
      });

      let found = false;
      try {
        // 先拉取目标瀑布流首屏，避免刚编辑过的新卡误入历史锚点模式
        const [firstPage, months] = await Promise.all([
          moteApi.listStream(buildStreamParams(targetView, targetLens, { limit: 36 })),
          moteApi.listTimelineMonths(buildStreamParams(targetView, targetLens)),
        ]);
        if (epoch !== streamEpoch) return;

        let chosenPage = firstPage;
        found = chosenPage.items.some((c) => c.note.id === id);

        if (!found) {
          const createdAt =
            noteMeta?.created_at ??
            (await moteApi.getNoteCreatedAt(id).catch(() => null));
          if (epoch !== streamEpoch) return;

          if (createdAt) {
            const anchorMonth = createdAt.slice(0, 7);
            const anchorPage = await moteApi.listStream(
              buildStreamParams(targetView, targetLens, {
                anchorMonth,
                limit: 36,
              }),
            );
            if (epoch !== streamEpoch) return;
            if (anchorPage.items.some((c) => c.note.id === id)) {
              chosenPage = anchorPage;
              found = true;
            } else {
              const beforeIso = bumpIsoByMs(createdAt, 1000);
              if (beforeIso) {
                const exactPage = await moteApi.listStream(
                  buildStreamParams(targetView, targetLens, {
                    beforeCreatedAt: beforeIso,
                    limit: 36,
                  }),
                );
                if (epoch !== streamEpoch) return;
                if (exactPage.items.some((c) => c.note.id === id)) {
                  chosenPage = {
                    ...exactPage,
                    has_newer: exactPage.has_newer ?? true,
                  };
                  found = true;
                }
              }
            }
          }
        }

        const { cardsById, streamOrderIds } = normalizeStreamItems(chosenPage.items);
        const nextHasNewer = Boolean(chosenPage.has_newer);
        const firstItem = chosenPage.items[0];
        set({
          loading: false,
          view: targetView,
          lens: targetLens,
          cardsById,
          streamOrderIds,
          hasMore: chosenPage.has_more,
          nextCursorCreatedAt: chosenPage.next_cursor_created_at ?? null,
          nextCursorId: chosenPage.next_cursor_id ?? null,
          hasNewer: nextHasNewer,
          prevCursorCreatedAt:
            chosenPage.prev_cursor_created_at ??
            (nextHasNewer && firstItem ? firstItem.note.created_at : null),
          prevCursorId:
            chosenPage.prev_cursor_id ??
            (nextHasNewer && firstItem ? firstItem.note.id : null),
          anchoredMode: nextHasNewer,
          totalMatched: chosenPage.total_matched,
          timelineMonths: months,
        });
      } catch {
        if (epoch === streamEpoch) {
          set({ loading: false });
        }
      }

      get().touchCard(id);
      if (found) {
        get().requestScrollToCard(id);
        pulseCard(set, id);
      } else {
        await get().openFocusModal(id);
      }
      return;
    }

    // 1. 先在当前流直接查找；命中即用虚拟列表 scrollToIndex 定位
    let found = Boolean(get().cardsById[id] && get().view.kind !== "trash");
    if (!found) {
      const epoch = ++streamEpoch;
      const createdAt = await moteApi.getNoteCreatedAt(id).catch(() => null);
      if (epoch !== streamEpoch) return;

      if (createdAt) {
        const targetView: SidebarView = { kind: "all" };
        const targetLens: StreamLens = { ...EMPTY_LENS };
        const needSwitchView =
          get().view.kind !== "all" || isLensActive(get().lens);
        const anchorMonth = createdAt.slice(0, 7);

        try {
          const [anchorPage, months] = await Promise.all([
            moteApi.listStream(
              buildStreamParams(targetView, targetLens, {
                anchorMonth,
                limit: 36,
              }),
            ),
            needSwitchView
              ? moteApi.listTimelineMonths(buildStreamParams(targetView, targetLens))
              : Promise.resolve(null),
          ]);
          if (epoch !== streamEpoch) return;

          let chosenPage = anchorPage;
          found = chosenPage.items.some((c) => c.note.id === id);

          // 单月超过 36 篇时，按精确创建时间点再做一次直达定位
          if (!found) {
            const beforeIso = bumpIsoByMs(createdAt, 1000);
            if (beforeIso) {
              const exactPage = await moteApi.listStream(
                buildStreamParams(targetView, targetLens, {
                  beforeCreatedAt: beforeIso,
                  limit: 36,
                }),
              );
              if (epoch !== streamEpoch) return;
              if (exactPage.items.some((c) => c.note.id === id)) {
                chosenPage = {
                  ...exactPage,
                  has_newer: exactPage.has_newer ?? true,
                };
                found = true;
              }
            }
          }

          const { cardsById, streamOrderIds } = normalizeStreamItems(chosenPage.items);
          const nextHasNewer = Boolean(chosenPage.has_newer);
          const firstItem = chosenPage.items[0];
          set((s) => ({
            view: targetView,
            lens: targetLens,
            cardsById,
            streamOrderIds,
            hasMore: chosenPage.has_more,
            nextCursorCreatedAt: chosenPage.next_cursor_created_at ?? null,
            nextCursorId: chosenPage.next_cursor_id ?? null,
            hasNewer: nextHasNewer,
            prevCursorCreatedAt:
              chosenPage.prev_cursor_created_at ??
              (nextHasNewer && firstItem ? firstItem.note.created_at : null),
            prevCursorId:
              chosenPage.prev_cursor_id ??
              (nextHasNewer && firstItem ? firstItem.note.id : null),
            anchoredMode: nextHasNewer,
            totalMatched: chosenPage.total_matched,
            timelineMonths: months ?? s.timelineMonths,
          }));
        } catch {
          // 锚点拉取失败时降级到全屏直开
        }
      }
    }

    get().touchCard(id);

    if (found) {
      get().requestScrollToCard(id);
      pulseCard(set, id);
    } else {
      await get().openFocusModal(id);
    }
  },

  setEditingCardId(id) {
    set({ editingCardId: id });
    if (id) {
      get().touchCard(id);
    }
  },

  async openFocusModal(id) {
    const epoch = ++focusModalEpoch;
    const stateNow = get();
    const isTrash = stateNow.view.kind === "trash";
    const cachedCard = stateNow.cardsById[id];
    const pendingDraft = pendingDraftByNote.get(id);
    const cachedRecordings = stateNow.noteRecordingsByNoteId[id];

    // 命中前端卡片缓存时立即乐观秒开全屏视图，消除点击后的 IPC 空等与 JS 懒加载串行
    let openedOptimistically = false;
    if (cachedCard) {
      const optimisticTitle =
        pendingDraft?.title !== undefined && pendingDraft.title !== null
          ? pendingDraft.title
          : cachedCard.note.title;
      const optimisticTitleSource =
        pendingDraft?.title !== undefined && pendingDraft.title !== null
          ? (pendingDraft.title.trim() ? "user" : cachedCard.note.title_source)
          : cachedCard.note.title_source;
      const optimisticNote: Note = {
        meta: {
          ...cachedCard.note,
          title: optimisticTitle,
          title_source: optimisticTitleSource,
          recordings: cachedRecordings,
        },
        body: pendingDraft ? pendingDraft.body : cachedCard.body,
        path: "",
      };
      openedOptimistically = true;
      set({
        focusModalNoteId: id,
        focusModalNote: optimisticNote,
        focusModalDraft: null,
        focusModalSessionKey: id,
        editingCardId: null,
      });
      if (!isTrash) {
        get().touchCard(id);
      }
    }

    try {
      const note = isTrash
        ? await moteApi.getTrashedNote(id)
        : await moteApi.getNote(id);
      if (epoch !== focusModalEpoch) return;
      set((s) => {
        if (openedOptimistically && s.focusModalNoteId !== id) return s;
        const currentFocus = s.focusModalNote?.meta.id === id ? s.focusModalNote : null;
        const hasPendingSave = pendingDraftByNote.has(id) || saveChainByNote.has(id);
        const isStaleVersion =
          Boolean(currentFocus) && note.meta.version < currentFocus!.meta.version;

        // 若打开瞬间用户已开始编辑/触发保存，仅静默补全录音与路径，绝不回滚正文或版本号
        const nextFocusNote =
          currentFocus && (hasPendingSave || isStaleVersion)
            ? {
                ...currentFocus,
                path: note.path,
                meta: {
                  ...currentFocus.meta,
                  recordings: note.meta.recordings ?? currentFocus.meta.recordings,
                },
              }
            : note;

        return {
          focusModalNoteId: id,
          focusModalNote: nextFocusNote,
          focusModalDraft: null,
          focusModalSessionKey: id,
          editingCardId: null,
          noteRecordingsByNoteId: {
            ...s.noteRecordingsByNoteId,
            [id]: note.meta.recordings ?? [],
          },
        };
      });
      if (!openedOptimistically && !isTrash) {
        get().touchCard(id);
      }
    } catch (err) {
      if (epoch !== focusModalEpoch) return;
      if (!openedOptimistically) {
        get().showNotice(
          err instanceof Error ? err.message : translate("toast.openNoteFailed"),
        );
      }
    }
  },

  openFocusDraft() {
    const epoch = ++focusModalEpoch;
    const currentView = get().view;
    const initialTopics = currentView.kind === "topic" ? [currentView.topic] : [];
    const sessionId = `draft-${epoch}`;
    set({
      focusModalNoteId: null,
      focusModalNote: null,
      focusModalDraft: {
        sessionId,
        topics: initialTopics,
        topicsLocked: initialTopics.length > 0,
      },
      focusModalSessionKey: sessionId,
      editingCardId: null,
    });
  },

  updateFocusDraftMeta(patch) {
    set((s) => {
      if (!s.focusModalDraft) return s;
      return {
        focusModalDraft: {
          ...s.focusModalDraft,
          ...(patch.topics !== undefined ? { topics: patch.topics } : {}),
          ...(patch.topicsLocked !== undefined ? { topicsLocked: patch.topicsLocked } : {}),
        },
      };
    });
  },

  closeFocusModal() {
    focusModalEpoch += 1;
    set({
      focusModalNoteId: null,
      focusModalNote: null,
      focusModalDraft: null,
      focusModalSessionKey: null,
    });
  },

  toggleCardExpanded(id) {
    set((s) => ({
      expandedCardIds: {
        ...s.expandedCardIds,
        [id]: !s.expandedCardIds[id],
      },
    }));
  },

  async toggleCardRelated(id) {
    const isOpen = Boolean(get().openRelatedIds[id]);
    if (isOpen) {
      set((s) => ({
        openRelatedIds: { ...s.openRelatedIds, [id]: false },
      }));
      return;
    }
    set((s) => ({
      openRelatedIds: { ...s.openRelatedIds, [id]: true },
    }));
    try {
      const related = await moteApi.relatedNotes(id, 20);
      set((s) => ({
        relatedByNoteId: { ...s.relatedByNoteId, [id]: related },
      }));
    } catch {
      set((s) =>
        s.relatedByNoteId[id]
          ? s
          : {
              relatedByNoteId: {
                ...s.relatedByNoteId,
                [id]: { items: [], total: 0, has_more: false },
              },
            },
      );
    }
  },

  touchCard(id) {
    const existing = get().cardsById[id];
    if (existing) {
      const nowIso = new Date().toISOString();
      // 仅更新 cardsById[id]，不改动 streamOrderIds，零全流重绘
      set((s) => {
        const cur = s.cardsById[id];
        if (!cur) return s;
        return {
          cardsById: {
            ...s.cardsById,
            [id]: {
              ...cur,
              last_touched_at: nowIso,
              touch_count: cur.touch_count + 1,
              patina_level: 0,
            },
          },
        };
      });
    }
    void moteApi.touchNote(id).catch(() => {});
  },

  focusComposer() {
    set((s) => ({
      settingsOpen: false,
      editingCardId: null,
      composerFocusNonce: s.composerFocusNonce + 1,
    }));
    const el = document.getElementById("mote-stream-scroll");
    el?.scrollTo({ top: 0, behavior: "smooth" });
  },

  async saveCardContent(id, body, title) {
    // 按目标笔记本身是否在回收站判定，而非当前全局 view（防止刚编辑活跃卡就切回收站时卸载刷盘被吞）
    const existingCard = get().cardsById[id];
    const existingFocus =
      get().focusModalNote?.meta.id === id ? get().focusModalNote : null;
    if (existingFocus?.meta.deleted_at || existingCard?.note.deleted_at) {
      return;
    }

    const prevDraft = pendingDraftByNote.get(id);
    pendingDraftByNote.set(id, {
      body,
      title: title !== undefined ? title : prevDraft?.title,
    });

    const run = async () => {
      const draft = pendingDraftByNote.get(id);
      if (!draft) return;
      pendingDraftByNote.delete(id);

      const card = get().cardsById[id];
      const focusNote =
        get().focusModalNote?.meta.id === id ? get().focusModalNote : null;
      if (focusNote?.meta.deleted_at || card?.note.deleted_at) {
        return;
      }
      const expectedVersion =
        focusNote?.meta.version ?? card?.note.version ?? null;

      try {
        markSelfMutation();
        const updated = await moteApi.updateNoteContent({
          id,
          body: draft.body,
          title: draft.title ?? null,
          expectedVersion,
        });
        const summary = noteToSummary(updated.meta);

        // 归一化原地更新单卡，不重建 streamOrderIds 引用
        set((s) => {
          const prev = s.cardsById[id];
          return {
            cardsById: prev
              ? {
                  ...s.cardsById,
                  [id]: {
                    ...prev,
                    note: summary,
                    body: updated.body,
                    last_touched_at: updated.meta.updated_at,
                    patina_level: 0,
                  },
                }
              : s.cardsById,
            focusModalNote:
              s.focusModalNote?.meta.id === id ? updated : s.focusModalNote,
            recentNotes: upsertRecentList(s.recentNotes, summary),
          };
        });
      } catch (err) {
        const msg =
          err instanceof Error ? err.message : translate("toast.saveConflict");
        get().showNotice(msg);
        void get().refreshAll(true);
      }

      if (pendingDraftByNote.has(id)) {
        await run();
      }
    };

    const prev = saveChainByNote.get(id) ?? Promise.resolve();
    const next = prev.then(run, run);
    saveChainByNote.set(id, next);
    await next;
    if (saveChainByNote.get(id) === next) {
      saveChainByNote.delete(id);
    }
  },

  async updateCardMeta(id, patch) {
    try {
      markSelfMutation();
      const updated = await moteApi.organizeNote({
        id,
        title: patch.title ?? null,
        topics: patch.topics ?? null,
        tags: patch.tags ?? null,
        lockTopics: patch.lockTopics ?? null,
        forceOverrideLocked: patch.forceOverrideLocked ?? true,
      });
      const summary = noteToSummary(updated.meta);
      const currentView = get().view;
      const stillMatchesTopic =
        currentView.kind !== "topic" ||
        updated.meta.topics.includes(currentView.topic);

      set((s) => {
        const prev = s.cardsById[id];
        const nextRecent = upsertRecentList(s.recentNotes, summary);
        if (!prev) {
          return {
            focusModalNote:
              s.focusModalNote?.meta.id === id ? updated : s.focusModalNote,
            recentNotes: nextRecent,
          };
        }
        if (stillMatchesTopic) {
          return {
            cardsById: {
              ...s.cardsById,
              [id]: {
                ...prev,
                note: summary,
                last_touched_at: updated.meta.updated_at,
                patina_level: 0,
              },
            },
            focusModalNote:
              s.focusModalNote?.meta.id === id ? updated : s.focusModalNote,
            recentNotes: nextRecent,
          };
        }
        const nextById = { ...s.cardsById };
        delete nextById[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((x) => x !== id),
          focusModalNote:
            s.focusModalNote?.meta.id === id ? updated : s.focusModalNote,
          recentNotes: nextRecent,
        };
      });
      const taxonomy = await moteApi.listTaxonomy();
      set({ taxonomy });
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.updateTopicsFailed"),
      );
    }
  },

  startMergeFrom(sourceId) {
    if (get().activeRecording?.note_id === sourceId) {
      get().showNotice(translate("toast.mergeWhileRecording"));
      return;
    }
    set({ mergeSourceId: sourceId, editingCardId: null });
    get().showNotice(translate("toast.mergeSelectTarget"));
  },

  cancelMerge() {
    set({ mergeSourceId: null });
  },

  async mergeCards(targetId, sourceId) {
    if (targetId === sourceId) {
      set({ mergeSourceId: null });
      return;
    }
    const activeRec = get().activeRecording;
    if (activeRec && (activeRec.note_id === sourceId || activeRec.note_id === targetId)) {
      set({ mergeSourceId: null });
      get().showNotice(translate("toast.mergeInvolvingRecording"));
      return;
    }
    const sourceCard = get().cardsById[sourceId];
    const fromRect = captureCardRect(sourceId);
    const targetRect = captureCardRect(targetId);

    set((s) => ({
      mergeSourceId: null,
      mergingSourceIds: { ...s.mergingSourceIds, [sourceId]: true },
    }));
    const deliverMs = emitMergeMotion(fromRect, targetRect);
    markSelfMutation(deliverMs + 750);

    try {
      const [merged] = await Promise.all([
        moteApi.mergeNotes(targetId, sourceId),
        waitMs(deliverMs),
      ]);
      markSelfMutation(650);
      audioPlayer.stopIfNote(sourceId);
      const summary = noteToSummary(merged.meta);
      const mergedRecs = merged.meta.recordings ?? [];
      set((s) => {
        const nextMerging = { ...s.mergingSourceIds };
        delete nextMerging[sourceId];
        const nextRecMap = { ...s.noteRecordingsByNoteId };
        delete nextRecMap[sourceId];
        if (mergedRecs.length > 0) {
          nextRecMap[targetId] = mergedRecs;
        } else {
          delete nextRecMap[targetId];
        }
        const nextById = { ...s.cardsById };
        delete nextById[sourceId];
        if (nextById[targetId]) {
          nextById[targetId] = {
            ...nextById[targetId],
            note: summary,
            body: merged.body,
            last_touched_at: merged.meta.updated_at,
            patina_level: 0,
          };
        }
        return {
          mergingSourceIds: nextMerging,
          noteRecordingsByNoteId: nextRecMap,
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((id) => id !== sourceId),
          recentNotes: upsertRecentList(
            removeRecentList(s.recentNotes, [sourceId]),
            summary,
          ),
          focusModalNote:
            s.focusModalNote?.meta.id === targetId
              ? merged
              : s.focusModalNote?.meta.id === sourceId
                ? null
                : s.focusModalNote,
          focusModalNoteId:
            s.focusModalNoteId === sourceId ? null : s.focusModalNoteId,
          focusModalSessionKey:
            s.focusModalNoteId === sourceId ? null : s.focusModalSessionKey,
          trashCount: s.trashCount + 1,
          totalMatched: Math.max(0, s.totalMatched - 1),
        };
      });
      pulseCard(set, targetId);
      get().showNotice(
        translate("toast.mergedCard", {
          title: sourceCard?.note.title ?? translate("toast.oldCardFallback"),
        }),
      );
      void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
    } catch (err) {
      set((s) => {
        const nextMerging = { ...s.mergingSourceIds };
        delete nextMerging[sourceId];
        return { mergeSourceId: null, mergingSourceIds: nextMerging };
      });
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.mergeFailed"),
      );
    }
  },

  async splitCard(id, firstBody, secondBody) {
    if (get().activeRecording?.note_id === id) {
      get().showNotice(translate("card.splitWhileRecording"));
      return;
    }
    const sourceRect = captureCardRect(id);
    const cutMs = emitSplitMotion(sourceRect);
    markSelfMutation(cutMs + 750);

    try {
      const [[first, second]] = await Promise.all([
        moteApi.splitNote(id, firstBody, secondBody),
        waitMs(cutMs),
      ]);
      markSelfMutation(650);
      const firstSummary = noteToSummary(first.meta);
      const firstRecs = first.meta.recordings ?? [];
      const secondRecs = second.meta.recordings ?? [];
      const secondCard: StreamCard = {
        note: noteToSummary(second.meta),
        body: second.body,
        last_touched_at: second.meta.updated_at,
        touch_count: 0,
        patina_level: 0,
      };
      set((s) => {
        const nextRecMap = { ...s.noteRecordingsByNoteId };
        if (firstRecs.length > 0) {
          nextRecMap[id] = firstRecs;
        }
        if (secondRecs.length > 0) {
          nextRecMap[second.meta.id] = secondRecs;
        }
        const nextById = { ...s.cardsById, [second.meta.id]: secondCard };
        if (nextById[id]) {
          nextById[id] = {
            ...nextById[id],
            note: firstSummary,
            body: first.body,
            patina_level: 0,
          };
        }
        return {
          noteRecordingsByNoteId: nextRecMap,
          cardsById: nextById,
          streamOrderIds: [
            second.meta.id,
            ...s.streamOrderIds.filter((x) => x !== second.meta.id),
          ],
          recentNotes: upsertRecentList(
            upsertRecentList(s.recentNotes, firstSummary),
            secondCard.note,
          ),
          totalMatched: s.totalMatched + 1,
          newlyCreatedId: second.meta.id,
          focusModalNote:
            s.focusModalNote?.meta.id === id ? first : s.focusModalNote,
        };
      });
      setTimeout(() => {
        if (get().newlyCreatedId === second.meta.id) {
          set({ newlyCreatedId: null });
        }
      }, 650);
      pulseCard(set, second.meta.id);
      get().showNotice(
        secondRecs.length > 0
          ? translate("toast.splitWithAudio")
          : translate("toast.splitDone"),
      );
      void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.splitFailed"),
      );
    }
  },

  async triggerAiOrganize(noteId) {
    if (get().organizingNoteId) return;
    const focusNote =
      get().focusModalNote?.meta.id === noteId ? get().focusModalNote : null;
    const card = get().cardsById[noteId];
    const before = focusNote?.meta ?? card?.note;
    const currentBody = focusNote?.body ?? card?.body ?? "";
    if (before) {
      const hasUserTitle = Boolean(
        before.title_source === "user" && before.title.trim(),
      );
      const hasBody = Boolean(currentBody.trim());
      if (!hasUserTitle && !hasBody) {
        get().showNotice(translate("toast.organizeEmpty"));
        return;
      }
    }
    const prevTopics = before?.topics ?? [];
    set({ organizingNoteId: noteId });
    try {
      markSelfMutation();
      const updated = await moteApi.aiOrganizeNote(noteId);
      const summary = noteToSummary(updated.meta);
      set((s) => {
        const prev = s.cardsById[noteId];
        return {
          cardsById: prev
            ? {
                ...s.cardsById,
                [noteId]: { ...prev, note: summary, body: updated.body },
              }
            : s.cardsById,
          focusModalNote:
            s.focusModalNote?.meta.id === noteId ? updated : s.focusModalNote,
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });
      const taxonomy = await moteApi.listTaxonomy();
      set({ taxonomy });

      const nextTopics = updated.meta.topics;
      const topicsChanged = nextTopics.join("|") !== prevTopics.join("|");
      const titleChanged = Boolean(
        updated.meta.title.trim() && updated.meta.title !== (before?.title ?? ""),
      );
      const summaryChanged = Boolean(
        updated.meta.summary.trim() && updated.meta.summary !== (before?.summary ?? ""),
      );
      const hasLlm = Boolean(
        get().config?.llm_base_url?.trim() && get().config?.llm_model?.trim(),
      );

      if (topicsChanged && nextTopics.length > 0) {
        const suffix = titleChanged ? ` · ${updated.meta.title}` : "";
        get().showNotice(
          translate("toast.organizedInto", {
            topics: nextTopics.join(" / "),
            suffix,
          }),
        );
      } else if (updated.meta.topics_locked) {
        get().showNotice(
          titleChanged || summaryChanged
            ? translate("toast.organizedLockedSummary")
            : translate("toast.organizedLockedOnly"),
        );
      } else if (titleChanged || summaryChanged) {
        const streamLabel = nextTopics.length > 0 ? ` · ${nextTopics.join(" / ")}` : "";
        get().showNotice(
          translate("toast.organizedTitle", {
            title: updated.meta.title,
            stream: streamLabel,
          }),
        );
      } else if (nextTopics.length > 0) {
        get().showNotice(
          translate("toast.organizedKept", { topics: nextTopics.join(" / ") }),
        );
      } else if (!hasLlm) {
        get().showNotice(translate("toast.organizedUnmatched"));
      } else {
        get().showNotice(translate("toast.organizedDone"));
      }
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.organizeFailed"),
      );
    } finally {
      set({ organizingNoteId: null });
    }
  },

  async triggerRecluster(mappings = []) {
    if (get().reclustering) return;
    set({
      reclustering: true,
      reclusterProgress: { stage: "preparing", scanned: 0, updated: 0, total: 0 },
    });
    try {
      const report = await moteApi.reclusterTopics(mappings);
      await get().refreshAll(true);
      get().showNotice(
        translate("toast.reclusterDone", {
          scanned: report.scanned_notes,
          updated: report.updated_notes,
          skipped: report.skipped_locked_notes,
        }),
      );
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.reclusterFailed"),
      );
    } finally {
      set({ reclustering: false, reclusterProgress: null });
    }
  },

  async trashNoteById(id) {
    if (get().activeRecording?.note_id === id) {
      get().showNotice(translate("card.trashWhileRecording"));
      return;
    }
    const target =
      get().cardsById[id]?.note ??
      get().recentNotes.find((n) => n.id === id) ??
      null;
    const title = target?.title || translate("common.untitled");
    try {
      markSelfMutation();
      await moteApi.trashNote(id);
      audioPlayer.stopIfNote(id);
      set((s) => {
        const nextById = { ...s.cardsById };
        delete nextById[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((x) => x !== id),
          recentNotes: removeRecentList(s.recentNotes, [id]),
          trashCount: s.trashCount + 1,
          totalMatched: Math.max(0, s.totalMatched - 1),
          editingCardId: s.editingCardId === id ? null : s.editingCardId,
          focusModalNoteId: s.focusModalNoteId === id ? null : s.focusModalNoteId,
          focusModalNote: s.focusModalNote?.meta.id === id ? null : s.focusModalNote,
          focusModalSessionKey: s.focusModalNoteId === id ? null : s.focusModalSessionKey,
          generatingSummary:
            s.generatingSummary?.noteId === id ? null : s.generatingSummary,
          undoToast: { noteId: id, title },
        };
      });
      if (undoTimer) clearTimeout(undoTimer);
      undoTimer = setTimeout(() => {
        set({ undoToast: null });
      }, 4500);
      void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
      if (get().recentNotes.length < RECENT_DEFAULT_LIMIT && get().recentHasMore) {
        void get().refreshRecentNotes();
      }
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.trashFailed"),
      );
    }
  },

  async restoreNoteById(id) {
    try {
      markSelfMutation();
      const restored = await moteApi.restoreNote(id);
      const restoredSummary = noteToSummary(restored.meta);
      set((s) => {
        const nextById = { ...s.cardsById };
        delete nextById[id];
        const nextSelected = { ...s.selectedTrashIds };
        const wasSelected = Boolean(nextSelected[id]);
        delete nextSelected[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((x) => x !== id),
          recentNotes: upsertRecentList(s.recentNotes, restoredSummary),
          trashCount: Math.max(0, s.trashCount - 1),
          selectedTrashIds: nextSelected,
          selectedTrashCount: wasSelected
            ? Math.max(0, s.selectedTrashCount - 1)
            : s.selectedTrashCount,
          focusModalNoteId: s.focusModalNoteId === id ? null : s.focusModalNoteId,
          focusModalNote: s.focusModalNote?.meta.id === id ? null : s.focusModalNote,
          focusModalSessionKey: s.focusModalNoteId === id ? null : s.focusModalSessionKey,
        };
      });
      void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
      get().showNotice(translate("toast.restored"));
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.restoreFailed"),
      );
    }
  },

  async purgeNoteById(id) {
    if (get().activeRecording?.note_id === id) {
      get().showNotice(translate("card.trashWhileRecording"));
      return;
    }
    try {
      markSelfMutation();
      await moteApi.purgeNote(id);
      audioPlayer.stopIfNote(id);
      set((s) => {
        const nextById = { ...s.cardsById };
        delete nextById[id];
        const nextSelected = { ...s.selectedTrashIds };
        const wasSelected = Boolean(nextSelected[id]);
        delete nextSelected[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((x) => x !== id),
          recentNotes: removeRecentList(s.recentNotes, [id]),
          trashCount: Math.max(0, s.trashCount - 1),
          selectedTrashIds: nextSelected,
          selectedTrashCount: wasSelected
            ? Math.max(0, s.selectedTrashCount - 1)
            : s.selectedTrashCount,
          focusModalNoteId: s.focusModalNoteId === id ? null : s.focusModalNoteId,
          focusModalNote: s.focusModalNote?.meta.id === id ? null : s.focusModalNote,
          focusModalSessionKey: s.focusModalNoteId === id ? null : s.focusModalSessionKey,
          generatingSummary:
            s.generatingSummary?.noteId === id ? null : s.generatingSummary,
        };
      });
      get().showNotice(translate("toast.purged"));
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.purgeFailed"),
      );
    }
  },

  enterTrashSelectMode() {
    set({ trashSelectMode: true });
  },

  exitTrashSelectMode() {
    set({
      trashSelectMode: false,
      selectedTrashIds: {},
      selectedTrashCount: 0,
      lastSelectedTrashId: null,
    });
  },

  toggleTrashSelection(id, shiftKey = false) {
    set((s) => {
      const next: Record<string, true> = { ...s.selectedTrashIds };
      if (shiftKey && s.lastSelectedTrashId && s.lastSelectedTrashId !== id) {
        const order = s.streamOrderIds;
        const startIdx = order.indexOf(s.lastSelectedTrashId);
        const endIdx = order.indexOf(id);
        if (startIdx >= 0 && endIdx >= 0) {
          const [lo, hi] = startIdx < endIdx ? [startIdx, endIdx] : [endIdx, startIdx];
          for (let i = lo; i <= hi; i += 1) {
            next[order[i]] = true;
          }
          return {
            trashSelectMode: true,
            selectedTrashIds: next,
            selectedTrashCount: Object.keys(next).length,
            lastSelectedTrashId: id,
          };
        }
      }
      if (next[id]) {
        delete next[id];
      } else {
        next[id] = true;
      }
      return {
        trashSelectMode: true,
        selectedTrashIds: next,
        selectedTrashCount: Object.keys(next).length,
        lastSelectedTrashId: id,
      };
    });
  },

  toggleSelectAllTrash() {
    set((s) => {
      const visibleIds = s.streamOrderIds;
      if (visibleIds.length === 0) {
        return {
          trashSelectMode: false,
          selectedTrashIds: {},
          selectedTrashCount: 0,
          lastSelectedTrashId: null,
        };
      }
      const allSelected = visibleIds.every((id) => Boolean(s.selectedTrashIds[id]));
      if (allSelected) {
        return {
          trashSelectMode: true,
          selectedTrashIds: {},
          selectedTrashCount: 0,
          lastSelectedTrashId: null,
        };
      }
      const next: Record<string, true> = {};
      for (const id of visibleIds) {
        next[id] = true;
      }
      return {
        trashSelectMode: true,
        selectedTrashIds: next,
        selectedTrashCount: visibleIds.length,
        lastSelectedTrashId: visibleIds[visibleIds.length - 1],
      };
    });
  },

  async restoreSelectedTrash() {
    const ids = Object.keys(get().selectedTrashIds);
    if (ids.length === 0) return;
    try {
      markSelfMutation();
      const count = await moteApi.restoreNotesBatch(ids);
      const idSet = new Set(ids);
      set((s) => {
        const nextById = { ...s.cardsById };
        for (const id of ids) delete nextById[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((id) => !idSet.has(id)),
          trashCount: Math.max(0, s.trashCount - count),
          trashSelectMode: false,
          selectedTrashIds: {},
          selectedTrashCount: 0,
          lastSelectedTrashId: null,
          focusModalNoteId:
            s.focusModalNoteId && idSet.has(s.focusModalNoteId) ? null : s.focusModalNoteId,
          focusModalNote:
            s.focusModalNote && idSet.has(s.focusModalNote.meta.id)
              ? null
              : s.focusModalNote,
          focusModalSessionKey:
            s.focusModalNoteId && idSet.has(s.focusModalNoteId)
              ? null
              : s.focusModalSessionKey,
        };
      });
      void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
      void get().refreshRecentNotes();
      get().showNotice(translate("toast.restoredBatch", { count }));
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.restoreFailed"),
      );
    }
  },

  async purgeSelectedTrash() {
    const ids = Object.keys(get().selectedTrashIds);
    if (ids.length === 0) return;
    const activeRecId = get().activeRecording?.note_id;
    if (activeRecId && get().selectedTrashIds[activeRecId]) {
      get().showNotice(translate("card.trashWhileRecording"));
      return;
    }
    try {
      markSelfMutation();
      const count = await moteApi.purgeNotesBatch(ids);
      const idSet = new Set(ids);
      for (const id of ids) {
        audioPlayer.stopIfNote(id);
      }
      set((s) => {
        const nextById = { ...s.cardsById };
        for (const id of ids) delete nextById[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((id) => !idSet.has(id)),
          recentNotes: removeRecentList(s.recentNotes, ids),
          trashCount: Math.max(0, s.trashCount - count),
          trashSelectMode: false,
          selectedTrashIds: {},
          selectedTrashCount: 0,
          lastSelectedTrashId: null,
          focusModalNoteId:
            s.focusModalNoteId && idSet.has(s.focusModalNoteId) ? null : s.focusModalNoteId,
          focusModalNote:
            s.focusModalNote && idSet.has(s.focusModalNote.meta.id)
              ? null
              : s.focusModalNote,
          focusModalSessionKey:
            s.focusModalNoteId && idSet.has(s.focusModalNoteId)
              ? null
              : s.focusModalSessionKey,
          generatingSummary:
            s.generatingSummary && idSet.has(s.generatingSummary.noteId)
              ? null
              : s.generatingSummary,
        };
      });
      get().showNotice(translate("toast.purgedBatch", { count }));
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.purgeFailed"),
      );
    }
  },

  async emptyTrashAll() {
    try {
      markSelfMutation();
      const count = await moteApi.emptyTrash();
      set({
        cardsById: {},
        streamOrderIds: [],
        hasMore: false,
        nextCursorCreatedAt: null,
        nextCursorId: null,
        hasNewer: false,
        prevCursorCreatedAt: null,
        prevCursorId: null,
        anchoredMode: false,
        totalMatched: 0,
        timelineMonths: [],
        trashCount: 0,
        trashSelectMode: false,
        selectedTrashIds: {},
        selectedTrashCount: 0,
        lastSelectedTrashId: null,
        focusModalNoteId: null,
        focusModalNote: null,
        focusModalDraft: null,
        focusModalSessionKey: null,
      });
      get().showNotice(
        count > 0 ? translate("toast.emptiedTrash", { count }) : translate("toast.trashAlreadyEmpty"),
      );
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.purgeFailed"),
      );
    }
  },

  async undoLastTrash() {
    const toast = get().undoToast;
    if (!toast) return;
    if (undoTimer) {
      clearTimeout(undoTimer);
      undoTimer = null;
    }
    set({ undoToast: null });
    try {
      markSelfMutation();
      await moteApi.restoreNote(toast.noteId);
      await get().refreshAll(true);
      pulseCard(set, toast.noteId);
      get().showNotice(translate("toast.undoneTrash", { title: toast.title }));
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.restoreFailed"),
      );
    }
  },

  setQuickSearchOpen(open) {
    set({ quickSearchOpen: open });
  },

  openSettings(tab = "general") {
    set({ settingsOpen: true, settingsInitialTab: tab });
  },

  setSettingsTab(tab) {
    set({ settingsOpen: true, settingsInitialTab: tab });
  },

  closeSettings() {
    set({ settingsOpen: false });
  },

  async saveConfig(next) {
    const prev = get().config;
    const saved = await moteApi.saveConfig(next);
    applyThemeToDocument(saved.theme);
    set({ config: saved });

    const needRefreshStream =
      !prev ||
      prev.vault_path !== saved.vault_path ||
      prev.active_topic_days !== saved.active_topic_days ||
      prev.embedding_preset !== saved.embedding_preset ||
      prev.embedding_base_url !== saved.embedding_base_url ||
      prev.embedding_api_key !== saved.embedding_api_key ||
      prev.embedding_api_model !== saved.embedding_api_model;

    const needRefreshAsr =
      !prev ||
      prev.asr_preset !== saved.asr_preset ||
      prev.hf_endpoint !== saved.hf_endpoint ||
      prev.asr_api_base_url !== saved.asr_api_base_url ||
      prev.asr_api_key !== saved.asr_api_key ||
      prev.asr_api_model !== saved.asr_api_model;

    const jobs: Array<Promise<unknown>> = [];
    if (needRefreshStream) jobs.push(get().refreshAll(true));
    if (needRefreshAsr) jobs.push(get().refreshAsrPresetsSnapshot());
    if (jobs.length > 0) {
      await Promise.all(jobs);
    }
  },

  async patchConfig(patch) {
    const run = configSaveChain
      .catch(() => {})
      .then(async () => {
        const current = get().config;
        if (!current) {
          throw new Error("Config not initialized");
        }
        const merged: GlobalConfig = { ...current, ...patch };
        if (patch.theme !== undefined) {
          applyThemeToDocument(patch.theme);
        }
        await get().saveConfig(merged);
        return get().config ?? merged;
      });
    configSaveChain = run.catch(() => {});
    return run;
  },

  async setThemePreference(theme) {
    const current = get().config;
    if (!current) {
      applyThemeToDocument(theme);
      return;
    }
    const next: GlobalConfig = { ...current, theme };
    applyThemeToDocument(theme);
    set({ config: next });
    try {
      const saved = await moteApi.saveConfig(next);
      set({ config: saved });
    } catch {
      // 忽略
    }
  },

  showNotice(message) {
    const id = ++noticeSeq;
    set({ noticeToast: { id, message } });
    if (noticeTimer) clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => {
      if (get().noticeToast?.id === id) {
        set({ noticeToast: null });
      }
    }, 3200);
  },

  async refreshAsrModelStatus() {
    try {
      const status = await moteApi.getAsrModelStatus();
      set((s) => ({
        asrModelStatus: status,
        activeRecording: s.activeRecording
          ? {
              ...s.activeRecording,
              model_ready: s.asrPresetsSnapshot
                ? isAsrSnapshotReadyForActive(s.asrPresetsSnapshot, s.config)
                : status.downloaded,
            }
          : null,
      }));
    } catch {
      // 静默忽略
    }
  },

  async refreshAsrPresetsSnapshot() {
    try {
      const snapshot = await moteApi.getAsrPresetsSnapshot();
      set((s) => ({
        asrPresetsSnapshot: snapshot,
        activeRecording: s.activeRecording
          ? {
              ...s.activeRecording,
              model_ready: isAsrSnapshotReadyForActive(snapshot, s.config),
            }
          : null,
      }));
      return snapshot;
    } catch {
      return null;
    }
  },

  async downloadAsrModel() {
    await get().downloadAsrPreset("sense-voice-small-int8", { force: false });
  },

  async deleteAsrModel() {
    await get().deleteAsrPreset("sense-voice-small-int8");
  },

  async downloadAsrPreset(preset, opts) {
    if (get().asrDownloading) return null;
    const presetMeta = get().asrPresetsSnapshot?.presets.find(
      (p) => p.preset === preset,
    );
    const estBytes =
      (presetMeta?.approx_size_mb ?? (preset === "fun-asr-nano-2512-int8" ? 1020 : 230)) *
      1024 *
      1024;
    set({
      asrDownloading: true,
      asrDownloadingPreset: preset,
      asrDownloadProgress: {
        preset,
        stage: "downloading",
        file_name: translate("settings.ai.connectingRepo"),
        file_index: 0,
        total_files: Math.max(1, presetMeta?.files.length ?? 3),
        downloaded_bytes: 0,
        total_bytes: estBytes,
        percent: 2,
        message: translate("settings.ai.connectingSource"),
      },
    });
    try {
      const res = await moteApi.downloadAsrPreset({
        preset,
        force: opts?.force ?? false,
      });
      set((s) => ({
        asrPresetsSnapshot: res.snapshot,
        asrDownloading: false,
        asrDownloadingPreset: null,
        asrDownloadProgress: null,
        asrSmokeTestByPreset: {
          ...s.asrSmokeTestByPreset,
          [preset]: res.smoke_test,
        },
        activeRecording: s.activeRecording
          ? {
              ...s.activeRecording,
              model_ready: isAsrSnapshotReadyForActive(res.snapshot, s.config),
            }
          : null,
      }));
      void get().refreshAsrModelStatus();
      if (res.smoke_test.ok) {
        get().showNotice(
          translate("toast.asrModelReady", {
            load: res.smoke_test.load_ms,
            rtf: res.smoke_test.rtf.toFixed(3),
          }),
        );
      } else {
        get().showNotice(
          translate("toast.asrModelSmokeWarn", {
            msg: res.smoke_test.message || translate("toast.asrFallbackHint"),
          }),
        );
      }
      return res;
    } catch (err) {
      set({
        asrDownloading: false,
        asrDownloadingPreset: null,
        asrDownloadProgress: null,
      });
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : translate("toast.asrDownloadFailed");
      get().showNotice(msg);
      return null;
    }
  },

  async deleteAsrPreset(preset) {
    if (get().asrDownloading) return null;
    try {
      const snapshot = await moteApi.deleteAsrPreset(preset);
      set((s) => {
        const nextSmoke = { ...s.asrSmokeTestByPreset };
        delete nextSmoke[preset];
        return {
          asrPresetsSnapshot: snapshot,
          asrSmokeTestByPreset: nextSmoke,
          activeRecording: s.activeRecording
            ? {
                ...s.activeRecording,
                model_ready: isAsrSnapshotReadyForActive(snapshot, s.config),
              }
            : null,
        };
      });
      void get().refreshAsrModelStatus();
      get().showNotice(translate("toast.asrCacheCleared"));
      return snapshot;
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
      return null;
    }
  },

  async smokeTestAsrPreset(preset) {
    try {
      const res = await moteApi.smokeTestAsrPreset(preset);
      set((s) => ({
        asrSmokeTestByPreset: {
          ...s.asrSmokeTestByPreset,
          [preset]: res,
        },
      }));
      if (res.ok) {
        get().showNotice(
          translate("toast.asrSmokePass", {
            load: res.load_ms,
            infer: res.infer_ms,
            rtf: res.rtf.toFixed(3),
          }),
        );
      } else {
        get().showNotice(
          translate("toast.asrSmokeFail", {
            msg: res.message || translate("toast.checkLocalCache"),
          }),
        );
      }
      return res;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      const failed: AsrSmokeTestResult = {
        ok: false,
        preset,
        load_ms: 0,
        infer_ms: 0,
        rtf: 0,
        sample_text: "",
        message: msg,
      };
      set((s) => ({
        asrSmokeTestByPreset: {
          ...s.asrSmokeTestByPreset,
          [preset]: failed,
        },
      }));
      get().showNotice(translate("toast.asrSmokeErr", { msg }));
      return failed;
    }
  },

  async retranscribeRecording({ noteId, recordingId, presetOverride }) {
    const key = `${noteId}:${recordingId}`;
    if (get().retranscribingByRecording[key]) {
      get().showNotice(translate("toast.retranscribeBusy"));
      return null;
    }
    const targetPreset =
      presetOverride ?? get().config?.asr_preset ?? "sense-voice-small-int8";
    set((s) => ({
      retranscribingByRecording: {
        ...s.retranscribingByRecording,
        [key]: targetPreset,
      },
    }));
    try {
      markSelfMutation(1500);
      const res = await moteApi.retranscribeNoteRecording({
        noteId,
        recordingId,
        presetOverride: presetOverride ?? null,
      });
      set((s) => {
        const next = { ...s.retranscribingByRecording };
        delete next[key];
        return { retranscribingByRecording: next };
      });
      get().showNotice(translate("voice.retranscribedDone"));
      return res;
    } catch (err) {
      set((s) => {
        const next = { ...s.retranscribingByRecording };
        delete next[key];
        return { retranscribingByRecording: next };
      });
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : translate("toast.retranscribeFailed");
      get().showNotice(msg);
      return null;
    }
  },

  async refreshTemplates() {
    try {
      const templates = await moteApi.listMeetingTemplates();
      set({ templates });
    } catch {
      // 忽略
    }
  },

  async saveMeetingTemplate(input) {
    const saved = await moteApi.saveMeetingTemplate(input);
    await get().refreshTemplates();
    get().showNotice(translate("toast.templateSaved", { name: saved.name }));
    return saved;
  },

  async deleteMeetingTemplate(id) {
    const remaining = await moteApi.deleteMeetingTemplate(id);
    set({ templates: remaining });
    get().showNotice(translate("toast.templateDeleted"));
  },

  async resetBuiltinTemplate(id) {
    const reset = await moteApi.resetBuiltinTemplate(id);
    await get().refreshTemplates();
    get().showNotice(translate("toast.templateReset", { name: reset.name }));
    return reset;
  },

  async loadNoteRecordings(noteId, force = false) {
    if (!force && get().noteRecordingsByNoteId[noteId]) {
      return get().noteRecordingsByNoteId[noteId];
    }
    const existingPromise = noteRecordingsInFlight.get(noteId);
    if (existingPromise) return existingPromise;

    const promise = moteApi
      .getNote(noteId)
      .then((note) => {
        const recs = note.meta.recordings ?? [];
        set((s) => ({
          noteRecordingsByNoteId: {
            ...s.noteRecordingsByNoteId,
            [noteId]: recs,
          },
        }));
        return recs;
      })
      .catch(() => [] as RecordingMeta[])
      .finally(() => {
        noteRecordingsInFlight.delete(noteId);
      });
    noteRecordingsInFlight.set(noteId, promise);
    return promise;
  },

  async startRecordingForNote(noteId, opts) {
    const active = get().activeRecording;
    if (active) {
      if (active.note_id === noteId) {
        if (active.status === "paused") {
          await get().resumeRecording();
        }
        return true;
      }
      get().showNotice(translate("toast.anotherCardRecording"));
      return false;
    }

    const captureMic = opts?.captureMic ?? true;
    const captureSystem = opts?.captureSystem ?? true;

    try {
      const perm = await moteApi.checkAudioPermissions().catch(() => null);
      if (perm) {
        set({ audioPermissions: perm });
        if (captureMic && perm.mic_status === "denied") {
          get().showNotice(translate("toast.micPermissionDenied"));
          return false;
        }
      }
      audioPlayer.pause();
      const nextState = await moteApi.startCardRecording({
        noteId,
        captureMic,
        captureSystem: captureSystem && (perm ? perm.system_audio_supported : true),
      });
      set({
        activeRecording: nextState,
        liveSegments: [],
        recordingLevels: {
          mic_level: 0,
          system_level: 0,
          elapsed_secs: nextState.elapsed_secs ?? 0,
        },
      });
      if (nextState.capture_mic && nextState.capture_system) {
        get().showNotice(translate("toast.dualRecordingStarted"));
      } else {
        get().showNotice(translate("toast.recordingStarted"));
      }
      return true;
    } catch (err) {
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : translate("toast.startRecordingFailed");
      get().showNotice(msg);
      return false;
    }
  },

  async createAndStartRecording(opts) {
    const active = get().activeRecording;
    if (active) {
      get().showNotice(translate("toast.jumpedToActiveRecording"));
      await get().selectNote(active.note_id, false);
      return null;
    }
    const now = new Date();
    const pad = (n: number) => String(n).padStart(2, "0");
    const defaultTitle = `${translate("toast.meetingTitlePrefix")} ${now.getMonth() + 1}/${now.getDate()} ${pad(now.getHours())}:${pad(now.getMinutes())}`;
    const created = await get().createNewNote(opts?.initialBody ?? "", {
      openFocus: opts?.openFocus ?? false,
      title: opts?.initialBody?.trim() ? null : defaultTitle,
    });
    await get().startRecordingForNote(created.meta.id, {
      captureMic: true,
      captureSystem: true,
    });
    return created;
  },

  async pauseRecording() {
    try {
      const next = await moteApi.pauseCardRecording();
      set({ activeRecording: next });
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
    }
  },

  async resumeRecording() {
    try {
      const next = await moteApi.resumeCardRecording();
      set({ activeRecording: next });
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
    }
  },

  async stopRecording() {
    const cur = get().activeRecording;
    if (!cur) return;
    set({ activeRecording: { ...cur, status: "stopping" } });
    try {
      markSelfMutation(1200);
      const res = await moteApi.stopCardRecording();
      const summary = noteToSummary(res.note.meta);
      const recs = res.note.meta.recordings ?? [res.recording];
      const targetId = res.note.meta.id;
      set((s) => {
        const prev = s.cardsById[targetId];
        return {
          activeRecording: null,
          recordingLevels: { mic_level: 0, system_level: 0, elapsed_secs: 0 },
          liveSegments: [],
          noteRecordingsByNoteId: {
            ...s.noteRecordingsByNoteId,
            [targetId]: recs,
          },
          cardsById: prev
            ? {
                ...s.cardsById,
                [targetId]: {
                  ...prev,
                  note: summary,
                  body: res.note.body,
                  last_touched_at: res.note.meta.updated_at,
                  patina_level: 0,
                },
              }
            : s.cardsById,
          focusModalNote:
            s.focusModalNote?.meta.id === targetId ? res.note : s.focusModalNote,
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });
      get().showNotice(
        res.segments.length > 0
          ? translate("toast.recordingSavedWithSegs", { count: res.segments.length })
          : translate("toast.recordingSaved"),
      );
    } catch (err) {
      set({ activeRecording: null });
      get().showNotice(err instanceof Error ? err.message : String(err));
    }
  },

  async deleteRecording(noteId, recordingId) {
    try {
      markSelfMutation(900);
      const updated = await moteApi.deleteNoteRecording({ noteId, recordingId });
      audioPlayer.stopIfMatching(noteId, recordingId);
      const summary = noteToSummary(updated.meta);
      const recs = updated.meta.recordings ?? [];
      set((s) => {
        const prev = s.cardsById[noteId];
        return {
          noteRecordingsByNoteId: {
            ...s.noteRecordingsByNoteId,
            [noteId]: recs,
          },
          cardsById: prev
            ? {
                ...s.cardsById,
                [noteId]: { ...prev, note: summary, body: updated.body },
              }
            : s.cardsById,
          focusModalNote:
            s.focusModalNote?.meta.id === noteId ? updated : s.focusModalNote,
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });
      get().showNotice(translate("toast.recordingDeleted"));
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
    }
  },

  async generateSummary({ noteId, recordingId, templateId, applyMode }) {
    if (get().generatingSummary) {
      get().showNotice(translate("toast.summaryBusy"));
      return null;
    }
    set({
      generatingSummary: {
        noteId,
        recordingId,
        templateId,
        preview: "",
      },
    });
    try {
      markSelfMutation(1500);
      const updated = await moteApi.generateMeetingSummary({
        noteId,
        recordingId,
        templateId,
        applyMode: applyMode ?? "replace-summary-block",
      });
      const summary = noteToSummary(updated.meta);
      const recs = updated.meta.recordings ?? [];
      set((s) => {
        const prev = s.cardsById[noteId];
        return {
          generatingSummary: null,
          noteRecordingsByNoteId: {
            ...s.noteRecordingsByNoteId,
            [noteId]: recs,
          },
          cardsById: prev
            ? {
                ...s.cardsById,
                [noteId]: {
                  ...prev,
                  note: summary,
                  body: updated.body,
                  last_touched_at: updated.meta.updated_at,
                  patina_level: 0,
                },
              }
            : s.cardsById,
          focusModalNote:
            s.focusModalNote?.meta.id === noteId ? updated : s.focusModalNote,
          focusBodySyncNonce:
            s.focusModalNote?.meta.id === noteId
              ? s.focusBodySyncNonce + 1
              : s.focusBodySyncNonce,
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });
      const tplName =
        get().templates.find((t) => t.id === templateId)?.name ??
        translate("voice.meetingSummaryFallback");
      get().showNotice(translate("toast.summaryDone", { name: tplName }));
      return updated;
    } catch (err) {
      set({ generatingSummary: null });
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : translate("toast.summaryFailed");
      get().showNotice(msg);
      return null;
    }
  },

  seekCardAudio(noteId, seconds) {
    set((s) => ({
      audioSeekTarget: {
        noteId,
        seconds: Math.max(0, seconds),
        nonce: (s.audioSeekTarget?.nonce ?? 0) + 1,
      },
    }));
  },

  async refreshAppInfo() {
    try {
      const [info, state] = await Promise.all([
        moteApi.getAppInfo(),
        moteApi.getUpdateState(),
      ]);
      set({ appInfo: info, updateState: state });
    } catch {
      // 忽略版本信息读取异常
    }
  },

  async checkForUpdates(manual = true) {
    try {
      const next = await moteApi.checkForUpdates(manual);
      set({ updateState: next });
      return next;
    } catch (err) {
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : translate("settings.about.checkFailedFallback");
      if (manual) {
        get().showNotice(msg);
      }
      return null;
    }
  },

  async downloadUpdate() {
    try {
      const next = await moteApi.downloadUpdate();
      set({ updateState: next });
      return next;
    } catch (err) {
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : translate("settings.about.downloadFailedFallback");
      get().showNotice(msg);
      return null;
    }
  },

  async installUpdateAndRestart() {
    if (get().activeRecording) {
      get().showNotice(translate("settings.about.recordingBlocksInstall"));
      return false;
    }
    try {
      await moteApi.installUpdateAndRestart();
      return true;
    } catch (err) {
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : translate("settings.about.installFailedFallback");
      get().showNotice(msg);
      return false;
    }
  },

  async ignoreAvailableUpdate(version: string) {
    const clean = version.trim();
    if (!clean) return;
    try {
      await get().patchConfig({ ignored_update_version: clean });
      get().showNotice(translate("settings.about.ignoredNotice", { version: clean }));
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      get().showNotice(msg);
    }
  },

  async openReleasePage(url?: string | null) {
    try {
      await moteApi.openReleasePage(url ?? get().appInfo?.releases_url ?? null);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      get().showNotice(msg);
    }
  },
}));
