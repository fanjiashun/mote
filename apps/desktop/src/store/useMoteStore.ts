import { create } from "zustand";
import { moteApi, subscribeEvent } from "@/lib/moteApi";
import { audioPlayer } from "@/lib/audioPlayer";
import { hasRemoteAsrConfig } from "@/lib/asrProviders";
import { composeNoteBody, parseNoteSections } from "@/lib/noteSections";
import { translate } from "@/i18n";
import {
  captureCardRect,
  emitMergeMotion,
  emitSplitMotion,
} from "@/components/stream/CardMotionOverlay";
import type {
  ActiveRecordingState,
  AppInfoDto,
  ApplyAuditNoteChange,
  AsrDownloadAndCheckResult,
  AsrDownloadProgress,
  AsrModelStatus,
  AsrPreset,
  AsrPresetsSnapshot,
  AsrSmokeTestResult,
  AudioPermissionStatus,
  ClassificationAuditProgress,
  ClassificationAuditReport,
  GlobalConfig,
  ImportRecordingResult,
  LearnedPreference,
  LearnedPreferencesUpdatedEvent,
  RevisionSource,
  MeetingSummaryDeltaEvent,
  MeetingTemplate,
  Note,
  NoteKind,
  NoteSummary,
  RecordingErrorEvent,
  RecordingLevelEvent,
  RecordingMeta,
  RecordingSegmentEvent,
  RetranscribeProgressEvent,
  RelatedNotesResult,
  SaveTemplateInput,
  SaveWritingStyleInput,
  SidebarView,
  StreamCard,
  StreamDensity,
  StreamLens,
  StreamMergeProposal,
  StreamQueryParams,
  SummaryApplyMode,
  TaxonomyOverview,
  ThemePreference,
  TimelineMonth,
  TranscriptResponse,
  TranscriptSegment,
  UpdateStateDto,
  WritingStyle,
  WritingStyleItem,
} from "@/types/mote";
import {
  getViewTopics,
  makeTopicView,
  normalizeTopicList,
} from "@/types/mote";
import type { StreamExplorerData } from "@/types/explorer";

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

export interface RetranscribeProgressState {
  preset: AsrPreset;
  processedMs: number;
  totalMs: number;
  percent: number;
  totalSegments: number;
  liveSegments: TranscriptSegment[];
  cancelling: boolean;
}

export interface AudioSeekTarget {
  noteId: string;
  seconds: number;
  nonce: number;
}

export interface FocusBodySyncEvent {
  noteId: string;
  nonce: number;
  source: "summary" | "restore";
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
  noteKind: null,
};

function hasLlmConfigured(cfg: GlobalConfig | null | undefined): boolean {
  return Boolean(cfg?.llm_base_url?.trim() && cfg?.llm_model?.trim());
}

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
    note_kind: meta.note_kind,
    recording_count: meta.recordings?.length ?? 0,
  };
}

function buildStreamParams(
  view: SidebarView,
  lens: StreamLens,
  extra?: Partial<StreamQueryParams>,
): StreamQueryParams {
  const viewTopics = getViewTopics(view);
  return {
    topic: viewTopics.length === 1 ? viewTopics[0] : null,
    topics: viewTopics.length > 0 ? viewTopics : null,
    inTrash: view.kind === "trash",
    query: lens.query.trim() || null,
    hasTodo: lens.hasTodo ? true : null,
    hasImage: lens.hasImage ? true : null,
    hasCode: lens.hasCode ? true : null,
    hasLink: lens.hasLink ? true : null,
    noteKind: lens.noteKind ?? null,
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
      lens.uncategorizedOnly ||
      lens.noteKind !== null,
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
    const viewTopics = getViewTopics(view);
    if (
      viewTopics.length > 0 &&
      !viewTopics.every((tp) => card.note.topics.includes(tp))
    ) {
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
  if (lens.noteKind) {
    const effectiveKind: NoteKind =
      card.note.note_kind ?? (card.note.has_audio ? "meeting" : "note");
    if (effectiveKind !== lens.noteKind) return false;
  }
  return true;
}

function compareStreamCardsDesc(a: StreamCard, b: StreamCard): number {
  const cmp = b.note.created_at.localeCompare(a.note.created_at);
  return cmp !== 0 ? cmp : b.note.id.localeCompare(a.note.id);
}

/**
 * 利用 streamOrderIds 已按倒序排列的特性二分查找并原位插入单条卡片；
 * 若检测到缺失元数据或两端失序，则安全回退全量排序兜底。
 */
function insertCardIdSorted(
  orderIds: string[],
  cardsById: Record<string, StreamCard>,
  newId: string,
): void {
  const fallbackSort = () => {
    orderIds.push(newId);
    orderIds.sort((aId, bId) => {
      const ca = cardsById[aId];
      const cb = cardsById[bId];
      if (!ca && !cb) return 0;
      if (!ca) return 1;
      if (!cb) return -1;
      return compareStreamCardsDesc(ca, cb);
    });
  };

  const newCard = cardsById[newId];
  if (!newCard) {
    orderIds.push(newId);
    return;
  }

  if (orderIds.length >= 2) {
    const first = cardsById[orderIds[0]];
    const last = cardsById[orderIds[orderIds.length - 1]];
    if (!first || !last || compareStreamCardsDesc(first, last) > 0) {
      fallbackSort();
      return;
    }
  }

  let lo = 0;
  let hi = orderIds.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    const midCard = cardsById[orderIds[mid]];
    if (!midCard) {
      fallbackSort();
      return;
    }
    if (compareStreamCardsDesc(newCard, midCard) < 0) {
      hi = mid;
    } else {
      lo = mid + 1;
    }
  }
  orderIds.splice(lo, 0, newId);
}

const MAX_RELATED_CACHE = 200;
const MAX_RECORDINGS_CACHE = 300;
const MAX_AUTO_ORGANIZED_SNAP_CACHE = 500;
const MAX_EXPANDED_CARDS_CACHE = 300;
const MAX_OPEN_RELATED_CACHE = 200;

function upsertLruRecord<V>(
  record: Record<string, V>,
  key: string,
  value: V,
  maxSize: number,
): Record<string, V> {
  const next: Record<string, V> = { ...record };
  if (key in next) {
    delete next[key];
  }
  next[key] = value;
  const keys = Object.keys(next);
  if (keys.length > maxSize) {
    const overflow = keys.length - maxSize;
    for (let i = 0; i < overflow; i++) {
      delete next[keys[i]];
    }
  }
  return next;
}

function trimLruRecord<V>(
  record: Record<string, V>,
  maxSize: number,
): Record<string, V> {
  const keys = Object.keys(record);
  if (keys.length <= maxSize) return record;
  const next: Record<string, V> = { ...record };
  const overflow = keys.length - maxSize;
  for (let i = 0; i < overflow; i++) {
    delete next[keys[i]];
  }
  return next;
}

function pruneRecordKeys<V>(
  record: Record<string, V>,
  idsToRemove: Iterable<string>,
): Record<string, V> {
  let next: Record<string, V> | null = null;
  for (const id of idsToRemove) {
    if (id in record) {
      if (!next) next = { ...record };
      delete next[id];
    }
  }
  return next ?? record;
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

  // 全部瀑布流动态全景台状态
  explorerData: StreamExplorerData | null;
  explorerLoading: boolean;
  explorerQuery: string;
  explorerSelectedTopics: string[];
  explorerIncludeArchived: boolean;
  explorerSince: string | null;
  explorerUntil: string | null;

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
  quickSearchInitialTopics: string[] | null;
  settingsOpen: boolean;
  settingsInitialTab: SettingsTabId;
  /** 浏览器风格页面导航历史栈（仅记录视图/设置/全屏笔记跳转，上限 50 步，不干扰编辑器撤销栈） */
  navHistory: NavHistoryEntry[];
  navHistoryIndex: number;
  /** 单篇笔记修改记录时间轴抽屉目标笔记 ID */
  historyDrawerNoteId: string | null;
  organizingNoteId: string | null;
  // 老文件分类体检与变更账单状态
  auditModalOpen: boolean;
  auditing: boolean;
  auditProgress: ClassificationAuditProgress | null;
  auditReport: ClassificationAuditReport | null;
  auditApplying: boolean;
  auditError: string | null;
  auditApplyError: string | null;
  lastAppliedAuditUndo: {
    auditId: string;
    updatedNotes: number;
    mergedStreams: number;
  } | null;

  // 离线语音录制（ASR）与会议纪要模板状态
  asrModelStatus: AsrModelStatus | null;
  asrPresetsSnapshot: AsrPresetsSnapshot | null;
  asrDownloadProgress: AsrDownloadProgress | null;
  asrDownloading: boolean;
  asrDownloadingPreset: AsrPreset | null;
  asrSmokeTestByPreset: Partial<Record<AsrPreset, AsrSmokeTestResult>>;
  retranscribingByRecording: Record<string, AsrPreset>;
  retranscribeProgressByRecording: Record<string, RetranscribeProgressState>;
  importingAudioByNote: Record<string, boolean>;
  audioPermissions: AudioPermissionStatus | null;
  activeRecording: ActiveRecordingState | null;
  recordingLevels: { mic_level: number; system_level: number; elapsed_secs: number };
  liveSegments: TranscriptSegment[];
  noteRecordingsByNoteId: Record<string, RecordingMeta[]>;
  templates: MeetingTemplate[];
  writingStyles: WritingStyleItem[];
  learnedPreferences: LearnedPreference[];
  generatingSummary: GeneratingSummaryState | null;
  audioSeekTarget: AudioSeekTarget | null;
  focusBodySyncEvent: FocusBodySyncEvent | null;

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
  setView: (
    view: SidebarView,
    lensPatch?: Partial<StreamLens>,
  ) => Promise<void>;
  setLens: (patch: Partial<StreamLens>) => Promise<void>;
  clearLens: () => Promise<void>;
  refreshExplorer: (override?: {
    query?: string;
    selectedTopics?: string[];
    includeArchived?: boolean;
    since?: string | null;
    until?: string | null;
  }) => Promise<void>;
  setExplorerQuery: (q: string) => void;
  toggleExplorerTopic: (topic: string) => void;
  selectExplorerTopics: (topics: string[]) => void;
  setExplorerTimeRange: (since: string | null, until: string | null) => void;
  toggleExplorerIncludeArchived: () => void;
  enterStreamFromExplorer: (topics: string[], query: string) => Promise<void>;
  updateExplorerNoteTopics: (noteId: string, nextTopics: string[]) => Promise<void>;
  togglePinStream: (name: string) => Promise<void>;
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
      forceAllView?: boolean;
      fromDraftSessionId?: string;
      skipAutoOrganize?: boolean;
    },
  ) => Promise<Note>;
  selectNote: (
    id: string,
    fromTrash?: boolean,
    opts?: { preferTopic?: boolean },
  ) => Promise<void>;
  setEditingCardId: (id: string | null) => void;
  registerActiveEditorFlush: (
    noteId: string,
    flushFn: () => Promise<void>,
  ) => () => void;
  flushActiveEditorForNote: (noteId: string) => Promise<void>;
  openFocusModal: (id: string) => Promise<boolean>;
  openFocusDraft: () => void;
  updateFocusDraftMeta: (patch: { topics?: string[]; topicsLocked?: boolean }) => void;
  closeFocusModal: () => void;
  goBack: () => Promise<void>;
  goForward: () => Promise<void>;
  toggleCardExpanded: (id: string) => void;
  toggleCardRelated: (id: string) => Promise<void>;
  touchCard: (id: string) => void;
  focusComposer: () => void;

  saveCardContent: (
    id: string,
    body: string,
    title?: string | null,
    opts?: { revisionSource?: RevisionSource },
  ) => Promise<void>;
  openHistoryDrawer: (noteId: string) => void;
  closeHistoryDrawer: () => void;
  restoreNoteRevision: (
    noteId: string,
    revisionId: number,
    restoreTarget?: "before" | "after",
  ) => Promise<Note | null>;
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

  // AI 整理与分类体检
  triggerAiOrganize: (noteId: string, opts?: { silent?: boolean }) => Promise<void>;
  startClassificationAudit: () => Promise<void>;
  closeClassificationAuditModal: () => void;
  clearAuditApplyError: () => void;
  applyClassificationAudit: (
    selectedChanges: ApplyAuditNoteChange[],
    selectedMerges: StreamMergeProposal[],
  ) => Promise<boolean>;
  undoLastClassificationAudit: () => Promise<void>;
  dismissAuditUndoToast: () => void;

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
  setQuickSearchOpen: (open: boolean, initialTopics?: string[] | null) => void;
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
  cancelRetranscribeRecording: (params: {
    noteId: string;
    recordingId: string;
  }) => Promise<void>;
  refreshTemplates: () => Promise<void>;
  refreshWritingStyles: () => Promise<void>;
  saveWritingStyle: (input: SaveWritingStyleInput) => Promise<WritingStyleItem>;
  deleteWritingStyle: (id: string) => Promise<void>;
  resetBuiltinWritingStyle: (id: string) => Promise<WritingStyleItem>;
  refreshLearnedPreferences: () => Promise<void>;
  confirmLearnedPreference: (id: string) => Promise<void>;
  deleteLearnedPreference: (id: string) => Promise<void>;
  clearLearnedPreferences: () => Promise<void>;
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
    fromGlobalEntry?: boolean;
  }) => Promise<Note | null>;
  pauseRecording: () => Promise<void>;
  resumeRecording: () => Promise<void>;
  stopRecording: () => Promise<void>;
  importAudioFileForNote: (
    noteId: string,
    opts?: { sourcePath?: string; autoTranscribe?: boolean },
  ) => Promise<ImportRecordingResult | null>;
  createAndImportAudioFile: (opts?: {
    initialBody?: string;
    openFocus?: boolean;
  }) => Promise<Note | null>;
  deleteRecording: (noteId: string, recordingId: string) => Promise<void>;
  generateSummary: (params: {
    noteId: string;
    recordingId: string;
    templateId: string;
    applyMode?: SummaryApplyMode;
    writingStyle?: WritingStyle | null;
    includeUserNotes?: boolean;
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
let navApplyEpoch = 0;
let navApplyDepth = 0;
const MAX_NAV_HISTORY = 50;

export interface NavHistoryEntry {
  view: SidebarView;
  lens: StreamLens;
  settingsOpen: boolean;
  settingsTab: SettingsTabId;
  focusNoteId: string | null;
}

function cloneSidebarView(view: SidebarView): SidebarView {
  if (view.kind === "topic") return { kind: "topic", topic: view.topic };
  return { kind: view.kind };
}

function cloneStreamLens(lens: StreamLens): StreamLens {
  return { ...lens };
}

function isSameSidebarView(a: SidebarView, b: SidebarView): boolean {
  if (a.kind !== b.kind) return false;
  if (a.kind === "topic" && b.kind === "topic") return a.topic === b.topic;
  return true;
}

function isSameStreamLens(a: StreamLens, b: StreamLens): boolean {
  return (
    a.query === b.query &&
    a.hasTodo === b.hasTodo &&
    a.hasImage === b.hasImage &&
    a.hasCode === b.hasCode &&
    a.hasLink === b.hasLink &&
    a.uncategorizedOnly === b.uncategorizedOnly &&
    a.noteKind === b.noteKind
  );
}

function isSameNavEntry(a: NavHistoryEntry, b: NavHistoryEntry): boolean {
  return (
    a.settingsOpen === b.settingsOpen &&
    (!a.settingsOpen || a.settingsTab === b.settingsTab) &&
    a.focusNoteId === b.focusNoteId &&
    isSameSidebarView(a.view, b.view) &&
    isSameStreamLens(a.lens, b.lens)
  );
}

function isOnlyLensQueryRefinement(prev: NavHistoryEntry, next: NavHistoryEntry): boolean {
  return (
    !prev.settingsOpen &&
    !next.settingsOpen &&
    prev.focusNoteId === null &&
    next.focusNoteId === null &&
    isSameSidebarView(prev.view, next.view) &&
    prev.lens.hasTodo === next.lens.hasTodo &&
    prev.lens.hasImage === next.lens.hasImage &&
    prev.lens.hasCode === next.lens.hasCode &&
    prev.lens.hasLink === next.lens.hasLink &&
    prev.lens.uncategorizedOnly === next.lens.uncategorizedOnly &&
    prev.lens.noteKind === next.lens.noteKind &&
    prev.lens.query.trim().length > 0 &&
    next.lens.query.trim().length > 0 &&
    prev.lens.query !== next.lens.query
  );
}

function buildNextNavStack(
  history: NavHistoryEntry[],
  index: number,
  rawEntry: NavHistoryEntry,
): { navHistory: NavHistoryEntry[]; navHistoryIndex: number } | null {
  if (navApplyDepth > 0) return null;
  const entry: NavHistoryEntry = {
    view: cloneSidebarView(rawEntry.view),
    lens: cloneStreamLens(rawEntry.lens),
    settingsOpen: rawEntry.settingsOpen,
    settingsTab: rawEntry.settingsTab,
    focusNoteId: rawEntry.focusNoteId,
  };
  const current = history[index];
  if (current && isSameNavEntry(current, entry)) return null;

  // 搜索关键词连续输入微调时原地替换当前帧，防止输入 4 个字压出 4 条历史
  if (current && isOnlyLensQueryRefinement(current, entry)) {
    const replaced = history.slice(0, index + 1);
    replaced[index] = entry;
    return { navHistory: replaced, navHistoryIndex: index };
  }

  let next = history.slice(0, index + 1);
  next.push(entry);
  if (next.length > MAX_NAV_HISTORY) {
    next = next.slice(next.length - MAX_NAV_HISTORY);
  }
  return { navHistory: next, navHistoryIndex: next.length - 1 };
}

function makeDefaultNavEntry(): NavHistoryEntry {
  return {
    view: { kind: "all" },
    lens: { ...EMPTY_LENS },
    settingsOpen: false,
    settingsTab: "general",
    focusNoteId: null,
  };
}

function pruneNavHistoryByPredicate(
  history: NavHistoryEntry[],
  index: number,
  shouldRemove: (entry: NavHistoryEntry) => boolean,
): { navHistory: NavHistoryEntry[]; navHistoryIndex: number } | null {
  if (!history.some(shouldRemove)) return null;
  const next: NavHistoryEntry[] = [];
  let newIndex = 0;
  for (let i = 0; i < history.length; i++) {
    const entry = history[i];
    if (shouldRemove(entry)) continue;
    const prev = next[next.length - 1];
    if (!prev || !isSameNavEntry(prev, entry)) {
      next.push(entry);
    }
    if (i <= index) {
      newIndex = next.length - 1;
    }
  }
  if (next.length === 0) {
    return { navHistory: [makeDefaultNavEntry()], navHistoryIndex: 0 };
  }
  return {
    navHistory: next,
    navHistoryIndex: Math.max(0, Math.min(newIndex, next.length - 1)),
  };
}

function pruneNavHistoryForDeletedNotes(
  history: NavHistoryEntry[],
  index: number,
  deletedIds: Iterable<string>,
): { navHistory: NavHistoryEntry[]; navHistoryIndex: number } | null {
  const idSet = new Set(deletedIds);
  if (idSet.size === 0) return null;
  return pruneNavHistoryByPredicate(
    history,
    index,
    (entry) => Boolean(entry.focusNoteId && idSet.has(entry.focusNoteId)),
  );
}

function rewriteNavHistoryTopic(
  history: NavHistoryEntry[],
  index: number,
  fromTopic: string,
  toTopic: string | null,
): { navHistory: NavHistoryEntry[]; navHistoryIndex: number } | null {
  let changed = false;
  const next: NavHistoryEntry[] = [];
  let newIndex = 0;
  for (let i = 0; i < history.length; i++) {
    const entry = history[i];
    let updated = entry;
    if (entry.view.kind === "topic" && entry.view.topic === fromTopic) {
      changed = true;
      updated = {
        ...entry,
        view: toTopic ? { kind: "topic", topic: toTopic } : { kind: "all" },
      };
    }
    const prev = next[next.length - 1];
    if (!prev || !isSameNavEntry(prev, updated)) {
      next.push(updated);
    }
    if (i <= index) {
      newIndex = next.length - 1;
    }
  }
  if (!changed) return null;
  if (next.length === 0) {
    return { navHistory: [makeDefaultNavEntry()], navHistoryIndex: 0 };
  }
  return {
    navHistory: next,
    navHistoryIndex: Math.max(0, Math.min(newIndex, next.length - 1)),
  };
}
let noticeTimer: ReturnType<typeof setTimeout> | null = null;
let highlightTimer: ReturnType<typeof setTimeout> | null = null;
let autoUpdateTimer: ReturnType<typeof setTimeout> | null = null;
let selfMutationIgnoreUntil = 0;
const voiceEventUnsubscribersByName = new Map<string, () => void>();
const AUTO_UPDATE_CHECK_DELAY_MS = 8_000;
const AUTO_UPDATE_COOLDOWN_MS = 12 * 60 * 60 * 1000;
const LAST_AUTO_UPDATE_KEY = "mote.lastAutoUpdateCheckAt";
const noteRecordingsInFlight = new Map<string, Promise<RecordingMeta[]>>();
let createAndStartRecordingInFlight = false;
let configSaveChain: Promise<unknown> = Promise.resolve();

interface PendingRetranscribeBuffer {
  preset: AsrPreset;
  processedMs: number;
  totalMs: number;
  percent: number;
  totalSegments: number;
  bufferedSegments: TranscriptSegment[];
}

const RETRANSCRIBE_FLUSH_INTERVAL_MS = 150;
const retranscribeProgressBuffers = new Map<string, PendingRetranscribeBuffer>();
let retranscribeFlushTimer: ReturnType<typeof setTimeout> | null = null;

function flushRetranscribeProgressBuffers(
  set: (
    partial:
      | Partial<MoteStoreState>
      | ((state: MoteStoreState) => Partial<MoteStoreState> | MoteStoreState),
  ) => void,
) {
  if (retranscribeFlushTimer) {
    clearTimeout(retranscribeFlushTimer);
    retranscribeFlushTimer = null;
  }
  if (retranscribeProgressBuffers.size === 0) return;

  const entries = Array.from(retranscribeProgressBuffers.entries());
  retranscribeProgressBuffers.clear();

  set((s) => {
    let nextProgressMap: Record<string, RetranscribeProgressState> | null = null;
    for (const [key, buf] of entries) {
      if (!s.retranscribingByRecording[key]) continue;
      if (!nextProgressMap) {
        nextProgressMap = { ...s.retranscribeProgressByRecording };
      }
      const prev = nextProgressMap[key];
      const nextLive =
        buf.bufferedSegments.length > 0
          ? [...(prev?.liveSegments ?? []), ...buf.bufferedSegments]
          : (prev?.liveSegments ?? []);
      nextProgressMap[key] = {
        preset: buf.preset,
        processedMs: buf.processedMs,
        totalMs: buf.totalMs,
        percent: buf.percent,
        totalSegments: Math.max(buf.totalSegments, nextLive.length),
        liveSegments: nextLive,
        cancelling: prev?.cancelling ?? false,
      };
    }
    return nextProgressMap
      ? { retranscribeProgressByRecording: nextProgressMap }
      : s;
  });
}

// 全链路异步竞态版本号：任何视图/筛选/锚点切换递增 streamEpoch，过期 IPC 返回一律丢弃
let streamEpoch = 0;
let explorerEpoch = 0;
let explorerQueryTimer: ReturnType<typeof setTimeout> | null = null;
let recentEpoch = 0;
let focusModalEpoch = 0;
let focusBodySyncSeq = 0;
let noticeSeq = 0;

// 冷启动后台补齐防覆盖版本号：任何用户主动修改/刷新对应领域状态时递增
let activeRecordingMutationVersion = 0;
let templatesMutationVersion = 0;
let writingStylesMutationVersion = 0;
let asrPresetsMutationVersion = 0;

// 活跃编辑器刷盘钩子注册表（同一 noteId 可同时注册卡片与弹窗编辑器）
const activeEditorFlushByNote = new Map<string, Set<() => Promise<void>>>();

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
const pendingDraftByNote = new Map<
  string,
  { body: string; title?: string | null; revisionSource?: RevisionSource }
>();
const autoOrganizeTimerByNote = new Map<string, ReturnType<typeof setTimeout>>();
const autoOrganizedSnapByNote = new Map<
  string,
  { title: string; bodyLen: number; head: string; sig: string }
>();

function setAutoOrganizedSnap(
  noteId: string,
  snap: { title: string; bodyLen: number; head: string; sig: string },
) {
  if (autoOrganizedSnapByNote.has(noteId)) {
    autoOrganizedSnapByNote.delete(noteId);
  }
  autoOrganizedSnapByNote.set(noteId, snap);
  while (autoOrganizedSnapByNote.size > MAX_AUTO_ORGANIZED_SNAP_CACHE) {
    const oldestKey = autoOrganizedSnapByNote.keys().next().value;
    if (oldestKey === undefined) break;
    autoOrganizedSnapByNote.delete(oldestKey);
  }
}
const inFlightAiOrganizeIds = new Set<string>();
const pendingReorganizeIds = new Set<string>();

const AUTO_AI_ORGANIZE_DEBOUNCE_MS = 2500;

function clearAutoOrganizeTimerForNote(noteId: string) {
  const prev = autoOrganizeTimerByNote.get(noteId);
  if (prev) {
    clearTimeout(prev);
    autoOrganizeTimerByNote.delete(noteId);
  }
}

function clearAutoOrganizeStateForNote(noteId: string) {
  clearAutoOrganizeTimerForNote(noteId);
  autoOrganizedSnapByNote.delete(noteId);
  pendingReorganizeIds.delete(noteId);
}

function clearAllAutoOrganizeState() {
  for (const timer of autoOrganizeTimerByNote.values()) {
    clearTimeout(timer);
  }
  autoOrganizeTimerByNote.clear();
  autoOrganizedSnapByNote.clear();
  pendingReorganizeIds.clear();
}

function buildAutoOrganizeSnap(title: string, body: string) {
  const cleanTitle = title.trim();
  const cleanBody = body.trim();
  const head = cleanBody.slice(0, 64);
  const sig = `${cleanTitle}|${cleanBody.length}|${head}|${cleanBody.slice(-64)}`;
  return { title: cleanTitle, bodyLen: cleanBody.length, head, sig };
}

function shouldScheduleAutoOrganize(
  meta: Note["meta"],
  body: string,
  hasLlm: boolean,
  shortFallbackMode?: string,
): boolean {
  const effectiveTitle = meta.title_source === "user" ? meta.title.trim() : "";
  const cleanBody = body.trim();
  const totalLen = effectiveTitle.length + cleanBody.length;
  const allowQuickNotes = shortFallbackMode !== "uncategorized";

  // 极短纯文本随手记（2~11 字、未锁定、尚未归流、无录音）：允许触发后端本地快速归入「随手记」（零 LLM Token）
  if (totalLen < 12) {
    if (
      totalLen >= 2 &&
      !meta.topics_locked &&
      meta.topics.length === 0 &&
      !meta.has_audio &&
      allowQuickNotes
    ) {
      const snap = buildAutoOrganizeSnap(effectiveTitle, cleanBody);
      const prev = autoOrganizedSnapByNote.get(meta.id);
      return !prev || prev.sig !== snap.sig;
    }
    return false;
  }

  const snap = buildAutoOrganizeSnap(effectiveTitle, cleanBody);
  const prev = autoOrganizedSnapByNote.get(meta.id);
  if (prev && prev.sig === snap.sig) return false;

  // 未配置云端 LLM 时，允许未锁定且未归流（或仍滞留「随手记」等待扩写升级）的笔记走后端确定性关键词规则与本地原型归类
  if (!hasLlm) {
    const canLocalClassify =
      !meta.topics_locked &&
      (meta.topics.length === 0 ||
        (meta.topics.length === 1 && meta.topics[0] === "随手记"));
    if (!canLocalClassify) return false;
    if (!prev) return true;
    if (prev.title.length + prev.bodyLen < 12 && totalLen >= 12) return true;
    return Math.abs(snap.bodyLen - prev.bodyLen) >= 12 || prev.title !== snap.title;
  }

  // 注意：流内新建笔记虽然 topics_locked=true（保护主瀑布流不动），
  // 但依然允许后台 LLM 补全精炼标题、一句话摘要与检索 tags（后端严格尊重 topics_locked 不改流）。
  if (!prev) return true;
  // 从 <12 字随手记扩写跨越到 ≥12 字时，必须触发一次云端精准归类升级
  if (prev.title.length + prev.bodyLen < 12 && totalLen >= 12) return true;
  if (prev.title !== snap.title && snap.title.length >= 2) return true;
  if (prev.head !== snap.head && cleanBody.length >= 16) return true;
  const deltaLen = Math.abs(snap.bodyLen - prev.bodyLen);
  if (deltaLen >= 25) return true;
  return !meta.topics_locked && meta.topics.length === 0 && deltaLen >= 12;
}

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

function cancelAndClearRetranscribeForNotes(
  get: () => MoteStoreState,
  set: (
    partial:
      | Partial<MoteStoreState>
      | ((state: MoteStoreState) => Partial<MoteStoreState> | MoteStoreState),
  ) => void,
  noteIds: Iterable<string>,
  recordingId?: string,
) {
  const noteIdSet = new Set(noteIds);
  if (noteIdSet.size === 0) return;
  const activeMap = get().retranscribingByRecording;
  const matchedKeys: Array<{ key: string; noteId: string; recId: string }> = [];

  for (const key of Object.keys(activeMap)) {
    const sepIdx = key.indexOf(":");
    if (sepIdx <= 0) continue;
    const nId = key.slice(0, sepIdx);
    const rId = key.slice(sepIdx + 1);
    if (!noteIdSet.has(nId)) continue;
    if (recordingId !== undefined && rId !== recordingId) continue;
    matchedKeys.push({ key, noteId: nId, recId: rId });
  }

  if (matchedKeys.length === 0) return;

  for (const item of matchedKeys) {
    retranscribeProgressBuffers.delete(item.key);
    void moteApi
      .cancelRetranscribeNoteRecording({
        noteId: item.noteId,
        recordingId: item.recId,
      })
      .catch(() => {});
  }

  set((s) => {
    const nextRetranscribing = { ...s.retranscribingByRecording };
    const nextProgress = { ...s.retranscribeProgressByRecording };
    let changed = false;
    for (const item of matchedKeys) {
      if (item.key in nextRetranscribing) {
        delete nextRetranscribing[item.key];
        changed = true;
      }
      if (item.key in nextProgress) {
        delete nextProgress[item.key];
        changed = true;
      }
    }
    if (!changed) return s;
    return {
      retranscribingByRecording: nextRetranscribing,
      retranscribeProgressByRecording: nextProgress,
    };
  });
}

// Vite HMR 时清理残留全局事件监听，防止开发态重复注册
const viteHot = (
  import.meta as ImportMeta & { hot?: { dispose: (cb: () => void) => void } }
).hot;
if (viteHot) {
  viteHot.dispose(() => {
    for (const unsub of voiceEventUnsubscribersByName.values()) unsub();
    voiceEventUnsubscribersByName.clear();
    clearAllAutoOrganizeState();
    activeEditorFlushByNote.clear();
    retranscribeProgressBuffers.clear();
    if (retranscribeFlushTimer) {
      clearTimeout(retranscribeFlushTimer);
      retranscribeFlushTimer = null;
    }
    if (autoUpdateTimer) {
      clearTimeout(autoUpdateTimer);
      autoUpdateTimer = null;
    }
    if (explorerQueryTimer) {
      clearTimeout(explorerQueryTimer);
      explorerQueryTimer = null;
    }
    if (undoTimer) {
      clearTimeout(undoTimer);
      undoTimer = null;
    }
    if (noticeTimer) {
      clearTimeout(noticeTimer);
      noticeTimer = null;
    }
    if (highlightTimer) {
      clearTimeout(highlightTimer);
      highlightTimer = null;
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

  explorerData: null,
  explorerLoading: false,
  explorerQuery: "",
  explorerSelectedTopics: [],
  explorerIncludeArchived: false,
  explorerSince: null,
  explorerUntil: null,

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
  quickSearchInitialTopics: null,
  settingsOpen: false,
  settingsInitialTab: "general",
  navHistory: [
    {
      view: { kind: "all" },
      lens: { ...EMPTY_LENS },
      settingsOpen: false,
      settingsTab: "general",
      focusNoteId: null,
    },
  ],
  navHistoryIndex: 0,
  historyDrawerNoteId: null,
  organizingNoteId: null,
  auditModalOpen: false,
  auditing: false,
  auditProgress: null,
  auditReport: null,
  auditApplying: false,
  auditError: null,
  auditApplyError: null,
  lastAppliedAuditUndo: null,

  asrModelStatus: null,
  asrPresetsSnapshot: null,
  asrDownloadProgress: null,
  asrDownloading: false,
  asrDownloadingPreset: null,
  asrSmokeTestByPreset: {},
  retranscribingByRecording: {},
  retranscribeProgressByRecording: {},
  importingAudioByNote: {},
  audioPermissions: null,
  activeRecording: null,
  recordingLevels: { mic_level: 0, system_level: 0, elapsed_secs: 0 },
  liveSegments: [],
  noteRecordingsByNoteId: {},
  templates: [],
  writingStyles: [],
  learnedPreferences: [],
  generatingSummary: null,
  audioSeekTarget: null,
  focusBodySyncEvent: null,

  undoToast: null,
  noticeToast: null,

  appInfo: null,
  updateState: null,

  async bootstrap() {
    // 幂等按事件名注册语音录制 / ASR / 重洗 / 流式纪要安全事件监听；
    // 单个监听注册失败时自动从注册表移除，允许后续 bootstrap 重建，绝不锁死全局监听组。
    const ensureListener = <T,>(
      eventName: string,
      handler: (payload: T) => void,
    ) => {
      if (voiceEventUnsubscribersByName.has(eventName)) return;
      const unsub = subscribeEvent<T>(eventName, handler, () => {
        if (voiceEventUnsubscribersByName.get(eventName) === unsub) {
          voiceEventUnsubscribersByName.delete(eventName);
        }
      });
      voiceEventUnsubscribersByName.set(eventName, unsub);
    };

    ensureListener<AsrDownloadProgress>(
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
    );
    ensureListener<RecordingLevelEvent>("recording-level", (payload) => {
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
    });
    ensureListener<ClassificationAuditProgress>(
      "classification-audit-progress",
      (payload) => {
        set({ auditProgress: payload });
      },
    );
    ensureListener<RecordingSegmentEvent>("recording-segment", (payload) => {
      const cur = get().activeRecording;
      if (!cur || cur.recording_id !== payload.recording_id) return;
      set((s) => ({
        liveSegments: [...s.liveSegments, payload.segment],
      }));
    });
    ensureListener<RetranscribeProgressEvent>(
      "retranscribe-progress",
      (payload) => {
        const key = `${payload.note_id}:${payload.recording_id}`;
        const curState = get();
        if (!curState.retranscribingByRecording[key]) return;
        const curProg = curState.retranscribeProgressByRecording[key];
        const existing = retranscribeProgressBuffers.get(key);
        const bufferedSegments = existing ? existing.bufferedSegments : [];
        if (payload.new_segments.length > 0) {
          bufferedSegments.push(...payload.new_segments);
        }
        retranscribeProgressBuffers.set(key, {
          preset: payload.preset,
          processedMs: payload.processed_ms,
          totalMs: payload.total_ms,
          percent: payload.percent,
          totalSegments: payload.total_segments,
          bufferedSegments,
        });

        const isInitialEvent =
          !existing &&
          (payload.percent === 0 ||
            !curProg ||
            (curProg.totalMs === 0 && curProg.processedMs === 0));
        const isTerminalOrCancelling =
          payload.percent >= 100 ||
          (payload.total_ms > 0 && payload.processed_ms >= payload.total_ms) ||
          Boolean(curProg?.cancelling);

        if (isInitialEvent || isTerminalOrCancelling) {
          flushRetranscribeProgressBuffers(set);
        } else if (!retranscribeFlushTimer) {
          retranscribeFlushTimer = setTimeout(() => {
            retranscribeFlushTimer = null;
            flushRetranscribeProgressBuffers(set);
          }, RETRANSCRIBE_FLUSH_INTERVAL_MS);
        }
      },
    );
    ensureListener<RecordingErrorEvent>("recording-error", (payload) => {
      get().showNotice(
        payload.message || translate("toast.recordingErrorFallback"),
      );
    });
    ensureListener<MeetingSummaryDeltaEvent>(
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
    );
    ensureListener<UpdateStateDto>("update-state-changed", (payload) => {
      set({ updateState: payload });
    });
    ensureListener<LearnedPreferencesUpdatedEvent>(
      "learned-preferences-updated",
      (payload) => {
        void get().refreshLearnedPreferences();
        if (payload.newly_synced_hotwords?.length) {
          void moteApi
            .getConfig()
            .then((cfg) => set({ config: cfg }))
            .catch(() => {});
        }
      },
    );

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
      const activeRecVer = activeRecordingMutationVersion;
      const templatesVer = templatesMutationVersion;
      const writingStylesVer = writingStylesMutationVersion;
      const asrPresetsVer = asrPresetsMutationVersion;
      void Promise.all([
        moteApi.listTimelineMonths(params).catch(() => null),
        moteApi.getAsrModelStatus().catch(() => null),
        moteApi.getAsrPresetsSnapshot().catch(() => null),
        moteApi.getActiveRecordingState().catch(() => null),
        moteApi.listMeetingTemplates().catch(() => [] as MeetingTemplate[]),
        moteApi.listWritingStyles().catch(() => [] as WritingStyleItem[]),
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
          writingStyles,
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
            ...(asrPresetsVer === asrPresetsMutationVersion
              ? { asrPresetsSnapshot: asrSnapshot }
              : {}),
            ...(activeRecVer === activeRecordingMutationVersion
              ? {
                  activeRecording: activeRec ?? s.activeRecording,
                  recordingLevels: activeRec
                    ? {
                        ...s.recordingLevels,
                        elapsed_secs: activeRec.elapsed_secs,
                      }
                    : s.recordingLevels,
                }
              : {}),
            ...(templatesVer === templatesMutationVersion ? { templates } : {}),
            ...(writingStylesVer === writingStylesMutationVersion
              ? { writingStyles }
              : {}),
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
      if (get().view.kind === "explorer") {
        void get().refreshExplorer();
      }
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
              insertCardIdSorted(nextOrderIds, nextCardsById, id);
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
      if (get().view.kind === "explorer") {
        void get().refreshExplorer();
      }
    } catch {
      if (epoch === streamEpoch) {
        await get().refreshAll(true);
      }
    }
  },

  async setView(view, lensPatch) {
    const epoch = ++streamEpoch;
    if (view.kind === "explorer") {
      set((s) => {
        const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
          view,
          lens: s.lens,
          settingsOpen: false,
          settingsTab: s.settingsInitialTab,
          focusNoteId: null,
        });
        return {
          view,
          loading: false,
          loadingMore: false,
          loadingNewer: false,
          settingsOpen: false,
          editingCardId: null,
          mergeSourceId: null,
          trashSelectMode: false,
          selectedTrashIds: {},
          selectedTrashCount: 0,
          lastSelectedTrashId: null,
          ...(navPatch ?? {}),
        };
      });
      await get().refreshExplorer();
      return;
    }

    const baseLens =
      view.kind === "trash"
        ? { ...EMPTY_LENS }
        : { ...get().lens, uncategorizedOnly: false };
    const nextLens: StreamLens = lensPatch ? { ...baseLens, ...lensPatch } : baseLens;
    set((s) => {
      const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
        view,
        lens: nextLens,
        settingsOpen: false,
        settingsTab: s.settingsInitialTab,
        focusNoteId: null,
      });
      return {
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
        ...(navPatch ?? {}),
      };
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
    set((s) => {
      const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
        view,
        lens: nextLens,
        settingsOpen: false,
        settingsTab: s.settingsInitialTab,
        focusNoteId: s.focusModalNoteId,
      });
      return {
        lens: nextLens,
        loading: true,
        loadingMore: false,
        loadingNewer: false,
        settingsOpen: false,
        ...(navPatch ?? {}),
      };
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

  async refreshExplorer(override) {
    const reqEpoch = ++explorerEpoch;
    const state = get();
    const query = override?.query !== undefined ? override.query : state.explorerQuery;
    const selectedTopics =
      override?.selectedTopics !== undefined
        ? normalizeTopicList(override.selectedTopics)
        : state.explorerSelectedTopics;
    const includeArchived =
      override?.includeArchived !== undefined
        ? override.includeArchived
        : state.explorerIncludeArchived;
    const since =
      override && "since" in override ? (override.since ?? null) : state.explorerSince;
    const until =
      override && "until" in override ? (override.until ?? null) : state.explorerUntil;

    set({ explorerLoading: true });
    try {
      const data = await moteApi.getStreamExplorer({
        query: query.trim() || null,
        selectedTopics: selectedTopics.length > 0 ? selectedTopics : null,
        includeArchived,
        since: since?.trim() || null,
        until: until?.trim() || null,
      });
      if (reqEpoch !== explorerEpoch) return;
      set({ explorerData: data, explorerLoading: false });
    } catch {
      if (reqEpoch === explorerEpoch) {
        set({ explorerLoading: false });
      }
    }
  },

  setExplorerQuery(q) {
    set({ explorerQuery: q });
    if (explorerQueryTimer) {
      clearTimeout(explorerQueryTimer);
      explorerQueryTimer = null;
    }
    if (!q.trim()) {
      void get().refreshExplorer({ query: q });
      return;
    }
    explorerQueryTimer = setTimeout(() => {
      explorerQueryTimer = null;
      void get().refreshExplorer({ query: q });
    }, 120);
  },

  toggleExplorerTopic(topic) {
    const cleaned = topic.trim();
    if (!cleaned) return;
    if (explorerQueryTimer) {
      clearTimeout(explorerQueryTimer);
      explorerQueryTimer = null;
    }
    // 单流极简原则：点击已选星点则取消，点击其他星点则直接切换为该单个瀑布流
    const prev = get().explorerSelectedTopics;
    const next = prev.includes(cleaned) ? [] : [cleaned];
    set({ explorerSelectedTopics: next });
    void get().refreshExplorer({ selectedTopics: next });
  },

  selectExplorerTopics(topics) {
    if (explorerQueryTimer) {
      clearTimeout(explorerQueryTimer);
      explorerQueryTimer = null;
    }
    const cleaned = normalizeTopicList(topics).slice(0, 1);
    set({ explorerSelectedTopics: cleaned });
    void get().refreshExplorer({ selectedTopics: cleaned });
  },

  setExplorerTimeRange(since, until) {
    if (explorerQueryTimer) {
      clearTimeout(explorerQueryTimer);
      explorerQueryTimer = null;
    }
    const nextSince = since?.trim() || null;
    const nextUntil = until?.trim() || null;
    set({ explorerSince: nextSince, explorerUntil: nextUntil });
    void get().refreshExplorer({ since: nextSince, until: nextUntil });
  },

  toggleExplorerIncludeArchived() {
    if (explorerQueryTimer) {
      clearTimeout(explorerQueryTimer);
      explorerQueryTimer = null;
    }
    const next = !get().explorerIncludeArchived;
    set({ explorerIncludeArchived: next });
    void get().refreshExplorer({ includeArchived: next });
  },

  async enterStreamFromExplorer(topics, query) {
    const cleanedTopics = normalizeTopicList(topics).slice(0, 1);
    const trimmedQuery = query.trim();
    const targetView = makeTopicView(cleanedTopics);
    await get().setView(targetView, {
      ...EMPTY_LENS,
      query: trimmedQuery,
    });
    if (trimmedQuery) {
      set({ lensOpen: true });
    }
  },

  async updateExplorerNoteTopics(noteId, nextTopics) {
    const cleaned = normalizeTopicList(nextTopics).slice(0, 1);
    await get().updateCardMeta(noteId, {
      topics: cleaned,
      // 删光错分类时自动解锁，绝不把笔记永久锁死为未分类
      lockTopics: cleaned.length > 0,
      forceOverrideLocked: true,
    });
  },

  async togglePinStream(name) {
    const cleaned = name.trim();
    if (!cleaned) return;
    try {
      const prev = get().config?.pinned_streams ?? [];
      const exists = prev.includes(cleaned);
      const nextList = exists
        ? prev.filter((s) => s !== cleaned)
        : [...prev, cleaned];
      const nextCfg = await moteApi.updatePinnedStreams(nextList);
      set({ config: nextCfg });
      if (get().view.kind === "explorer") {
        void get().refreshExplorer();
      }
      get().showNotice(
        exists
          ? translate("toast.unpinnedStream", { name: cleaned })
          : translate("toast.pinnedStream", { name: cleaned }),
      );
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.updateTopicsFailed"),
      );
    }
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
      if (currentView.kind === "explorer") {
        void get().refreshExplorer();
      } else if (
        currentView.kind === "topic" &&
        getViewTopics(currentView).length === 1 &&
        currentView.topic === name
      ) {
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
      set((s) => ({
        config: res.config,
        ...(rewriteNavHistoryTopic(s.navHistory, s.navHistoryIndex, cleaned, null) ??
          {}),
      }));
      const currentView = get().view;
      const curTopics = getViewTopics(currentView);
      if (currentView.kind === "explorer") {
        const nextSel = get().explorerSelectedTopics.filter((t) => t !== cleaned);
        set({ explorerSelectedTopics: nextSel });
        void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
        await get().refreshExplorer({ selectedTopics: nextSel });
        void get().refreshRecentNotes();
      } else if (curTopics.includes(cleaned)) {
        const remaining = curTopics.filter((t) => t !== cleaned);
        await get().setView(makeTopicView(remaining));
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
      set((s) => ({
        config: res.config,
        ...(rewriteNavHistoryTopic(s.navHistory, s.navHistoryIndex, from, to) ?? {}),
      }));
      const currentView = get().view;
      const curTopics = getViewTopics(currentView);
      if (currentView.kind === "explorer") {
        const nextSel = normalizeTopicList(
          get().explorerSelectedTopics.map((t) => (t === from ? to : t)),
        );
        set({ explorerSelectedTopics: nextSel });
        void moteApi.listTaxonomy().then((taxonomy) => set({ taxonomy })).catch(() => {});
        await get().refreshExplorer({ selectedTopics: nextSel });
        void get().refreshRecentNotes();
      } else if (curTopics.includes(from)) {
        const replaced = normalizeTopicList(curTopics.map((t) => (t === from ? to : t)));
        await get().setView(makeTopicView(replaced));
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
    const currentViewTopics = getViewTopics(currentView);
    const hasExplicitTopics = opts?.topics !== undefined;
    const targetTopics = hasExplicitTopics
      ? opts.topics
      : currentViewTopics.length > 0
        ? currentViewTopics
        : null;
    const lockTopics = hasExplicitTopics
      ? (opts?.lockTopics ?? Boolean(targetTopics && targetTopics.length > 0))
      : Boolean(targetTopics && targetTopics.length > 0);
    const created = await moteApi.createNote({
      body: initialBody,
      title: opts?.title ?? null,
      topics: targetTopics,
      lockTopics,
    });

    const liveState = get();
    const liveView = liveState.view;
    const liveLens = liveState.lens;
    const nextView: SidebarView =
      opts?.forceAllView || liveView.kind === "trash" || liveView.kind === "explorer"
        ? { kind: "all" }
        : liveView;
    const nextLens = isLensActive(liveLens) ? { ...EMPTY_LENS } : liveLens;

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
      liveView.kind !== "explorer" &&
      isSameSidebarView(nextView, liveView) &&
      !isLensActive(liveLens) &&
      !liveState.anchoredMode;
    const matchesCurrentView = cardMatchesViewAndSimpleLens(
      newCard,
      liveView,
      liveLens,
    );

    if (inPlaceInsert && matchesCurrentView) {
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
          set(() => ({
            taxonomy,
            ...(epoch === streamEpoch ? { timelineMonths } : {}),
          }));
        })
        .catch(() => {});
    } else if (inPlaceInsert && !matchesCurrentView) {
      // 新建笔记指定了与当前单流不同的瀑布流（如在流 A 中用 ⌘K 切到流 B 新建），绝不强塞入当前流
      set((s) => ({
        recentNotes: upsertRecentList(s.recentNotes, newCard.note),
        ...resolveFocusPatch(s),
      }));
      void moteApi
        .listTaxonomy()
        .then((taxonomy) => set({ taxonomy }))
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

    const cfgCreate = get().config;
    const autoOrg = cfgCreate?.auto_organize_enabled ?? true;
    const hasLlm = hasLlmConfigured(cfgCreate);
    const createdTextLen =
      (created.meta.title_source === "user" ? created.meta.title.trim().length : 0) +
      created.body.trim().length;
    if (autoOrg && !opts?.skipAutoOrganize) {
      if (createdTextLen >= 12) {
        if (hasLlm) {
          // 流内新建（topics_locked=true）也允许补全精炼标题、摘要与 tags，后端绝不改动已锁定的流
          void get().triggerAiOrganize(created.meta.id, { silent: true });
        } else if (!created.meta.topics_locked && created.meta.topics.length === 0) {
          void get().triggerAiOrganize(created.meta.id, { silent: true });
        }
      } else if (
        createdTextLen >= 2 &&
        !created.meta.topics_locked &&
        created.meta.topics.length === 0 &&
        !created.meta.has_audio &&
        cfgCreate?.short_note_fallback_mode !== "uncategorized"
      ) {
        void get().triggerAiOrganize(created.meta.id, { silent: true });
      }
    }

    return created;
  },

  async selectNote(id, fromTrash = false, opts) {
    const wasSettingsOpen = get().settingsOpen;
    if (wasSettingsOpen) {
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
      const curViewTopics = getViewTopics(curView);
      const targetView: SidebarView =
        topics.length > 0
          ? curViewTopics.length === 1 && topics.includes(curViewTopics[0])
            ? curView
            : { kind: "topic", topic: topics[0] }
          : { kind: "all" };

      const alreadyInTargetView =
        (targetView.kind === "all" && curView.kind === "all") ||
        (targetView.kind === "topic" &&
          curViewTopics.length === 1 &&
          curViewTopics[0] === targetView.topic);

      if (alreadyInTargetView && Boolean(get().cardsById[id])) {
        if (wasSettingsOpen) {
          set((s) => {
            const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
              view: s.view,
              lens: s.lens,
              settingsOpen: false,
              settingsTab: s.settingsInitialTab,
              focusNoteId: s.focusModalNoteId,
            });
            return navPatch ?? s;
          });
        }
        get().touchCard(id);
        get().requestScrollToCard(id);
        pulseCard(set, id);
        return;
      }

      const epoch = ++streamEpoch;
      const targetLens: StreamLens = { ...EMPTY_LENS };
      set((s) => {
        const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
          view: targetView,
          lens: targetLens,
          settingsOpen: false,
          settingsTab: s.settingsInitialTab,
          focusNoteId: null,
        });
        return {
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
          ...(navPatch ?? {}),
        };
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
    let found = Boolean(
      get().cardsById[id] &&
        get().view.kind !== "trash" &&
        get().view.kind !== "explorer",
    );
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
          set((s) => {
            const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
              view: targetView,
              lens: targetLens,
              settingsOpen: false,
              settingsTab: s.settingsInitialTab,
              focusNoteId: null,
            });
            return {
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
              ...(navPatch ?? {}),
            };
          });
        } catch {
          // 锚点拉取失败时降级到全屏直开
        }
      }
    } else if (wasSettingsOpen) {
      set((s) => {
        const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
          view: s.view,
          lens: s.lens,
          settingsOpen: false,
          settingsTab: s.settingsInitialTab,
          focusNoteId: s.focusModalNoteId,
        });
        return navPatch ?? s;
      });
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

  registerActiveEditorFlush(noteId, flushFn) {
    let setForNote = activeEditorFlushByNote.get(noteId);
    if (!setForNote) {
      setForNote = new Set();
      activeEditorFlushByNote.set(noteId, setForNote);
    }
    setForNote.add(flushFn);
    return () => {
      const cur = activeEditorFlushByNote.get(noteId);
      if (!cur) return;
      cur.delete(flushFn);
      if (cur.size === 0) {
        activeEditorFlushByNote.delete(noteId);
      }
    };
  },

  async flushActiveEditorForNote(noteId) {
    const setForNote = activeEditorFlushByNote.get(noteId);
    if (setForNote && setForNote.size > 0) {
      const fns = Array.from(setForNote);
      for (const fn of fns) {
        try {
          await fn();
        } catch {
          // 单个编辑器刷盘失败不阻断其余钩子与后续流程
        }
      }
    }
    const pendingSave = saveChainByNote.get(noteId);
    if (pendingSave) {
      try {
        await pendingSave;
      } catch {
        // 忽略飞行保存异常
      }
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
      set((s) => {
        const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
          view: s.view,
          lens: s.lens,
          settingsOpen: false,
          settingsTab: s.settingsInitialTab,
          focusNoteId: id,
        });
        return {
          focusModalNoteId: id,
          focusModalNote: optimisticNote,
          focusModalDraft: null,
          focusModalSessionKey: id,
          editingCardId: null,
          settingsOpen: false,
          ...(navPatch ?? {}),
        };
      });
      if (!isTrash) {
        get().touchCard(id);
      }
    }

    try {
      const note = isTrash
        ? await moteApi.getTrashedNote(id)
        : await moteApi.getNote(id);
      if (epoch !== focusModalEpoch) return false;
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

        const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
          view: s.view,
          lens: s.lens,
          settingsOpen: false,
          settingsTab: s.settingsInitialTab,
          focusNoteId: id,
        });
        return {
          focusModalNoteId: id,
          focusModalNote: nextFocusNote,
          ...(navPatch ?? {}),
          focusModalDraft: null,
          focusModalSessionKey: id,
          editingCardId: null,
          settingsOpen: false,
          noteRecordingsByNoteId: upsertLruRecord(
            s.noteRecordingsByNoteId,
            id,
            note.meta.recordings ?? [],
            MAX_RECORDINGS_CACHE,
          ),
        };
      });
      if (!openedOptimistically && !isTrash) {
        get().touchCard(id);
      }
      return true;
    } catch (err) {
      if (epoch !== focusModalEpoch) return false;
      if (openedOptimistically) {
        set((s) =>
          s.focusModalNoteId === id
            ? {
                focusModalNoteId: null,
                focusModalNote: null,
                focusModalDraft: null,
                focusModalSessionKey: null,
              }
            : s,
        );
      }
      get().showNotice(
        err instanceof Error ? err.message : translate("toast.openNoteFailed"),
      );
      return false;
    }
  },

  openFocusDraft() {
    const epoch = ++focusModalEpoch;
    const currentView = get().view;
    const initialTopics = getViewTopics(currentView);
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
    set((s) => {
      const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
        view: s.view,
        lens: s.lens,
        settingsOpen: s.settingsOpen,
        settingsTab: s.settingsInitialTab,
        focusNoteId: null,
      });
      return {
        focusModalNoteId: null,
        focusModalNote: null,
        focusModalDraft: null,
        focusModalSessionKey: null,
        ...(navPatch ?? {}),
      };
    });
  },

  async goBack() {
    const s = get();
    if (s.navHistoryIndex <= 0) return;
    const nextIdx = s.navHistoryIndex - 1;
    const target = s.navHistory[nextIdx];
    if (!target) return;

    const myEpoch = ++navApplyEpoch;
    navApplyDepth += 1;
    try {
      set({ navHistoryIndex: nextIdx });
      const cur = get();
      if (!target.focusNoteId && (cur.focusModalNoteId || cur.focusModalDraft)) {
        focusModalEpoch += 1;
        set({
          focusModalNoteId: null,
          focusModalNote: null,
          focusModalDraft: null,
          focusModalSessionKey: null,
        });
      }
      if (target.settingsOpen) {
        set({ settingsOpen: true, settingsInitialTab: target.settingsTab });
        return;
      }
      if (cur.settingsOpen) {
        set({ settingsOpen: false });
      }
      if (
        !isSameSidebarView(cur.view, target.view) ||
        !isSameStreamLens(cur.lens, target.lens)
      ) {
        await get().setView(target.view, target.lens);
        if (myEpoch !== navApplyEpoch) return;
      }
      if (target.focusNoteId) {
        const opened = await get().openFocusModal(target.focusNoteId);
        if (myEpoch !== navApplyEpoch) return;
        if (!opened) {
          focusModalEpoch += 1;
          set((st) => {
            const pruned = pruneNavHistoryForDeletedNotes(
              st.navHistory,
              st.navHistoryIndex,
              [target.focusNoteId!],
            );
            return {
              focusModalNoteId: null,
              focusModalNote: null,
              focusModalDraft: null,
              focusModalSessionKey: null,
              ...(pruned ?? {}),
            };
          });
        }
      }
    } finally {
      navApplyDepth = Math.max(0, navApplyDepth - 1);
    }
  },

  async goForward() {
    const s = get();
    if (s.navHistoryIndex >= s.navHistory.length - 1) return;
    const nextIdx = s.navHistoryIndex + 1;
    const target = s.navHistory[nextIdx];
    if (!target) return;

    const myEpoch = ++navApplyEpoch;
    navApplyDepth += 1;
    try {
      set({ navHistoryIndex: nextIdx });
      const cur = get();
      if (!target.focusNoteId && (cur.focusModalNoteId || cur.focusModalDraft)) {
        focusModalEpoch += 1;
        set({
          focusModalNoteId: null,
          focusModalNote: null,
          focusModalDraft: null,
          focusModalSessionKey: null,
        });
      }
      if (target.settingsOpen) {
        set({ settingsOpen: true, settingsInitialTab: target.settingsTab });
        return;
      }
      if (cur.settingsOpen) {
        set({ settingsOpen: false });
      }
      if (
        !isSameSidebarView(cur.view, target.view) ||
        !isSameStreamLens(cur.lens, target.lens)
      ) {
        await get().setView(target.view, target.lens);
        if (myEpoch !== navApplyEpoch) return;
      }
      if (target.focusNoteId) {
        const opened = await get().openFocusModal(target.focusNoteId);
        if (myEpoch !== navApplyEpoch) return;
        if (!opened) {
          focusModalEpoch += 1;
          set((st) => {
            const pruned = pruneNavHistoryForDeletedNotes(
              st.navHistory,
              st.navHistoryIndex,
              [target.focusNoteId!],
            );
            return {
              focusModalNoteId: null,
              focusModalNote: null,
              focusModalDraft: null,
              focusModalSessionKey: null,
              ...(pruned ?? {}),
            };
          });
        }
      }
    } finally {
      navApplyDepth = Math.max(0, navApplyDepth - 1);
    }
  },

  toggleCardExpanded(id) {
    set((s) => {
      if (s.expandedCardIds[id]) {
        const next = { ...s.expandedCardIds };
        delete next[id];
        return { expandedCardIds: next };
      }
      return {
        expandedCardIds: upsertLruRecord(
          s.expandedCardIds,
          id,
          true,
          MAX_EXPANDED_CARDS_CACHE,
        ),
      };
    });
  },

  async toggleCardRelated(id) {
    const isOpen = Boolean(get().openRelatedIds[id]);
    if (isOpen) {
      set((s) => {
        const next = { ...s.openRelatedIds };
        delete next[id];
        return { openRelatedIds: next };
      });
      return;
    }
    set((s) => ({
      openRelatedIds: upsertLruRecord(
        s.openRelatedIds,
        id,
        true,
        MAX_OPEN_RELATED_CACHE,
      ),
    }));
    try {
      const related = await moteApi.relatedNotes(id, 20);
      set((s) => ({
        relatedByNoteId: upsertLruRecord(
          s.relatedByNoteId,
          id,
          related,
          MAX_RELATED_CACHE,
        ),
      }));
    } catch {
      set((s) =>
        s.relatedByNoteId[id]
          ? s
          : {
              relatedByNoteId: upsertLruRecord(
                s.relatedByNoteId,
                id,
                { items: [], total: 0, has_more: false },
                MAX_RELATED_CACHE,
              ),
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

  async saveCardContent(id, body, title, opts) {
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
      // 普通编辑覆盖旧未发草稿时绝不继承前一次 delete_notes / delete_generated 等破坏性来源
      revisionSource: opts?.revisionSource,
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
      const baselineBody = focusNote?.body ?? card?.body ?? null;

      const applySavedNote = (updated: Note) => {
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

        // 开启自动整理时，停笔静默 2.5s 后在后台自动触发归类与特征提取（含无云端 LLM 时的本地/关键词规则归类）
        const cfgNow = get().config;
        const autoOrg = cfgNow?.auto_organize_enabled ?? true;
        const hasLlmNow = hasLlmConfigured(cfgNow);
        if (
          autoOrg &&
          shouldScheduleAutoOrganize(
            updated.meta,
            updated.body,
            hasLlmNow,
            cfgNow?.short_note_fallback_mode,
          )
        ) {
          const scheduleRetryableOrganize = (delayMs: number, retriesLeft: number) => {
            clearAutoOrganizeTimerForNote(id);
            const timer = setTimeout(() => {
              autoOrganizeTimerByNote.delete(id);
              if (pendingDraftByNote.has(id) || saveChainByNote.has(id)) {
                if (retriesLeft > 0) {
                  scheduleRetryableOrganize(1200, retriesLeft - 1);
                }
                return;
              }
              const curCard = get().cardsById[id];
              const curFocus =
                get().focusModalNote?.meta.id === id ? get().focusModalNote : null;
              const curMeta = curFocus?.meta ?? curCard?.note;
              if (!curMeta || curMeta.deleted_at) return;
              if (inFlightAiOrganizeIds.has(id)) {
                // 前一次 LLM 请求仍在飞行，记录待补跑标记待结束后用最新正文重算，绝不吞掉扩写
                pendingReorganizeIds.add(id);
                return;
              }
              void get().triggerAiOrganize(id, { silent: true });
            }, delayMs);
            autoOrganizeTimerByNote.set(id, timer);
          };
          scheduleRetryableOrganize(AUTO_AI_ORGANIZE_DEBOUNCE_MS, 3);
        } else {
          // 笔记被删短到 <12 字或关闭自动整理时，立刻取消此前挂起的定时器防误触发
          clearAutoOrganizeTimerForNote(id);
        }
      };

      try {
        markSelfMutation();
        const updated = await moteApi.updateNoteContent({
          id,
          body: draft.body,
          title: draft.title ?? null,
          expectedVersion,
          revisionSource: draft.revisionSource ?? null,
        });
        applySavedNote(updated);
      } catch (err) {
        const msg =
          err instanceof Error
            ? err.message
            : typeof err === "string"
              ? err
              : translate("toast.saveConflict");
        const isVersionConflict = /version conflict|版本冲突/i.test(msg);
        if (isVersionConflict) {
          const latest = await moteApi.getNote(id).catch(() => null);
          const normLatestBody = latest?.body.replace(/\r\n/g, "\n") ?? null;
          const normBaselineBody =
            baselineBody !== null ? baselineBody.replace(/\r\n/g, "\n") : null;
          if (
            latest &&
            !latest.meta.deleted_at &&
            normBaselineBody !== null &&
            normLatestBody === normBaselineBody
          ) {
            try {
              markSelfMutation();
              const retried = await moteApi.updateNoteContent({
                id,
                body: draft.body,
                title: draft.title ?? null,
                expectedVersion: latest.meta.version,
                revisionSource: draft.revisionSource ?? null,
              });
              applySavedNote(retried);
            } catch (retryErr) {
              const retryMsg =
                retryErr instanceof Error
                  ? retryErr.message
                  : translate("toast.saveConflict");
              get().showNotice(retryMsg);
            }
          } else {
            // 磁盘正文确实已变化：仅保留冲突提示，绝不无脑 refreshAll(true) 直接丢稿
            get().showNotice(msg);
          }
        } else {
          get().showNotice(msg);
        }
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
      const hasTopicsPatch = patch.topics !== undefined;
      const updated = await moteApi.organizeNote({
        id,
        title: patch.title ?? null,
        topics: patch.topics ?? null,
        tags: patch.tags ?? null,
        lockTopics: hasTopicsPatch ? (patch.lockTopics ?? true) : (patch.lockTopics ?? null),
        forceOverrideLocked: hasTopicsPatch ? true : (patch.forceOverrideLocked ?? true),
      });
      const summary = noteToSummary(updated.meta);
      const epoch = streamEpoch;
      let removedFromCurrentStream = false;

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
        const nextCard: StreamCard = {
          ...prev,
          note: summary,
          last_touched_at: updated.meta.updated_at,
          patina_level: 0,
        };
        if (cardMatchesViewAndSimpleLens(nextCard, s.view, s.lens)) {
          return {
            cardsById: {
              ...s.cardsById,
              [id]: nextCard,
            },
            focusModalNote:
              s.focusModalNote?.meta.id === id ? updated : s.focusModalNote,
            recentNotes: nextRecent,
          };
        }
        removedFromCurrentStream = true;
        const nextById = { ...s.cardsById };
        delete nextById[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((x) => x !== id),
          totalMatched: Math.max(0, s.totalMatched - 1),
          focusModalNote:
            s.focusModalNote?.meta.id === id ? updated : s.focusModalNote,
          recentNotes: nextRecent,
        };
      });
      const taxonomy = await moteApi.listTaxonomy();
      set({ taxonomy });
      if (removedFromCurrentStream && epoch === streamEpoch) {
        const { view, lens } = get();
        void moteApi
          .listTimelineMonths(buildStreamParams(view, lens))
          .then((timelineMonths) => {
            if (epoch === streamEpoch) set({ timelineMonths });
          })
          .catch(() => {});
      }
      if (get().view.kind === "explorer") {
        await get().refreshExplorer();
      }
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
      clearAutoOrganizeStateForNote(sourceId);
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
          noteRecordingsByNoteId: trimLruRecord(nextRecMap, MAX_RECORDINGS_CACHE),
          relatedByNoteId: pruneRecordKeys(s.relatedByNoteId, [sourceId]),
          expandedCardIds: pruneRecordKeys(s.expandedCardIds, [sourceId]),
          openRelatedIds: pruneRecordKeys(s.openRelatedIds, [sourceId]),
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
          historyDrawerNoteId:
            s.historyDrawerNoteId === sourceId ? null : s.historyDrawerNoteId,
          trashCount: s.trashCount + 1,
          totalMatched: Math.max(0, s.totalMatched - 1),
          ...(pruneNavHistoryForDeletedNotes(
            s.navHistory,
            s.navHistoryIndex,
            [sourceId],
          ) ?? {}),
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
          noteRecordingsByNoteId: trimLruRecord(nextRecMap, MAX_RECORDINGS_CACHE),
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

  async triggerAiOrganize(noteId, opts) {
    const silent = Boolean(opts?.silent);
    clearAutoOrganizeTimerForNote(noteId);
    if (inFlightAiOrganizeIds.has(noteId)) {
      if (silent) {
        pendingReorganizeIds.add(noteId);
      }
      return;
    }
    if (!silent && get().organizingNoteId) return;

    const focusNote =
      get().focusModalNote?.meta.id === noteId ? get().focusModalNote : null;
    const card = get().cardsById[noteId];
    const before = focusNote?.meta ?? card?.note;
    if (before?.deleted_at) return;
    const currentBody = focusNote?.body ?? card?.body ?? "";
    if (before) {
      const hasUserTitle = Boolean(
        before.title_source === "user" && before.title.trim(),
      );
      const hasBody = Boolean(currentBody.trim());
      const hasAudio = Boolean(
        before.has_audio || (get().noteRecordingsByNoteId[noteId]?.length ?? 0) > 0,
      );
      if (!hasUserTitle && !hasBody && !hasAudio) {
        if (!silent) {
          get().showNotice(translate("toast.organizeEmpty"));
        }
        return;
      }
    }
    const prevTopics = before?.topics ?? [];
    const requestTitle =
      before && before.title_source === "user" ? before.title : "";
    const requestSnap = before ? buildAutoOrganizeSnap(requestTitle, currentBody) : null;

    pendingReorganizeIds.delete(noteId);
    inFlightAiOrganizeIds.add(noteId);
    if (!silent) {
      set({ organizingNoteId: noteId });
    }
    let shouldRequeueAfter = false;
    try {
      markSelfMutation();
      const updated = await moteApi.aiOrganizeNote(noteId);
      const effectiveTitle =
        updated.meta.title_source === "user" ? updated.meta.title : "";
      const returnedSnap = buildAutoOrganizeSnap(effectiveTitle, updated.body);
      const bodyEditedDuringFlight =
        pendingReorganizeIds.has(noteId) ||
        pendingDraftByNote.has(noteId) ||
        Boolean(requestSnap && requestSnap.sig !== returnedSnap.sig);
      if (bodyEditedDuringFlight) {
        // 飞行期间用户改写/扩写了正文：不拿新正文覆盖旧 snap，标记稍后用最新内容补跑一次
        if (requestSnap) {
          setAutoOrganizedSnap(noteId, requestSnap);
        }
        shouldRequeueAfter = true;
      } else {
        setAutoOrganizedSnap(noteId, returnedSnap);
      }

      const summary = noteToSummary(updated.meta);
      const epoch = streamEpoch;
      let removedFromCurrentStream = false;
      set((s) => {
        const prev = s.cardsById[noteId];
        const keepLocalBody = pendingDraftByNote.has(noteId) || s.editingCardId === noteId;
        const nextRecent = upsertRecentList(s.recentNotes, summary);
        const nextFocus =
          s.focusModalNote?.meta.id === noteId
            ? {
                ...s.focusModalNote,
                meta: updated.meta,
                body: pendingDraftByNote.has(noteId)
                  ? s.focusModalNote.body
                  : updated.body,
              }
            : s.focusModalNote;
        if (!prev) {
          return {
            focusModalNote: nextFocus,
            recentNotes: nextRecent,
          };
        }
        const nextCard: StreamCard = {
          ...prev,
          note: summary,
          body: keepLocalBody ? prev.body : updated.body,
        };
        if (cardMatchesViewAndSimpleLens(nextCard, s.view, s.lens)) {
          return {
            cardsById: {
              ...s.cardsById,
              [noteId]: nextCard,
            },
            focusModalNote: nextFocus,
            recentNotes: nextRecent,
          };
        }
        // 单流改流或未归类透镜归流后不再匹配当前视图：移出当前流并同步扣减 totalMatched
        removedFromCurrentStream = true;
        const nextById = { ...s.cardsById };
        delete nextById[noteId];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((x) => x !== noteId),
          totalMatched: Math.max(0, s.totalMatched - 1),
          focusModalNote: nextFocus,
          recentNotes: nextRecent,
        };
      });
      const taxonomy = await moteApi.listTaxonomy();
      set({ taxonomy });
      if (removedFromCurrentStream && epoch === streamEpoch) {
        const { view, lens } = get();
        void moteApi
          .listTimelineMonths(buildStreamParams(view, lens))
          .then((timelineMonths) => {
            if (epoch === streamEpoch) set({ timelineMonths });
          })
          .catch(() => {});
      }
      if (get().view.kind === "explorer") {
        void get().refreshExplorer();
      }

      if (silent) {
        return;
      }

      const nextTopics = updated.meta.topics;
      const topicsChanged = nextTopics.join("|") !== prevTopics.join("|");
      const titleChanged = Boolean(
        updated.meta.title.trim() && updated.meta.title !== (before?.title ?? ""),
      );
      const summaryChanged = Boolean(
        updated.meta.summary.trim() && updated.meta.summary !== (before?.summary ?? ""),
      );
      const hasLlm = hasLlmConfigured(get().config);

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
      if (silent) {
        console.warn("[Mote] auto AI organize skipped:", err);
      } else {
        get().showNotice(
          err instanceof Error ? err.message : translate("toast.organizeFailed"),
        );
      }
    } finally {
      inFlightAiOrganizeIds.delete(noteId);
      const hadPending = pendingReorganizeIds.delete(noteId);
      if (!silent && get().organizingNoteId === noteId) {
        set({ organizingNoteId: null });
      }
      if (hadPending || shouldRequeueAfter) {
        const cfgNow = get().config;
        const autoOrg = cfgNow?.auto_organize_enabled ?? true;
        if (autoOrg) {
          clearAutoOrganizeTimerForNote(noteId);
          const timer = setTimeout(() => {
            autoOrganizeTimerByNote.delete(noteId);
            if (pendingDraftByNote.has(noteId) || saveChainByNote.has(noteId)) return;
            const latestFocus =
              get().focusModalNote?.meta.id === noteId ? get().focusModalNote : null;
            const latestCard = get().cardsById[noteId];
            const latestMeta = latestFocus?.meta ?? latestCard?.note;
            const latestBody = latestFocus?.body ?? latestCard?.body ?? "";
            if (!latestMeta || latestMeta.deleted_at) return;
            const latestCfg = get().config;
            if (
              (latestCfg?.auto_organize_enabled ?? true) &&
              shouldScheduleAutoOrganize(
                latestMeta,
                latestBody,
                hasLlmConfigured(latestCfg),
                latestCfg?.short_note_fallback_mode,
              )
            ) {
              void get().triggerAiOrganize(noteId, { silent: true });
            }
          }, 800);
          autoOrganizeTimerByNote.set(noteId, timer);
        }
      }
    }
  },

  async startClassificationAudit() {
    if (get().auditing) {
      set({ auditModalOpen: true });
      return;
    }
    set({
      auditModalOpen: true,
      auditing: true,
      auditError: null,
      auditApplyError: null,
      auditReport: null,
      auditProgress: {
        stage: "scanning",
        processed: 0,
        total: 0,
        message: translate("audit.stageScanning"),
      },
    });
    try {
      const report = await moteApi.auditClassification();
      set({
        auditing: false,
        auditReport: report,
        auditProgress: null,
      });
    } catch (err) {
      const msg =
        err instanceof Error ? err.message : translate("audit.failed");
      set({
        auditing: false,
        auditError: msg,
        auditProgress: null,
      });
    }
  },

  closeClassificationAuditModal() {
    set({ auditModalOpen: false, auditApplyError: null });
  },

  clearAuditApplyError() {
    set({ auditApplyError: null });
  },

  async applyClassificationAudit(selectedChanges, selectedMerges) {
    const report = get().auditReport;
    if (!report || get().auditApplying) return false;
    set({ auditApplying: true, auditApplyError: null });
    try {
      markSelfMutation(1600);
      const res = await moteApi.applyClassificationAudit({
        auditId: report.audit_id,
        changes: selectedChanges,
        streamMerges: selectedMerges,
      });
      await get().refreshAll(true);
      set({
        auditApplying: false,
        auditApplyError: null,
        auditModalOpen: false,
        auditReport: null,
        lastAppliedAuditUndo: res.can_undo
          ? {
              auditId: res.audit_id,
              updatedNotes: res.updated_notes,
              mergedStreams: res.merged_streams,
            }
          : null,
      });
      if (!res.can_undo) {
        get().showNotice(
          translate("audit.appliedNotice", {
            updated: res.updated_notes,
            merged: res.merged_streams,
          }),
        );
      }
      return true;
    } catch (err) {
      const msg =
        err instanceof Error ? err.message : translate("audit.applyFailed");
      // 应用失败仅写入 auditApplyError，绝不覆盖 auditError，避免隐藏用户已勾选的完整账单
      set({ auditApplying: false, auditApplyError: msg });
      return false;
    }
  },

  async undoLastClassificationAudit() {
    const undo = get().lastAppliedAuditUndo;
    if (!undo) return;
    set({ lastAppliedAuditUndo: null });
    try {
      markSelfMutation(1200);
      const res = await moteApi.undoClassificationAudit(undo.auditId);
      await get().refreshAll(true);
      get().showNotice(
        translate("audit.undoneNotice", { restored: res.restored_notes }),
      );
    } catch (err) {
      get().showNotice(
        err instanceof Error ? err.message : translate("audit.undoFailed"),
      );
    }
  },

  dismissAuditUndoToast() {
    set({ lastAppliedAuditUndo: null });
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
      clearAutoOrganizeStateForNote(id);
      cancelAndClearRetranscribeForNotes(get, set, [id]);
      await moteApi.trashNote(id);
      audioPlayer.stopIfNote(id);
      set((s) => {
        const nextById = { ...s.cardsById };
        delete nextById[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((x) => x !== id),
          recentNotes: removeRecentList(s.recentNotes, [id]),
          relatedByNoteId: pruneRecordKeys(s.relatedByNoteId, [id]),
          noteRecordingsByNoteId: pruneRecordKeys(s.noteRecordingsByNoteId, [id]),
          expandedCardIds: pruneRecordKeys(s.expandedCardIds, [id]),
          openRelatedIds: pruneRecordKeys(s.openRelatedIds, [id]),
          trashCount: s.trashCount + 1,
          totalMatched: Math.max(0, s.totalMatched - 1),
          editingCardId: s.editingCardId === id ? null : s.editingCardId,
          focusModalNoteId: s.focusModalNoteId === id ? null : s.focusModalNoteId,
          focusModalNote: s.focusModalNote?.meta.id === id ? null : s.focusModalNote,
          focusModalSessionKey: s.focusModalNoteId === id ? null : s.focusModalSessionKey,
          historyDrawerNoteId:
            s.historyDrawerNoteId === id ? null : s.historyDrawerNoteId,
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
        const existed = id in s.cardsById;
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
          totalMatched: existed ? Math.max(0, s.totalMatched - 1) : s.totalMatched,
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
      clearAutoOrganizeStateForNote(id);
      cancelAndClearRetranscribeForNotes(get, set, [id]);
      await moteApi.purgeNote(id);
      audioPlayer.stopIfNote(id);
      set((s) => {
        const existed = id in s.cardsById;
        const nextById = { ...s.cardsById };
        delete nextById[id];
        const nextSelected = { ...s.selectedTrashIds };
        const wasSelected = Boolean(nextSelected[id]);
        delete nextSelected[id];
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((x) => x !== id),
          recentNotes: removeRecentList(s.recentNotes, [id]),
          relatedByNoteId: pruneRecordKeys(s.relatedByNoteId, [id]),
          noteRecordingsByNoteId: pruneRecordKeys(s.noteRecordingsByNoteId, [id]),
          expandedCardIds: pruneRecordKeys(s.expandedCardIds, [id]),
          openRelatedIds: pruneRecordKeys(s.openRelatedIds, [id]),
          trashCount: Math.max(0, s.trashCount - 1),
          totalMatched: existed ? Math.max(0, s.totalMatched - 1) : s.totalMatched,
          selectedTrashIds: nextSelected,
          selectedTrashCount: wasSelected
            ? Math.max(0, s.selectedTrashCount - 1)
            : s.selectedTrashCount,
          focusModalNoteId: s.focusModalNoteId === id ? null : s.focusModalNoteId,
          focusModalNote: s.focusModalNote?.meta.id === id ? null : s.focusModalNote,
          focusModalSessionKey: s.focusModalNoteId === id ? null : s.focusModalSessionKey,
          historyDrawerNoteId:
            s.historyDrawerNoteId === id ? null : s.historyDrawerNoteId,
          generatingSummary:
            s.generatingSummary?.noteId === id ? null : s.generatingSummary,
          ...(pruneNavHistoryForDeletedNotes(s.navHistory, s.navHistoryIndex, [id]) ??
            {}),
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
        let removedVisible = 0;
        const nextById = { ...s.cardsById };
        for (const id of ids) {
          if (id in nextById) {
            delete nextById[id];
            removedVisible += 1;
          }
        }
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((id) => !idSet.has(id)),
          trashCount: Math.max(0, s.trashCount - count),
          totalMatched: Math.max(0, s.totalMatched - Math.max(removedVisible, count)),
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
      cancelAndClearRetranscribeForNotes(get, set, ids);
      const count = await moteApi.purgeNotesBatch(ids);
      const idSet = new Set(ids);
      for (const id of ids) {
        clearAutoOrganizeStateForNote(id);
        audioPlayer.stopIfNote(id);
      }
      set((s) => {
        let removedVisible = 0;
        const nextById = { ...s.cardsById };
        for (const id of ids) {
          if (id in nextById) {
            delete nextById[id];
            removedVisible += 1;
          }
        }
        return {
          cardsById: nextById,
          streamOrderIds: s.streamOrderIds.filter((id) => !idSet.has(id)),
          recentNotes: removeRecentList(s.recentNotes, ids),
          relatedByNoteId: pruneRecordKeys(s.relatedByNoteId, ids),
          noteRecordingsByNoteId: pruneRecordKeys(s.noteRecordingsByNoteId, ids),
          expandedCardIds: pruneRecordKeys(s.expandedCardIds, ids),
          openRelatedIds: pruneRecordKeys(s.openRelatedIds, ids),
          trashCount: Math.max(0, s.trashCount - count),
          totalMatched: Math.max(0, s.totalMatched - Math.max(removedVisible, count)),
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
          historyDrawerNoteId:
            s.historyDrawerNoteId && idSet.has(s.historyDrawerNoteId)
              ? null
              : s.historyDrawerNoteId,
          generatingSummary:
            s.generatingSummary && idSet.has(s.generatingSummary.noteId)
              ? null
              : s.generatingSummary,
          ...(pruneNavHistoryForDeletedNotes(s.navHistory, s.navHistoryIndex, ids) ??
            {}),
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
    if (get().activeRecording) {
      get().showNotice(translate("toast.emptyTrashWhileRecording"));
      return;
    }
    try {
      markSelfMutation();
      const trashIdsInView =
        get().view.kind === "trash" ? Object.keys(get().cardsById) : [];
      if (trashIdsInView.length > 0) {
        cancelAndClearRetranscribeForNotes(get, set, trashIdsInView);
      }
      const count = await moteApi.emptyTrash();
      for (const id of trashIdsInView) {
        clearAutoOrganizeStateForNote(id);
        audioPlayer.stopIfNote(id);
      }
      const trashIdSet = new Set(trashIdsInView);
      set((s) => {
        const navPatch = pruneNavHistoryByPredicate(
          s.navHistory,
          s.navHistoryIndex,
          (entry) =>
            Boolean(
              entry.focusNoteId &&
                (entry.view.kind === "trash" || trashIdSet.has(entry.focusNoteId)),
            ),
        );
        return {
          ...(s.view.kind === "trash"
            ? {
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
                focusModalNoteId: null,
                focusModalNote: null,
                focusModalDraft: null,
                focusModalSessionKey: null,
                historyDrawerNoteId:
                  s.historyDrawerNoteId && trashIdSet.has(s.historyDrawerNoteId)
                    ? null
                    : s.historyDrawerNoteId,
              }
            : {}),
          relatedByNoteId: pruneRecordKeys(s.relatedByNoteId, trashIdsInView),
          noteRecordingsByNoteId: pruneRecordKeys(
            s.noteRecordingsByNoteId,
            trashIdsInView,
          ),
          expandedCardIds: pruneRecordKeys(s.expandedCardIds, trashIdsInView),
          openRelatedIds: pruneRecordKeys(s.openRelatedIds, trashIdsInView),
          trashCount: 0,
          trashSelectMode: false,
          selectedTrashIds: {},
          selectedTrashCount: 0,
          lastSelectedTrashId: null,
          ...(navPatch ?? {}),
        };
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

  setQuickSearchOpen(open, initialTopics) {
    if (!open) {
      set({ quickSearchOpen: false, quickSearchInitialTopics: null });
      return;
    }
    set({
      quickSearchOpen: true,
      quickSearchInitialTopics:
        Array.isArray(initialTopics)
          ? normalizeTopicList(initialTopics).slice(0, 1)
          : null,
    });
  },

  openSettings(tab = "general") {
    set((s) => {
      const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
        view: s.view,
        lens: s.lens,
        settingsOpen: true,
        settingsTab: tab,
        focusNoteId: null,
      });
      return {
        settingsOpen: true,
        settingsInitialTab: tab,
        ...(navPatch ?? {}),
      };
    });
  },

  setSettingsTab(tab) {
    set((s) => {
      const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
        view: s.view,
        lens: s.lens,
        settingsOpen: true,
        settingsTab: tab,
        focusNoteId: null,
      });
      return {
        settingsOpen: true,
        settingsInitialTab: tab,
        ...(navPatch ?? {}),
      };
    });
  },

  closeSettings() {
    set((s) => {
      const navPatch = buildNextNavStack(s.navHistory, s.navHistoryIndex, {
        view: s.view,
        lens: s.lens,
        settingsOpen: false,
        settingsTab: s.settingsInitialTab,
        focusNoteId: s.focusModalNoteId,
      });
      return {
        settingsOpen: false,
        ...(navPatch ?? {}),
      };
    });
  },

  openHistoryDrawer(noteId) {
    set({ historyDrawerNoteId: noteId });
  },

  closeHistoryDrawer() {
    set({ historyDrawerNoteId: null });
  },

  async restoreNoteRevision(noteId, revisionId, restoreTarget = "after") {
    try {
      // 丢弃该笔记尚未发出的旧草稿并排空飞行中的旧保存，防止恢复历史版本后被旧保存覆写
      pendingDraftByNote.delete(noteId);
      await (saveChainByNote.get(noteId) ?? Promise.resolve()).catch(() => {});
      pendingDraftByNote.delete(noteId);

      markSelfMutation(1500);
      const updated = await moteApi.restoreNoteRevision({
        noteId,
        revisionId,
        restoreTarget,
      });
      const summary = noteToSummary(updated.meta);
      const nextNonce = ++focusBodySyncSeq;
      set((s) => {
        const prev = s.cardsById[noteId];
        return {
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
          focusBodySyncEvent: {
            noteId,
            nonce: nextNonce,
            source: "restore",
          },
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });
      get().showNotice(translate("history.restoredToast"));
      return updated;
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
      return null;
    }
  },

  async saveConfig(next) {
    const run = configSaveChain
      .catch(() => {})
      .then(async () => {
        const prev = get().config;
        const saved = await moteApi.saveConfig(next);
        applyThemeToDocument(saved.theme);
        if (prev && prev.vault_path !== saved.vault_path) {
          clearAllAutoOrganizeState();
        }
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
      });
    configSaveChain = run.catch(() => {});
    return run;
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
        const saved = await moteApi.saveConfig(merged);
        applyThemeToDocument(saved.theme);
        if (current.vault_path !== saved.vault_path) {
          clearAllAutoOrganizeState();
        }
        set({ config: saved });

        const needRefreshStream =
          current.vault_path !== saved.vault_path ||
          current.active_topic_days !== saved.active_topic_days ||
          current.embedding_preset !== saved.embedding_preset ||
          current.embedding_base_url !== saved.embedding_base_url ||
          current.embedding_api_key !== saved.embedding_api_key ||
          current.embedding_api_model !== saved.embedding_api_model;

        const needRefreshAsr =
          current.asr_preset !== saved.asr_preset ||
          current.hf_endpoint !== saved.hf_endpoint ||
          current.asr_api_base_url !== saved.asr_api_base_url ||
          current.asr_api_key !== saved.asr_api_key ||
          current.asr_api_model !== saved.asr_api_model;

        const jobs: Array<Promise<unknown>> = [];
        if (needRefreshStream) jobs.push(get().refreshAll(true));
        if (needRefreshAsr) jobs.push(get().refreshAsrPresetsSnapshot());
        if (jobs.length > 0) {
          await Promise.all(jobs);
        }
        return saved;
      });
    configSaveChain = run.catch(() => {});
    return run;
  },

  async setThemePreference(theme) {
    applyThemeToDocument(theme);
    const current = get().config;
    if (!current) return;
    set({ config: { ...current, theme } });
    try {
      await get().patchConfig({ theme });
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
      asrPresetsMutationVersion += 1;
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
      asrPresetsMutationVersion += 1;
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
      asrPresetsMutationVersion += 1;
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
      retranscribeProgressByRecording: {
        ...s.retranscribeProgressByRecording,
        [key]: {
          preset: targetPreset,
          processedMs: 0,
          totalMs: 0,
          percent: 0,
          totalSegments: 0,
          liveSegments: [],
          cancelling: false,
        },
      },
    }));
    try {
      markSelfMutation(1500);
      const res = await moteApi.retranscribeNoteRecording({
        noteId,
        recordingId,
        presetOverride: presetOverride ?? null,
      });
      retranscribeProgressBuffers.delete(key);
      const stillTracked = Boolean(get().retranscribingByRecording[key]);
      set((s) => {
        const next = { ...s.retranscribingByRecording };
        delete next[key];
        const nextProg = { ...s.retranscribeProgressByRecording };
        delete nextProg[key];
        return {
          retranscribingByRecording: next,
          retranscribeProgressByRecording: nextProg,
        };
      });
      if (!stillTracked) {
        return null;
      }
      const curFocusMeta =
        get().focusModalNote?.meta.id === noteId ? get().focusModalNote?.meta : null;
      const curCardMeta = get().cardsById[noteId]?.note ?? null;
      const curNoteMeta = curFocusMeta ?? curCardMeta;
      const cachedRecs =
        get().noteRecordingsByNoteId[noteId] ?? curFocusMeta?.recordings;
      const recordingStillExists = cachedRecs
        ? cachedRecs.some((r) => r.id === recordingId)
        : Boolean(curNoteMeta && !curNoteMeta.deleted_at);
      if (curNoteMeta?.deleted_at || !recordingStillExists) {
        return null;
      }

      get().showNotice(translate("voice.retranscribedDone"));
      const cfgNow = get().config;
      const autoOrg = cfgNow?.auto_organize_enabled ?? true;
      const hasLlmNow = hasLlmConfigured(cfgNow);
      const canLocalOrganize =
        !curNoteMeta ||
        (!curNoteMeta.topics_locked &&
          (curNoteMeta.topics.length === 0 ||
            (curNoteMeta.topics.length === 1 && curNoteMeta.topics[0] === "随手记")));
      if (autoOrg && res.segments.length > 0 && (hasLlmNow || canLocalOrganize)) {
        void get().triggerAiOrganize(noteId, { silent: true });
      }
      return res;
    } catch (err) {
      retranscribeProgressBuffers.delete(key);
      set((s) => {
        const next = { ...s.retranscribingByRecording };
        delete next[key];
        const nextProg = { ...s.retranscribeProgressByRecording };
        delete nextProg[key];
        return {
          retranscribingByRecording: next,
          retranscribeProgressByRecording: nextProg,
        };
      });
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : translate("toast.retranscribeFailed");
      if (msg.includes("TRANSCRIBE_CANCELLED")) {
        get().showNotice(translate("voice.retranscribeCancelled"));
      } else {
        get().showNotice(msg);
      }
      return null;
    }
  },

  async cancelRetranscribeRecording({ noteId, recordingId }) {
    const key = `${noteId}:${recordingId}`;
    if (!get().retranscribingByRecording[key]) return;
    flushRetranscribeProgressBuffers(set);
    set((s) => {
      const prev = s.retranscribeProgressByRecording[key];
      if (!prev) return s;
      return {
        retranscribeProgressByRecording: {
          ...s.retranscribeProgressByRecording,
          [key]: { ...prev, cancelling: true },
        },
      };
    });
    try {
      await moteApi.cancelRetranscribeNoteRecording({ noteId, recordingId });
    } catch {
      // 忽略取消指令偶发异常
    }
  },

  async refreshTemplates() {
    try {
      const templates = await moteApi.listMeetingTemplates();
      templatesMutationVersion += 1;
      set({ templates });
    } catch {
      // 忽略
    }
  },

  async refreshWritingStyles() {
    try {
      const writingStyles = await moteApi.listWritingStyles();
      writingStylesMutationVersion += 1;
      set({ writingStyles });
    } catch {
      // 忽略
    }
  },

  async saveWritingStyle(input) {
    const saved = await moteApi.saveWritingStyle(input);
    writingStylesMutationVersion += 1;
    await get().refreshWritingStyles();
    get().showNotice(translate("toast.styleSaved", { name: saved.name }));
    return saved;
  },

  async deleteWritingStyle(id) {
    const remaining = await moteApi.deleteWritingStyle(id);
    writingStylesMutationVersion += 1;
    set({ writingStyles: remaining });
    if (get().config?.document_writing_style === id) {
      await get().patchConfig({ document_writing_style: "balanced" });
    }
    get().showNotice(translate("toast.styleDeleted"));
  },

  async resetBuiltinWritingStyle(id) {
    const reset = await moteApi.resetBuiltinWritingStyle(id);
    writingStylesMutationVersion += 1;
    await get().refreshWritingStyles();
    get().showNotice(translate("toast.styleReset", { name: reset.name }));
    return reset;
  },

  async refreshLearnedPreferences() {
    try {
      const learnedPreferences = await moteApi.listLearnedPreferences();
      set({ learnedPreferences });
    } catch {
      // 忽略
    }
  },

  async confirmLearnedPreference(id) {
    const updated = await moteApi.confirmLearnedPreference(id);
    set({ learnedPreferences: updated });
    const cfg = await moteApi.getConfig().catch(() => null);
    if (cfg) {
      set({ config: cfg });
    }
    get().showNotice(translate("toast.preferenceConfirmed"));
  },

  async deleteLearnedPreference(id) {
    const updated = await moteApi.deleteLearnedPreference(id);
    set({ learnedPreferences: updated });
    get().showNotice(translate("toast.preferenceDeleted"));
  },

  async clearLearnedPreferences() {
    await moteApi.clearLearnedPreferences();
    set({ learnedPreferences: [] });
    get().showNotice(translate("toast.preferencesCleared"));
  },

  async saveMeetingTemplate(input) {
    const saved = await moteApi.saveMeetingTemplate(input);
    templatesMutationVersion += 1;
    await get().refreshTemplates();
    get().showNotice(translate("toast.templateSaved", { name: saved.name }));
    return saved;
  },

  async deleteMeetingTemplate(id) {
    const remaining = await moteApi.deleteMeetingTemplate(id);
    templatesMutationVersion += 1;
    set({ templates: remaining });
    get().showNotice(translate("toast.templateDeleted"));
  },

  async resetBuiltinTemplate(id) {
    const reset = await moteApi.resetBuiltinTemplate(id);
    templatesMutationVersion += 1;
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
          noteRecordingsByNoteId: upsertLruRecord(
            s.noteRecordingsByNoteId,
            noteId,
            recs,
            MAX_RECORDINGS_CACHE,
          ),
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
      activeRecordingMutationVersion += 1;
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
    if (createAndStartRecordingInFlight) {
      return null;
    }
    if (opts?.fromGlobalEntry) {
      const stateNow = get();
      if (stateNow.settingsOpen || stateNow.quickSearchOpen) {
        set({
          settingsOpen: false,
          quickSearchOpen: false,
          quickSearchInitialTopics: null,
        });
      }
      if (stateNow.focusModalNoteId && !stateNow.focusModalDraft) {
        get().closeFocusModal();
      }
    }
    const active = get().activeRecording;
    if (active) {
      get().showNotice(translate("toast.jumpedToActiveRecording"));
      await get().selectNote(active.note_id, false);
      return null;
    }
    createAndStartRecordingInFlight = true;
    try {
      // 不把默认时间占位符当 user title 写入（防止 title_source 锁死为 "user" 导致停录后 AI 无法生成会议标题，并避免空卡误触 LLM）
      const created = await get().createNewNote(opts?.initialBody ?? "", {
        openFocus: opts?.openFocus ?? false,
        title: null,
        skipAutoOrganize: true,
        ...(opts?.fromGlobalEntry
          ? { topics: null, lockTopics: false, forceAllView: true }
          : {}),
      });
      await get().startRecordingForNote(created.meta.id, {
        captureMic: true,
        captureSystem: true,
      });
      return created;
    } finally {
      createAndStartRecordingInFlight = false;
    }
  },

  async pauseRecording() {
    try {
      const next = await moteApi.pauseCardRecording();
      activeRecordingMutationVersion += 1;
      set({ activeRecording: next });
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
    }
  },

  async resumeRecording() {
    try {
      const next = await moteApi.resumeCardRecording();
      activeRecordingMutationVersion += 1;
      set({ activeRecording: next });
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
    }
  },

  async stopRecording() {
    let cur = get().activeRecording;
    if (!cur) {
      cur = await moteApi.getActiveRecordingState().catch(() => null);
      if (cur) {
        activeRecordingMutationVersion += 1;
        set({ activeRecording: cur });
      }
    }
    if (!cur || cur.status === "stopping") return;
    activeRecordingMutationVersion += 1;
    set({ activeRecording: { ...cur, status: "stopping" } });
    try {
      markSelfMutation(1200);
      const res = await moteApi.stopCardRecording();
      const summary = noteToSummary(res.note.meta);
      const recs = res.note.meta.recordings ?? [res.recording];
      const targetId = res.note.meta.id;
      activeRecordingMutationVersion += 1;
      set((s) => {
        const prev = s.cardsById[targetId];
        const keepLocalBody =
          pendingDraftByNote.has(targetId) || s.editingCardId === targetId;
        return {
          activeRecording: null,
          recordingLevels: { mic_level: 0, system_level: 0, elapsed_secs: 0 },
          liveSegments: [],
          noteRecordingsByNoteId: upsertLruRecord(
            s.noteRecordingsByNoteId,
            targetId,
            recs,
            MAX_RECORDINGS_CACHE,
          ),
          cardsById: prev
            ? {
                ...s.cardsById,
                [targetId]: {
                  ...prev,
                  note: summary,
                  body: keepLocalBody ? prev.body : res.note.body,
                  last_touched_at: res.note.meta.updated_at,
                  patina_level: 0,
                },
              }
            : s.cardsById,
          focusModalNote:
            s.focusModalNote?.meta.id === targetId
              ? keepLocalBody
                ? {
                    ...s.focusModalNote,
                    meta: res.note.meta,
                  }
                : res.note
              : s.focusModalNote,
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });
      get().showNotice(
        res.segments.length > 0
          ? translate("toast.recordingSavedWithSegs", { count: res.segments.length })
          : translate("toast.recordingSaved"),
      );
      // 录音停止且转写完成后，开启自动归类时静默触发一次带逐字稿的智能整理
      // （有云端 LLM 时全量补标题/摘要/tags/归流；无云端 LLM 时对未锁流/随手记笔记走本地关键词与原型归类）
      const cfgNow = get().config;
      const autoOrg = cfgNow?.auto_organize_enabled ?? true;
      const hasLlmNow = hasLlmConfigured(cfgNow);
      const canLocalOrganize =
        !res.note.meta.topics_locked &&
        (res.note.meta.topics.length === 0 ||
          (res.note.meta.topics.length === 1 && res.note.meta.topics[0] === "随手记"));
      if (autoOrg && res.segments.length > 0 && (hasLlmNow || canLocalOrganize)) {
        void get().triggerAiOrganize(targetId, { silent: true });
      }
    } catch (err) {
      activeRecordingMutationVersion += 1;
      set({ activeRecording: null });
      get().showNotice(err instanceof Error ? err.message : String(err));
    }
  },

  async importAudioFileForNote(noteId, opts) {
    if (get().importingAudioByNote[noteId]) {
      get().showNotice(translate("toast.audioImportBusy"));
      return null;
    }

    // 在弹出系统选音窗之前立即加锁，彻底防止双击连续弹出多个系统文件对话框
    set((s) => ({
      importingAudioByNote: { ...s.importingAudioByNote, [noteId]: true },
    }));

    try {
      let sourcePath = opts?.sourcePath?.trim() ?? "";
      if (!sourcePath) {
        const picked = await moteApi.pickAudioFile();
        if (!picked || !picked.trim()) {
          return null;
        }
        sourcePath = picked.trim();
      }

      markSelfMutation(1500);
      const res = await moteApi.importNoteRecording({ noteId, sourcePath });
      const summary = noteToSummary(res.note.meta);
      const recs = res.note.meta.recordings ?? [res.recording];
      const targetId = res.note.meta.id;

      set((s) => {
        const prev = s.cardsById[targetId];
        const keepLocalBody =
          pendingDraftByNote.has(targetId) || s.editingCardId === targetId;
        const nextImporting = { ...s.importingAudioByNote };
        delete nextImporting[noteId];
        return {
          importingAudioByNote: nextImporting,
          noteRecordingsByNoteId: upsertLruRecord(
            s.noteRecordingsByNoteId,
            targetId,
            recs,
            MAX_RECORDINGS_CACHE,
          ),
          cardsById: prev
            ? {
                ...s.cardsById,
                [targetId]: {
                  ...prev,
                  note: summary,
                  body: keepLocalBody ? prev.body : res.note.body,
                  last_touched_at: res.note.meta.updated_at,
                  patina_level: 0,
                },
              }
            : s.cardsById,
          focusModalNote:
            s.focusModalNote?.meta.id === targetId
              ? keepLocalBody
                ? {
                    ...s.focusModalNote,
                    meta: res.note.meta,
                  }
                : res.note
              : s.focusModalNote,
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });

      audioPlayer.setSelectedRecording(targetId, res.recording.id);

      // 自动检查当前 ASR 引擎是否就绪：就绪则立刻在后台执行语音识别，否则保留音频并给出温和提示
      if (opts?.autoTranscribe !== false) {
        let snapshot = get().asrPresetsSnapshot;
        if (!snapshot) {
          await get().refreshAsrPresetsSnapshot();
          snapshot = get().asrPresetsSnapshot;
        }
        const cfg = get().config;
        const activePreset: AsrPreset =
          cfg?.asr_preset ?? snapshot?.active_preset ?? "sense-voice-small-int8";
        let asrReady = false;
        if (activePreset === "remote-api") {
          asrReady = Boolean(snapshot?.remote_configured || hasRemoteAsrConfig(cfg));
        } else if (activePreset !== "disabled") {
          asrReady = Boolean(
            snapshot?.presets.find((p) => p.preset === activePreset)?.downloaded,
          );
        }

        if (asrReady) {
          get().showNotice(
            translate("toast.audioImportedTranscribing", {
              name: res.source_file_name,
            }),
          );
          void get().retranscribeRecording({
            noteId: targetId,
            recordingId: res.recording.id,
            presetOverride: activePreset,
          });
        } else {
          get().showNotice(
            translate("toast.audioImportedNeedAsr", {
              name: res.source_file_name,
            }),
          );
        }
      } else {
        get().showNotice(
          translate("toast.audioImportedOnly", { name: res.source_file_name }),
        );
      }

      return res;
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
      return null;
    } finally {
      set((s) => {
        if (!(noteId in s.importingAudioByNote)) return s;
        const nextImporting = { ...s.importingAudioByNote };
        delete nextImporting[noteId];
        return { importingAudioByNote: nextImporting };
      });
    }
  },

  async createAndImportAudioFile(opts) {
    let sourcePath: string | null = null;
    try {
      sourcePath = await moteApi.pickAudioFile();
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
      return null;
    }
    if (!sourcePath || !sourcePath.trim()) {
      return null;
    }

    const created = await get().createNewNote(opts?.initialBody ?? "", {
      openFocus: opts?.openFocus ?? true,
      title: null,
      skipAutoOrganize: true,
    });
    await get().importAudioFileForNote(created.meta.id, {
      sourcePath: sourcePath.trim(),
    });
    return created;
  },

  async deleteRecording(noteId, recordingId) {
    try {
      markSelfMutation(900);
      cancelAndClearRetranscribeForNotes(get, set, [noteId], recordingId);
      const updated = await moteApi.deleteNoteRecording({ noteId, recordingId });
      audioPlayer.stopIfMatching(noteId, recordingId);
      const summary = noteToSummary(updated.meta);
      const recs = updated.meta.recordings ?? [];
      set((s) => {
        const prev = s.cardsById[noteId];
        const keepLocalBody =
          pendingDraftByNote.has(noteId) || s.editingCardId === noteId;
        return {
          noteRecordingsByNoteId: upsertLruRecord(
            s.noteRecordingsByNoteId,
            noteId,
            recs,
            MAX_RECORDINGS_CACHE,
          ),
          cardsById: prev
            ? {
                ...s.cardsById,
                [noteId]: {
                  ...prev,
                  note: summary,
                  body: keepLocalBody ? prev.body : updated.body,
                },
              }
            : s.cardsById,
          focusModalNote:
            s.focusModalNote?.meta.id === noteId
              ? keepLocalBody
                ? {
                    ...s.focusModalNote,
                    meta: updated.meta,
                  }
                : updated
              : s.focusModalNote,
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });
      get().showNotice(translate("toast.recordingDeleted"));
    } catch (err) {
      get().showNotice(err instanceof Error ? err.message : String(err));
    }
  },

  async generateSummary({
    noteId,
    recordingId,
    templateId,
    applyMode,
    writingStyle,
    includeUserNotes,
  }) {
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
      // 发起生成前先刷盘当前活跃编辑器的未落盘手记，确保大模型读取到最新内容
      await get().flushActiveEditorForNote(noteId);

      markSelfMutation(1500);
      const updated = await moteApi.generateMeetingSummary({
        noteId,
        recordingId,
        templateId,
        applyMode: applyMode ?? "replace-summary-block",
        writingStyle: writingStyle ?? null,
        includeUserNotes: includeUserNotes ?? true,
      });

      // 若生成期间用户继续编辑并产生未落盘草稿，合并新生成的 AI 文档与用户最新手记，绝不丢稿
      const pendingDraft = pendingDraftByNote.get(noteId);
      let finalNote = updated;
      let shouldPersistMerged = false;
      let mergedTitle: string | null | undefined;
      if (pendingDraft) {
        pendingDraftByNote.delete(noteId);
        const updatedSections = parseNoteSections(updated.body);
        const pendingSections = parseNoteSections(pendingDraft.body);
        const mergedGenerated = updatedSections.hasGenerated
          ? updatedSections.generatedDoc
          : updated.body;
        const mergedBody = composeNoteBody(
          pendingSections.handNotes,
          mergedGenerated,
        );
        finalNote = {
          ...updated,
          body: mergedBody,
        };
        mergedTitle = pendingDraft.title;
        shouldPersistMerged = true;
      }

      const summary = noteToSummary(finalNote.meta);
      const recs = finalNote.meta.recordings ?? [];
      const nextNonce = ++focusBodySyncSeq;
      set((s) => {
        const prev = s.cardsById[noteId];
        return {
          generatingSummary: null,
          noteRecordingsByNoteId: upsertLruRecord(
            s.noteRecordingsByNoteId,
            noteId,
            recs,
            MAX_RECORDINGS_CACHE,
          ),
          cardsById: prev
            ? {
                ...s.cardsById,
                [noteId]: {
                  ...prev,
                  note: summary,
                  body: finalNote.body,
                  last_touched_at: finalNote.meta.updated_at,
                  patina_level: 0,
                },
              }
            : s.cardsById,
          focusModalNote:
            s.focusModalNote?.meta.id === noteId ? finalNote : s.focusModalNote,
          focusBodySyncEvent: {
            noteId,
            nonce: nextNonce,
            source: "summary",
          },
          recentNotes: upsertRecentList(s.recentNotes, summary),
        };
      });

      if (shouldPersistMerged) {
        // 携带最新 updated.meta.version 落盘合并后的 AI 文档与手记
        void get().saveCardContent(noteId, finalNote.body, mergedTitle);
      }

      const tplName =
        get().templates.find((t) => t.id === templateId)?.name ??
        translate("voice.meetingSummaryFallback");
      get().showNotice(translate("toast.summaryDone", { name: tplName }));
      // 会议纪要生成完成后，开启自动归类时静默触发一次精准整理（已锁定流保流不动，补全标题/摘要/tags）
      const cfgNow = get().config;
      const autoOrg = cfgNow?.auto_organize_enabled ?? true;
      const hasLlmNow = hasLlmConfigured(cfgNow);
      if (autoOrg && hasLlmNow) {
        void get().triggerAiOrganize(noteId, { silent: true });
      }
      return finalNote;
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
