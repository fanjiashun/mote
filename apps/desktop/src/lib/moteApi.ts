import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  ActiveRecordingState,
  AppInfoDto,
  ApplyAuditNoteChange,
  ApplyAuditResult,
  AppStateDto,
  AskNotesResponse,
  AsrConnectionTestResult,
  AsrDownloadAndCheckResult,
  AsrModelStatus,
  AsrPreset,
  AsrPresetsSnapshot,
  AsrSmokeTestResult,
  AudioPermissionStatus,
  ClassificationAuditReport,
  ClassificationRules,
  EcosystemStatus,
  EmbeddingPreset,
  ExportDocxResult,
  DistilledTemplateDraft,
  DocxTemplateLayout,
  ExtractedSampleDocument,
  NoteRevisionDetail,
  NoteRevisionSummary,
  RevisionSource,
  GlobalConfig,
  InstallSkillResult,
  LearnedPreference,
  LlmConnectionTestResult,
  MarkStreamSourceResult,
  MeetingTemplate,
  ModelPresetsSnapshot,
  Note,
  NoteKind,
  NoteSummary,
  ParsedNaturalQuery,
  RelatedNotesResult,
  SaveAttachmentResult,
  SaveTemplateInput,
  SaveWritingStyleInput,
  SearchHit,
  SearchNotesParams,
  StopRecordingResult,
  ImportRecordingResult,
  StreamCard,
  StreamMergeProposal,
  StreamPage,
  StreamQueryParams,
  SummaryApplyMode,
  TaxonomyOverview,
  TimelineMonth,
  TopicSource,
  TranscriptResponse,
  UndoAuditResult,
  UpdateStateDto,
  WritingStyle,
  WritingStyleItem,
} from "@/types/mote";
import { normalizeTopicList } from "@/types/mote";
import type { StreamExplorerData } from "@/types/explorer";

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

export function isTauriEnv(): boolean {
  return typeof window !== "undefined" && Boolean(window.__TAURI_INTERNALS__);
}

// ============================================================================
// 浏览器预览模式 Mock 懒加载桥（Tauri 生产环境零导入、零 BroadcastChannel）
// ============================================================================

type MockApiModule = typeof import("./mockApi");
let mockApiPromise: Promise<MockApiModule["mockApi"]> | null = null;
let mockAssetUrlResolver: ((rawSrc: string) => string) | null = null;
let mockAudioUrlResolver: ((audioPath: string) => string) | null = null;

function getMockApi(): Promise<MockApiModule["mockApi"]> {
  if (!mockApiPromise) {
    mockApiPromise = import("./mockApi").then((m) => {
      mockAssetUrlResolver = m.resolveMockAssetUrl;
      mockAudioUrlResolver = m.resolveMockAudioUrl;
      return m.mockApi;
    });
  }
  return mockApiPromise;
}

function buildMcpJson(): string {
  return JSON.stringify(
    {
      mcpServers: {
        mote: {
          command: "mote",
          args: ["mcp", "serve"],
        },
      },
    },
    null,
    2,
  );
}

// ============================================================================
// 资产 URL 安全解析（归一化相对路径，拦截越出 Vault 的 `..` 路径穿越）
// ============================================================================

/**
 * 将相对 Vault（或相对于 notes/）的路径规范化并校验绝不越出 Vault 根目录。
 * 返回安全拼接后的绝对路径；若存在路径穿越则返回 null。
 */
function safeJoinVaultPath(
  vaultPath: string,
  rawPath: string,
  baseSubdir: "" | "notes" = "",
): string | null {
  const base = vaultPath.replace(/\\/g, "/").replace(/\/+$/, "");
  if (!base) return null;

  const cleaned = rawPath.replace(/\\/g, "/").trim();
  if (!cleaned || cleaned.includes("\0")) return null;

  // 若传入绝对路径，必须在 base 目录之内且不含 `..` 段
  if (cleaned.startsWith("/")) {
    const parts = cleaned.split("/").filter((seg) => seg.length > 0 && seg !== ".");
    if (parts.includes("..")) return null;
    const normalizedAbs = `/${parts.join("/")}`;
    if (normalizedAbs !== base && !normalizedAbs.startsWith(`${base}/`)) {
      return null;
    }
    return normalizedAbs;
  }

  // 相对路径按段模拟栈归一化，深度不可 < 0（不可越出 Vault 根）
  const stack: string[] = baseSubdir ? [baseSubdir] : [];
  for (const seg of cleaned.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (stack.length === 0) {
        return null;
      }
      stack.pop();
    } else {
      stack.push(seg);
    }
  }
  if (stack.length === 0) return null;
  return `${base}/${stack.join("/")}`;
}

export function resolveAssetUrl(rawSrc: string, vaultPath?: string): string {
  const trimmed = (rawSrc ?? "").trim();
  if (!trimmed) return "";

  const lower = trimmed.toLowerCase();
  if (
    lower.startsWith("http://") ||
    lower.startsWith("https://") ||
    lower.startsWith("blob:")
  ) {
    return trimmed;
  }
  // 仅放行位图 data URL，拒绝 data:text/html / data:image/svg+xml 等潜在主动内容
  if (lower.startsWith("data:")) {
    if (/^data:image\/(?:png|jpe?g|gif|webp|avif|bmp|ico);base64,/i.test(trimmed)) {
      return trimmed;
    }
    return "";
  }
  // 拦截 javascript:/vbscript:/file: 等非预期协议
  if (/^[a-z][a-z0-9+.-]*:/i.test(trimmed)) {
    return "";
  }

  if (!isTauriEnv()) {
    return mockAssetUrlResolver ? mockAssetUrlResolver(trimmed) : trimmed;
  }

  if (!vaultPath) return "";
  // 笔记位于 vault/notes/*.md：
  // - `../assets/...` 或 `./...` 相对于 vault/notes 解析
  // - 其余相对路径相对于 vault 根解析
  const baseSubdir: "" | "notes" =
    trimmed.startsWith("../") || trimmed.startsWith("./") ? "notes" : "";
  const absPath = safeJoinVaultPath(vaultPath, trimmed, baseSubdir);
  if (!absPath) return "";
  return convertFileSrc(absPath);
}

/** 将录音绝对路径或相对 Vault 路径转为 <audio> 可播放的资产 URL */
export function resolveAudioUrl(audioPath: string, vaultPath?: string): string {
  const trimmed = (audioPath ?? "").trim();
  if (!trimmed) return "";

  const lower = trimmed.toLowerCase();
  if (
    lower.startsWith("http://") ||
    lower.startsWith("https://") ||
    lower.startsWith("blob:")
  ) {
    return trimmed;
  }
  if (lower.startsWith("data:audio/")) {
    return trimmed;
  }
  if (/^[a-z][a-z0-9+.-]*:/i.test(trimmed)) {
    return "";
  }

  if (!isTauriEnv()) {
    return mockAudioUrlResolver ? mockAudioUrlResolver(trimmed) : "";
  }

  if (vaultPath) {
    const absPath = safeJoinVaultPath(vaultPath, trimmed, "");
    if (!absPath) return "";
    return convertFileSrc(absPath);
  }

  // 若调用时尚未传入 vaultPath，但后端返回的是绝对路径（如 getNoteTranscript）
  if (
    trimmed.startsWith("/") &&
    !trimmed.includes("..") &&
    !trimmed.includes("\0")
  ) {
    return convertFileSrc(trimmed);
  }
  return "";
}

// ============================================================================
// 异步安全事件订阅（根治 StrictMode / 快速卸载导致的 Tauri listen 监听器泄漏）
// ============================================================================

export function subscribeEvent<T = unknown>(
  eventName: string,
  handler: (payload: T) => void,
  onError?: (err: unknown) => void,
): () => void {
  let disposed = false;
  let unlisten: UnlistenFn | null = null;

  void moteApi
    .listenEvent<T>(eventName, (payload) => {
      if (!disposed) {
        handler(payload);
      }
    })
    .then((fn) => {
      if (disposed) {
        try {
          fn();
        } catch {
          // 忽略卸载后的退订异常
        }
      } else {
        unlisten = fn;
      }
    })
    .catch((err) => {
      console.warn(`[Mote] subscribeEvent("${eventName}") failed:`, err);
      if (!disposed) {
        onError?.(err);
      }
    });

  return () => {
    disposed = true;
    if (unlisten) {
      const fn = unlisten;
      unlisten = null;
      try {
        fn();
      } catch {
        // 忽略退订异常
      }
    }
  };
}

// ============================================================================
// 统一 IPC 接口（与 apps/desktop/src-tauri/src/commands.rs 100% 对齐）
// ============================================================================

export const moteApi = {
  async getAppState(): Promise<AppStateDto> {
    if (isTauriEnv()) {
      return invoke<AppStateDto>("get_app_state");
    }
    return (await getMockApi()).getAppState();
  },

  async listNotes(params?: {
    topic?: string | null;
    topics?: string[] | null;
    tag?: string | null;
    uncategorizedOnly?: boolean | null;
    noteKind?: NoteKind | null;
    limit?: number | null;
    offset?: number | null;
  }): Promise<NoteSummary[]> {
    if (isTauriEnv()) {
      return invoke<NoteSummary[]>("list_notes", {
        topic: params?.topic ?? null,
        topics: params?.topics && params.topics.length > 0 ? params.topics : null,
        tag: params?.tag ?? null,
        uncategorizedOnly: params?.uncategorizedOnly ?? null,
        noteKind: params?.noteKind ?? null,
        limit: params?.limit ?? null,
        offset: params?.offset ?? null,
      });
    }
    return (await getMockApi()).listNotes(params);
  },

  async getNote(id: string): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("get_note", { id });
    }
    return (await getMockApi()).getNote(id);
  },

  async getTrashedNote(id: string): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("get_trashed_note", { id });
    }
    return (await getMockApi()).getTrashedNote(id);
  },

  async createNote(input: {
    body: string;
    title?: string | null;
    topics?: string[] | null;
    tags?: string[] | null;
    summary?: string | null;
    lockTopics?: boolean;
  }): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("create_note", {
        body: input.body,
        title: input.title ?? null,
        topics: input.topics ?? null,
        tags: input.tags ?? null,
        summary: input.summary ?? null,
        lockTopics: input.lockTopics ?? false,
      });
    }
    return (await getMockApi()).createNote(input);
  },

  async updateNoteContent(input: {
    id: string;
    body: string;
    title?: string | null;
    expectedVersion?: number | null;
    revisionSource?: RevisionSource | null;
  }): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("update_note_content", {
        id: input.id,
        body: input.body,
        title: input.title ?? null,
        expectedVersion: input.expectedVersion ?? null,
        revisionSource: input.revisionSource ?? null,
      });
    }
    return (await getMockApi()).updateNoteContent(input);
  },

  async listNoteRevisions(params: {
    noteId: string;
    limit?: number;
  }): Promise<NoteRevisionSummary[]> {
    if (isTauriEnv()) {
      return invoke<NoteRevisionSummary[]>("list_note_revisions", {
        noteId: params.noteId,
        limit: params.limit ?? null,
      });
    }
    return (await getMockApi()).listNoteRevisions(params);
  },

  async getNoteRevisionDetail(revisionId: number): Promise<NoteRevisionDetail | null> {
    if (isTauriEnv()) {
      return invoke<NoteRevisionDetail | null>("get_note_revision_detail", {
        revisionId,
      });
    }
    return (await getMockApi()).getNoteRevisionDetail(revisionId);
  },

  async restoreNoteRevision(params: {
    noteId: string;
    revisionId: number;
    restoreTarget?: "before" | "after";
  }): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("restore_note_revision", {
        noteId: params.noteId,
        revisionId: params.revisionId,
        restoreTarget: params.restoreTarget ?? "after",
      });
    }
    return (await getMockApi()).restoreNoteRevision(params);
  },

  async closeNoteHistorySession(noteId: string): Promise<void> {
    if (isTauriEnv()) {
      await invoke("close_note_history_session", { noteId });
      return;
    }
    await (await getMockApi()).closeNoteHistorySession(noteId);
  },

  async organizeNote(input: {
    id: string;
    title?: string | null;
    topics?: string[] | null;
    tags?: string[] | null;
    summary?: string | null;
    lockTopics?: boolean | null;
    forceOverrideLocked?: boolean | null;
  }): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("organize_note", {
        id: input.id,
        title: input.title ?? null,
        topics: input.topics ?? null,
        tags: input.tags ?? null,
        summary: input.summary ?? null,
        lockTopics: input.lockTopics ?? null,
        forceOverrideLocked: input.forceOverrideLocked ?? null,
      });
    }
    return (await getMockApi()).organizeNote(input);
  },

  async aiOrganizeNote(id: string): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("ai_organize_note", { id });
    }
    return (await getMockApi()).aiOrganizeNote(id);
  },

  async searchNotes(params: SearchNotesParams): Promise<SearchHit[]> {
    if (isTauriEnv()) {
      return invoke<SearchHit[]>("search_notes", {
        query: params.query,
        topic: params.topic ?? null,
        topics: params.topics && params.topics.length > 0 ? params.topics : null,
        softTopics: params.softTopics ?? null,
        tag: params.tag ?? null,
        uncategorizedOnly: params.uncategorizedOnly ?? null,
        hasImage: params.hasImage ?? null,
        hasCode: params.hasCode ?? null,
        hasTodo: params.hasTodo ?? null,
        hasLink: params.hasLink ?? null,
        noteKind: params.noteKind ?? null,
        since: params.since ?? null,
        until: params.until ?? null,
        days: params.days ?? null,
        limit: params.limit ?? null,
        offset: params.offset ?? null,
        mode: params.mode ?? "hybrid",
      });
    }
    return (await getMockApi()).searchNotes(params);
  },

  async askNotes(
    question: string,
    limit = 5,
    topics?: string[] | null,
  ): Promise<AskNotesResponse> {
    const cleanedTopics = topics ? normalizeTopicList(topics).slice(0, 1) : [];
    if (isTauriEnv()) {
      return invoke<AskNotesResponse>("ask_notes", {
        question,
        limit,
        topics: cleanedTopics.length > 0 ? cleanedTopics : null,
      });
    }
    return (await getMockApi()).askNotes(
      question,
      limit,
      cleanedTopics.length > 0 ? cleanedTopics : null,
    );
  },

  async parseNaturalQuery(query: string): Promise<ParsedNaturalQuery> {
    if (isTauriEnv()) {
      return invoke<ParsedNaturalQuery>("parse_natural_query", { query });
    }
    return (await getMockApi()).parseNaturalQuery(query);
  },

  async relatedNotes(id: string, limit = 20): Promise<RelatedNotesResult> {
    if (isTauriEnv()) {
      return invoke<RelatedNotesResult>("related_notes", { id, limit });
    }
    return (await getMockApi()).relatedNotes(id, limit);
  },

  async listTaxonomy(): Promise<TaxonomyOverview> {
    if (isTauriEnv()) {
      return invoke<TaxonomyOverview>("list_taxonomy");
    }
    return (await getMockApi()).listTaxonomy();
  },

  async getStreamExplorer(params?: {
    query?: string | null;
    selectedTopics?: string[] | null;
    includeArchived?: boolean | null;
    since?: string | null;
    until?: string | null;
  }): Promise<StreamExplorerData> {
    const query = params?.query?.trim() ? params.query.trim() : null;
    const selectedTopics =
      params?.selectedTopics && params.selectedTopics.length > 0
        ? params.selectedTopics
        : null;
    const includeArchived =
      typeof params?.includeArchived === "boolean" ? params.includeArchived : null;
    const since = params?.since?.trim() ? params.since.trim() : null;
    const until = params?.until?.trim() ? params.until.trim() : null;
    if (isTauriEnv()) {
      return invoke<StreamExplorerData>("get_stream_explorer", {
        query,
        selectedTopics,
        includeArchived,
        since,
        until,
      });
    }
    return (await getMockApi()).getStreamExplorer({
      query,
      selectedTopics,
      includeArchived,
      since,
      until,
    });
  },

  async auditClassification(): Promise<ClassificationAuditReport> {
    if (isTauriEnv()) {
      return invoke<ClassificationAuditReport>("audit_classification");
    }
    return (await getMockApi()).auditClassification();
  },

  async applyClassificationAudit(params: {
    auditId: string;
    changes: ApplyAuditNoteChange[];
    streamMerges?: StreamMergeProposal[] | null;
  }): Promise<ApplyAuditResult> {
    if (isTauriEnv()) {
      return invoke<ApplyAuditResult>("apply_classification_audit", {
        auditId: params.auditId,
        changes: params.changes,
        streamMerges: params.streamMerges ?? null,
      });
    }
    return (await getMockApi()).applyClassificationAudit(params);
  },

  async undoClassificationAudit(auditId: string): Promise<UndoAuditResult> {
    if (isTauriEnv()) {
      return invoke<UndoAuditResult>("undo_classification_audit", { auditId });
    }
    return (await getMockApi()).undoClassificationAudit(auditId);
  },

  async getClassificationRules(): Promise<ClassificationRules> {
    if (isTauriEnv()) {
      return invoke<ClassificationRules>("get_classification_rules");
    }
    return (await getMockApi()).getClassificationRules();
  },

  async saveClassificationRules(rules: ClassificationRules): Promise<ClassificationRules> {
    if (isTauriEnv()) {
      return invoke<ClassificationRules>("save_classification_rules", { rules });
    }
    return (await getMockApi()).saveClassificationRules(rules);
  },

  async markStreamSource(topic: string, source: TopicSource): Promise<MarkStreamSourceResult> {
    if (isTauriEnv()) {
      return invoke<MarkStreamSourceResult>("mark_stream_source", { topic, source });
    }
    return (await getMockApi()).markStreamSource(topic, source);
  },

  async trashNote(id: string): Promise<NoteSummary> {
    if (isTauriEnv()) {
      return invoke<NoteSummary>("trash_note", { id });
    }
    return (await getMockApi()).trashNote(id);
  },

  async restoreNote(id: string): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("restore_note", { id });
    }
    return (await getMockApi()).restoreNote(id);
  },

  async purgeNote(id: string): Promise<void> {
    if (isTauriEnv()) {
      await invoke("purge_note", { id });
      return;
    }
    await (await getMockApi()).purgeNote(id);
  },

  async restoreNotesBatch(ids: string[]): Promise<number> {
    if (ids.length === 0) return 0;
    if (isTauriEnv()) {
      return invoke<number>("restore_notes_batch", { ids });
    }
    return (await getMockApi()).restoreNotesBatch(ids);
  },

  async purgeNotesBatch(ids: string[]): Promise<number> {
    if (ids.length === 0) return 0;
    if (isTauriEnv()) {
      return invoke<number>("purge_notes_batch", { ids });
    }
    return (await getMockApi()).purgeNotesBatch(ids);
  },

  async emptyTrash(): Promise<number> {
    if (isTauriEnv()) {
      return invoke<number>("empty_trash");
    }
    return (await getMockApi()).emptyTrash();
  },

  async saveAttachment(input: {
    noteId: string;
    filename: string;
    base64Data: string;
  }): Promise<SaveAttachmentResult> {
    if (isTauriEnv()) {
      return invoke<SaveAttachmentResult>("save_attachment", {
        noteId: input.noteId,
        filename: input.filename,
        base64Data: input.base64Data,
      });
    }
    return (await getMockApi()).saveAttachment(input);
  },

  async getConfig(): Promise<GlobalConfig> {
    if (isTauriEnv()) {
      return invoke<GlobalConfig>("get_config");
    }
    return (await getMockApi()).getConfig();
  },

  async saveConfig(config: GlobalConfig): Promise<GlobalConfig> {
    if (isTauriEnv()) {
      return invoke<GlobalConfig>("save_config", { config });
    }
    return (await getMockApi()).saveConfig(config);
  },

  async getEcosystemStatus(): Promise<EcosystemStatus> {
    if (isTauriEnv()) {
      const res = await invoke<EcosystemStatus>("get_ecosystem_status");
      return {
        ...res,
        mcp_json: res.mcp_json ?? res.mcp_config_json ?? buildMcpJson(),
        skill_paths:
          res.skill_paths ?? (res.skill_path ? [res.skill_path] : []),
      };
    }
    return (await getMockApi()).getEcosystemStatus();
  },

  async installSkill(target?: string | null): Promise<InstallSkillResult> {
    if (isTauriEnv()) {
      return invoke<InstallSkillResult>("install_skill", {
        target: target ?? null,
      });
    }
    return (await getMockApi()).installSkill(target);
  },

  async getModelStatus(): Promise<ModelPresetsSnapshot> {
    if (isTauriEnv()) {
      return invoke<ModelPresetsSnapshot>("get_model_status");
    }
    return (await getMockApi()).getModelStatus();
  },

  async downloadModel(
    preset: EmbeddingPreset,
    hfEndpoint?: string | null,
  ): Promise<ModelPresetsSnapshot> {
    if (isTauriEnv()) {
      return invoke<ModelPresetsSnapshot>("download_model", {
        preset,
        hfEndpoint: hfEndpoint ?? null,
      });
    }
    return (await getMockApi()).downloadModel(preset, hfEndpoint);
  },

  async deleteModel(preset: EmbeddingPreset): Promise<ModelPresetsSnapshot> {
    if (isTauriEnv()) {
      return invoke<ModelPresetsSnapshot>("delete_model", { preset });
    }
    return (await getMockApi()).deleteModel(preset);
  },

  async listStream(params: StreamQueryParams = {}): Promise<StreamPage> {
    if (isTauriEnv()) {
      return invoke<StreamPage>("list_stream", {
        topic: params.topic ?? null,
        topics: params.topics && params.topics.length > 0 ? params.topics : null,
        tag: params.tag ?? null,
        query: params.query ?? null,
        hasImage: params.hasImage ?? null,
        hasCode: params.hasCode ?? null,
        hasTodo: params.hasTodo ?? null,
        hasLink: params.hasLink ?? null,
        noteKind: params.noteKind ?? null,
        uncategorizedOnly: params.uncategorizedOnly ?? false,
        inTrash: params.inTrash ?? false,
        beforeCreatedAt: params.beforeCreatedAt ?? null,
        beforeId: params.beforeId ?? null,
        afterCreatedAt: params.afterCreatedAt ?? null,
        afterId: params.afterId ?? null,
        anchorMonth: params.anchorMonth ?? null,
        limit: params.limit ?? 40,
      });
    }
    return (await getMockApi()).listStream(params);
  },

  async getStreamCardsByIds(ids: string[]): Promise<StreamCard[]> {
    const cleaned = Array.from(new Set(ids.map((id) => id.trim()).filter(Boolean)));
    if (cleaned.length === 0) return [];
    if (isTauriEnv()) {
      return invoke<StreamCard[]>("get_stream_cards_by_ids", { ids: cleaned });
    }
    return (await getMockApi()).getStreamCardsByIds(cleaned);
  },

  async getNoteCreatedAt(id: string): Promise<string | null> {
    if (isTauriEnv()) {
      return invoke<string | null>("get_note_created_at", { id });
    }
    return (await getMockApi()).getNoteCreatedAt(id);
  },

  async listTimelineMonths(params: StreamQueryParams = {}): Promise<TimelineMonth[]> {
    if (isTauriEnv()) {
      return invoke<TimelineMonth[]>("list_timeline_months", {
        topic: params.topic ?? null,
        topics: params.topics && params.topics.length > 0 ? params.topics : null,
        tag: params.tag ?? null,
        query: params.query ?? null,
        hasImage: params.hasImage ?? null,
        hasCode: params.hasCode ?? null,
        hasTodo: params.hasTodo ?? null,
        hasLink: params.hasLink ?? null,
        noteKind: params.noteKind ?? null,
        uncategorizedOnly: params.uncategorizedOnly ?? false,
        inTrash: params.inTrash ?? false,
      });
    }
    return (await getMockApi()).listTimelineMonths(params);
  },

  async touchNote(id: string): Promise<void> {
    if (isTauriEnv()) {
      await invoke("touch_note", { id });
      return;
    }
    await (await getMockApi()).touchNote(id);
  },

  async mergeNotes(targetId: string, sourceId: string): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("merge_notes", { targetId, sourceId });
    }
    return (await getMockApi()).mergeNotes(targetId, sourceId);
  },

  async splitNote(id: string, firstBody: string, secondBody: string): Promise<[Note, Note]> {
    if (isTauriEnv()) {
      return invoke<[Note, Note]>("split_note", { id, firstBody, secondBody });
    }
    return (await getMockApi()).splitNote(id, firstBody, secondBody);
  },

  async updatePinnedStreams(streams: string[]): Promise<GlobalConfig> {
    if (isTauriEnv()) {
      return invoke<GlobalConfig>("update_pinned_streams", { streams });
    }
    return (await getMockApi()).updatePinnedStreams(streams);
  },

  async deleteStream(
    name: string,
  ): Promise<{ config: GlobalConfig; updated_notes: number }> {
    const trimmed = name.trim();
    if (isTauriEnv()) {
      return invoke<{ config: GlobalConfig; updated_notes: number }>("delete_stream", {
        name: trimmed,
      });
    }
    return (await getMockApi()).deleteStream(trimmed);
  },

  async renameStream(
    fromName: string,
    toName: string,
  ): Promise<{ config: GlobalConfig; updated_notes: number }> {
    const from = fromName.trim();
    const to = toName.trim();
    if (isTauriEnv()) {
      return invoke<{ config: GlobalConfig; updated_notes: number }>("rename_stream", {
        fromName: from,
        toName: to,
      });
    }
    return (await getMockApi()).renameStream(from, to);
  },

  async revealNoteInFinder(id: string, inTrash = false): Promise<void> {
    if (isTauriEnv()) {
      await invoke<void>("reveal_note_in_finder", { id, inTrash });
      return;
    }
    await (await getMockApi()).revealNoteInFinder(id, inTrash);
  },

  async exportNoteToDocx(params: {
    noteId?: string | null;
    title?: string | null;
    body?: string | null;
    revealInFinder?: boolean;
    exportScope?: "generated" | "notes" | "all";
    templateId?: string | null;
  }): Promise<ExportDocxResult> {
    if (isTauriEnv()) {
      return invoke<ExportDocxResult>("export_note_to_docx", {
        noteId: params.noteId ?? null,
        title: params.title ?? null,
        body: params.body ?? null,
        revealInFinder: params.revealInFinder ?? true,
        exportScope: params.exportScope ?? "all",
        templateId: params.templateId ?? null,
      });
    }
    return (await getMockApi()).exportNoteToDocx(params);
  },

  async testLlmConnection(params: {
    baseUrl: string;
    apiKey?: string | null;
    model: string;
  }): Promise<LlmConnectionTestResult> {
    if (isTauriEnv()) {
      return invoke<LlmConnectionTestResult>("test_llm_connection", {
        baseUrl: params.baseUrl,
        apiKey: params.apiKey ?? null,
        model: params.model,
      });
    }
    return (await getMockApi()).testLlmConnection(params);
  },

  async fetchLlmModels(params: {
    baseUrl: string;
    apiKey?: string | null;
  }): Promise<string[]> {
    if (isTauriEnv()) {
      return invoke<string[]>("fetch_llm_models", {
        baseUrl: params.baseUrl,
        apiKey: params.apiKey ?? null,
      });
    }
    return (await getMockApi()).fetchLlmModels(params);
  },

  async hideQuickCapture(): Promise<void> {
    if (isTauriEnv()) {
      await invoke("hide_quick_capture");
      return;
    }
    await (await getMockApi()).hideQuickCapture();
  },

  async getAsrModelStatus(): Promise<AsrModelStatus> {
    if (isTauriEnv()) {
      return invoke<AsrModelStatus>("get_asr_model_status");
    }
    return (await getMockApi()).getAsrModelStatus();
  },

  async downloadAsrModel(): Promise<AsrModelStatus> {
    if (isTauriEnv()) {
      return invoke<AsrModelStatus>("download_asr_model");
    }
    return (await getMockApi()).downloadAsrModel();
  },

  async deleteAsrModel(): Promise<AsrModelStatus> {
    if (isTauriEnv()) {
      return invoke<AsrModelStatus>("delete_asr_model");
    }
    return (await getMockApi()).deleteAsrModel();
  },

  async getAsrPresetsSnapshot(): Promise<AsrPresetsSnapshot> {
    if (isTauriEnv()) {
      return invoke<AsrPresetsSnapshot>("get_asr_presets_snapshot");
    }
    return (await getMockApi()).getAsrPresetsSnapshot();
  },

  async downloadAsrPreset(params: {
    preset: AsrPreset;
    force?: boolean;
  }): Promise<AsrDownloadAndCheckResult> {
    if (isTauriEnv()) {
      return invoke<AsrDownloadAndCheckResult>("download_asr_preset", {
        preset: params.preset,
        force: params.force ?? false,
      });
    }
    return (await getMockApi()).downloadAsrPreset(params);
  },

  async deleteAsrPreset(preset: AsrPreset): Promise<AsrPresetsSnapshot> {
    if (isTauriEnv()) {
      return invoke<AsrPresetsSnapshot>("delete_asr_preset", { preset });
    }
    return (await getMockApi()).deleteAsrPreset(preset);
  },

  async smokeTestAsrPreset(preset: AsrPreset): Promise<AsrSmokeTestResult> {
    if (isTauriEnv()) {
      return invoke<AsrSmokeTestResult>("smoke_test_asr_preset", { preset });
    }
    return (await getMockApi()).smokeTestAsrPreset(preset);
  },

  async testAsrApiConnection(params: {
    baseUrl: string;
    apiKey?: string | null;
    model: string;
  }): Promise<AsrConnectionTestResult> {
    if (isTauriEnv()) {
      return invoke<AsrConnectionTestResult>("test_asr_api_connection", {
        baseUrl: params.baseUrl,
        apiKey: params.apiKey ?? null,
        model: params.model,
      });
    }
    return (await getMockApi()).testAsrApiConnection(params);
  },

  async retranscribeNoteRecording(params: {
    noteId: string;
    recordingId: string;
    presetOverride?: AsrPreset | null;
  }): Promise<TranscriptResponse> {
    if (isTauriEnv()) {
      return invoke<TranscriptResponse>("retranscribe_note_recording", {
        noteId: params.noteId,
        recordingId: params.recordingId,
        presetOverride: params.presetOverride ?? null,
      });
    }
    return (await getMockApi()).retranscribeNoteRecording(params);
  },

  async cancelRetranscribeNoteRecording(params: {
    noteId: string;
    recordingId: string;
  }): Promise<boolean> {
    if (isTauriEnv()) {
      return invoke<boolean>("cancel_retranscribe_note_recording", {
        noteId: params.noteId,
        recordingId: params.recordingId,
      });
    }
    return (await getMockApi()).cancelRetranscribeNoteRecording(params);
  },

  async checkAudioPermissions(): Promise<AudioPermissionStatus> {
    if (isTauriEnv()) {
      return invoke<AudioPermissionStatus>("check_audio_permissions");
    }
    return (await getMockApi()).checkAudioPermissions();
  },

  async startCardRecording(params: {
    noteId: string;
    captureMic: boolean;
    captureSystem: boolean;
  }): Promise<ActiveRecordingState> {
    if (isTauriEnv()) {
      return invoke<ActiveRecordingState>("start_card_recording", {
        noteId: params.noteId,
        captureMic: params.captureMic,
        captureSystem: params.captureSystem,
      });
    }
    return (await getMockApi()).startCardRecording(params);
  },

  async pauseCardRecording(): Promise<ActiveRecordingState> {
    if (isTauriEnv()) {
      return invoke<ActiveRecordingState>("pause_card_recording");
    }
    return (await getMockApi()).pauseCardRecording();
  },

  async resumeCardRecording(): Promise<ActiveRecordingState> {
    if (isTauriEnv()) {
      return invoke<ActiveRecordingState>("resume_card_recording");
    }
    return (await getMockApi()).resumeCardRecording();
  },

  async stopCardRecording(): Promise<StopRecordingResult> {
    if (isTauriEnv()) {
      return invoke<StopRecordingResult>("stop_card_recording");
    }
    return (await getMockApi()).stopCardRecording();
  },

  async getActiveRecordingState(): Promise<ActiveRecordingState | null> {
    if (isTauriEnv()) {
      return invoke<ActiveRecordingState | null>("get_active_recording_state");
    }
    return (await getMockApi()).getActiveRecordingState();
  },

  async getNoteTranscript(params: {
    noteId: string;
    recordingId: string;
  }): Promise<TranscriptResponse> {
    if (isTauriEnv()) {
      return invoke<TranscriptResponse>("get_note_transcript", {
        noteId: params.noteId,
        recordingId: params.recordingId,
      });
    }
    return (await getMockApi()).getNoteTranscript(params);
  },

  async deleteNoteRecording(params: {
    noteId: string;
    recordingId: string;
  }): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("delete_note_recording", {
        noteId: params.noteId,
        recordingId: params.recordingId,
      });
    }
    return (await getMockApi()).deleteNoteRecording(params);
  },

  async pickAudioFile(): Promise<string | null> {
    if (isTauriEnv()) {
      return invoke<string | null>("pick_audio_file");
    }
    return (await getMockApi()).pickAudioFile();
  },

  async importNoteRecording(params: {
    noteId: string;
    sourcePath: string;
  }): Promise<ImportRecordingResult> {
    if (isTauriEnv()) {
      return invoke<ImportRecordingResult>("import_note_recording", {
        noteId: params.noteId,
        sourcePath: params.sourcePath,
      });
    }
    return (await getMockApi()).importNoteRecording(params);
  },

  async listMeetingTemplates(): Promise<MeetingTemplate[]> {
    if (isTauriEnv()) {
      return invoke<MeetingTemplate[]>("list_meeting_templates");
    }
    return (await getMockApi()).listMeetingTemplates();
  },

  async saveMeetingTemplate(input: SaveTemplateInput): Promise<MeetingTemplate> {
    if (isTauriEnv()) {
      return invoke<MeetingTemplate>("save_meeting_template", { input });
    }
    return (await getMockApi()).saveMeetingTemplate(input);
  },

  async deleteMeetingTemplate(id: string): Promise<MeetingTemplate[]> {
    if (isTauriEnv()) {
      return invoke<MeetingTemplate[]>("delete_meeting_template", { id });
    }
    return (await getMockApi()).deleteMeetingTemplate(id);
  },

  async resetBuiltinTemplate(id: string): Promise<MeetingTemplate> {
    if (isTauriEnv()) {
      return invoke<MeetingTemplate>("reset_builtin_template", { id });
    }
    return (await getMockApi()).resetBuiltinTemplate(id);
  },

  async extractSampleDocumentText(params: {
    filename: string;
    base64Data: string;
  }): Promise<ExtractedSampleDocument> {
    if (isTauriEnv()) {
      return invoke<ExtractedSampleDocument>("extract_sample_document_text", {
        filename: params.filename,
        base64Data: params.base64Data,
      });
    }
    return (await getMockApi()).extractSampleDocumentText(params);
  },

  async distillTemplateFromSample(params: {
    sampleText: string;
    filenameHint?: string | null;
    headerText?: string | null;
    footerText?: string | null;
    docxLayout?: DocxTemplateLayout | null;
  }): Promise<DistilledTemplateDraft> {
    if (isTauriEnv()) {
      return invoke<DistilledTemplateDraft>("distill_template_from_sample", {
        sampleText: params.sampleText,
        filenameHint: params.filenameHint ?? null,
        headerText: params.headerText ?? null,
        footerText: params.footerText ?? null,
        docxLayout: params.docxLayout ?? null,
      });
    }
    return (await getMockApi()).distillTemplateFromSample(params);
  },

  async generateMeetingSummary(params: {
    noteId: string;
    recordingId: string;
    templateId: string;
    applyMode?: SummaryApplyMode | null;
    writingStyle?: WritingStyle | null;
    includeUserNotes?: boolean;
  }): Promise<Note> {
    if (isTauriEnv()) {
      return invoke<Note>("generate_meeting_summary", {
        noteId: params.noteId,
        recordingId: params.recordingId,
        templateId: params.templateId,
        applyMode: params.applyMode ?? "replace-summary-block",
        writingStyle: params.writingStyle ?? null,
        includeUserNotes: params.includeUserNotes ?? true,
      });
    }
    return (await getMockApi()).generateMeetingSummary(params);
  },

  async listLearnedPreferences(): Promise<LearnedPreference[]> {
    if (isTauriEnv()) {
      return invoke<LearnedPreference[]>("list_learned_preferences");
    }
    return (await getMockApi()).listLearnedPreferences();
  },

  async listWritingStyles(): Promise<WritingStyleItem[]> {
    if (isTauriEnv()) {
      return invoke<WritingStyleItem[]>("list_writing_styles");
    }
    return (await getMockApi()).listWritingStyles();
  },

  async saveWritingStyle(input: SaveWritingStyleInput): Promise<WritingStyleItem> {
    if (isTauriEnv()) {
      return invoke<WritingStyleItem>("save_writing_style", { input });
    }
    return (await getMockApi()).saveWritingStyle(input);
  },

  async deleteWritingStyle(id: string): Promise<WritingStyleItem[]> {
    if (isTauriEnv()) {
      return invoke<WritingStyleItem[]>("delete_writing_style", { id });
    }
    return (await getMockApi()).deleteWritingStyle(id);
  },

  async resetBuiltinWritingStyle(id: string): Promise<WritingStyleItem> {
    if (isTauriEnv()) {
      return invoke<WritingStyleItem>("reset_builtin_writing_style", { id });
    }
    return (await getMockApi()).resetBuiltinWritingStyle(id);
  },

  async confirmLearnedPreference(id: string): Promise<LearnedPreference[]> {
    if (isTauriEnv()) {
      return invoke<LearnedPreference[]>("confirm_learned_preference", { id });
    }
    return (await getMockApi()).confirmLearnedPreference(id);
  },

  async deleteLearnedPreference(id: string): Promise<LearnedPreference[]> {
    if (isTauriEnv()) {
      return invoke<LearnedPreference[]>("delete_learned_preference", { id });
    }
    return (await getMockApi()).deleteLearnedPreference(id);
  },

  async clearLearnedPreferences(): Promise<void> {
    if (isTauriEnv()) {
      await invoke<void>("clear_learned_preferences");
      return;
    }
    await (await getMockApi()).clearLearnedPreferences();
  },

  async getAppInfo(): Promise<AppInfoDto> {
    if (isTauriEnv()) {
      return invoke<AppInfoDto>("get_app_info");
    }
    return (await getMockApi()).getAppInfo();
  },

  async getUpdateState(): Promise<UpdateStateDto> {
    if (isTauriEnv()) {
      return invoke<UpdateStateDto>("get_update_state");
    }
    return (await getMockApi()).getUpdateState();
  },

  async checkForUpdates(manual = true): Promise<UpdateStateDto> {
    if (isTauriEnv()) {
      return invoke<UpdateStateDto>("check_for_updates", { manual });
    }
    return (await getMockApi()).checkForUpdates(manual);
  },

  async downloadUpdate(): Promise<UpdateStateDto> {
    if (isTauriEnv()) {
      return invoke<UpdateStateDto>("download_update");
    }
    return (await getMockApi()).downloadUpdate();
  },

  async installUpdateAndRestart(): Promise<void> {
    if (isTauriEnv()) {
      return invoke<void>("install_update_and_restart");
    }
    return (await getMockApi()).installUpdateAndRestart();
  },

  async openReleasePage(url?: string | null): Promise<void> {
    if (isTauriEnv()) {
      return invoke<void>("open_release_page", { url: url ?? null });
    }
    return (await getMockApi()).openReleasePage(url);
  },

  async listenEvent<T = unknown>(
    eventName: string,
    handler: (payload: T) => void,
  ): Promise<UnlistenFn> {
    if (isTauriEnv()) {
      return listen<T>(eventName, (event) => handler(event.payload));
    }
    return (await getMockApi()).listenEvent(eventName, handler);
  },
};
