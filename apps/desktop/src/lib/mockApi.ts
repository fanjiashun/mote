import type { UnlistenFn } from "@tauri-apps/api/event";
import {
  INITIAL_MOCK_CONFIG,
  INITIAL_MOCK_NOTES,
  INITIAL_MOCK_TRASH,
  MOCK_ASSETS,
} from "@/lib/mockData";
import { stripMarkdownPreview } from "@/lib/ime";
import type {
  ActiveRecordingState,
  AppInfoDto,
  ApplyAuditNoteChange,
  ApplyAuditResult,
  AppStateDto,
  AskNotesResponse,
  AsrConnectionTestResult,
  AsrDownloadAndCheckResult,
  AsrDownloadProgress,
  AsrModelStatus,
  AsrPreset,
  AsrPresetsSnapshot,
  AsrSmokeTestResult,
  AudioPermissionStatus,
  ClassificationAuditReport,
  ClassificationRules,
  EcosystemStatus,
  EmbeddingPreset,
  GlobalConfig,
  InstallSkillResult,
  LlmConnectionTestResult,
  MarkStreamSourceResult,
  MeetingTemplate,
  ModelDownloadProgress,
  ModelPresetsSnapshot,
  Note,
  NoteKind,
  NoteSummary,
  ParsedNaturalQuery,
  RecordingMeta,
  RelatedNote,
  RelatedNotesResult,
  SaveAttachmentResult,
  SaveTemplateInput,
  SearchHit,
  SearchNotesParams,
  StopRecordingResult,
  StreamCard,
  StreamMergeProposal,
  StreamPage,
  StreamQueryParams,
  SummaryApplyMode,
  TaxonomyOverview,
  TimelineMonth,
  TopicInfo,
  TranscriptResponse,
  TranscriptSegment,
  UndoAuditResult,
  UpdateStateDto,
} from "@/types/mote";
import { normalizeTopicList } from "@/types/mote";
import type {
  StreamExplorerData,
  StreamExplorerNode,
  TimelineElevationPoint,
} from "@/types/explorer";

// ============================================================================
// Mock 内存数据库（仅浏览器预览模式按需动态加载，Tauri 生产环境零打包/零内存开销）
// ============================================================================

const mockNotes: Note[] = INITIAL_MOCK_NOTES.map((n) => ({
  ...n,
  meta: { ...n.meta, topics: [...n.meta.topics], tags: [...n.meta.tags] },
}));

const mockTrash: Note[] = INITIAL_MOCK_TRASH.map((n) => ({
  ...n,
  meta: { ...n.meta, topics: [...n.meta.topics], tags: [...n.meta.tags] },
}));

let mockConfig: GlobalConfig = { ...INITIAL_MOCK_CONFIG };
let mockSkillInstalled = true;
const mockAssetStore: Record<string, string> = { ...MOCK_ASSETS };
const mockTouchStore: Record<string, { last_touched_at: string; touch_count: number }> = {};
const mockEventListeners = new Map<string, Set<(payload: unknown) => void>>();
const MOCK_APP_VERSION = "dev-mock";
let mockLastAuditUndo: {
  auditId: string;
  entries: Array<{ note_id: string; old_topics: string[]; new_topics: string[] }>;
} | null = null;

const mockAudioBlobUrls: Record<string, string> = {};
const mockTranscriptStore: Record<string, TranscriptSegment[]> = {};
const mockAsrDownloadedPresets: Record<string, boolean> = {
  "sense-voice-small-int8": false,
  "fun-asr-nano-2512-int8": false,
};
let mockActiveRecording: ActiveRecordingState | null = null;
let mockRecordingTimer: ReturnType<typeof setInterval> | null = null;
let mockRecordingSegments: TranscriptSegment[] = [];
let mockUpdateState: UpdateStateDto = {
  status: "idle",
  current_version: MOCK_APP_VERSION,
  available: null,
  downloaded_bytes: 0,
  total_bytes: null,
  progress_percent: null,
  last_checked_at: null,
  error: null,
  manual: false,
};

export function resolveMockAssetUrl(rawSrc: string): string {
  if (mockAssetStore[rawSrc]) return mockAssetStore[rawSrc];
  const normalized = rawSrc.startsWith("assets/") ? `../${rawSrc}` : rawSrc;
  if (mockAssetStore[normalized]) return mockAssetStore[normalized];
  return rawSrc;
}

export function resolveMockAudioUrl(audioPath: string): string {
  return mockAudioBlobUrls[audioPath] ?? "";
}

const broadcast =
  typeof BroadcastChannel !== "undefined"
    ? new BroadcastChannel("mote-preview-sync")
    : null;

function emitMockEvent(name: string, payload?: unknown): void {
  mockEventListeners.get(name)?.forEach((fn) => fn(payload));
  broadcast?.postMessage({ name, payload });
}

broadcast?.addEventListener("message", (evt) => {
  const data = evt.data as { name?: string; payload?: unknown } | undefined;
  if (data?.name) {
    mockEventListeners.get(data.name)?.forEach((fn) => fn(data.payload));
  }
});

function computeMockPatina(lastTouchedIso: string): number {
  const days = (Date.now() - new Date(lastTouchedIso).getTime()) / (24 * 60 * 60 * 1000);
  if (days < 3) return 0;
  if (days < 14) return 1;
  if (days < 60) return 2;
  return 3;
}

function toSummary(note: Note): NoteSummary {
  const m = note.meta;
  return {
    id: m.id,
    title: m.title,
    title_source: m.title_source,
    summary: m.summary,
    created_at: m.created_at,
    updated_at: m.updated_at,
    deleted_at: m.deleted_at ?? null,
    version: m.version,
    topics: [...m.topics],
    topics_locked: m.topics_locked,
    tags: [...m.tags],
    has_image: m.has_image,
    has_code: m.has_code,
    has_todo: m.has_todo,
    has_link: m.has_link,
    has_audio: Boolean(m.has_audio || (m.recordings && m.recordings.length > 0)),
    note_kind:
      m.note_kind ??
      (m.has_audio || (m.recordings && m.recordings.length > 0) ? "meeting" : "note"),
    recording_count: m.recordings?.length ?? 0,
  };
}

function buildMockStreamCards(params: StreamQueryParams): StreamCard[] {
  const source = params.inTrash ? mockTrash : mockNotes;
  const q = (params.query ?? "").trim().toLowerCase();
  const requiredTopics = normalizeTopicList([...(params.topics ?? []), params.topic]);
  return [...source]
    .sort((a, b) => {
      const cmp = b.meta.created_at.localeCompare(a.meta.created_at);
      return cmp !== 0 ? cmp : b.meta.id.localeCompare(a.meta.id);
    })
    .filter((n) => {
      if (
        requiredTopics.length > 0 &&
        !requiredTopics.every((tp) => n.meta.topics.includes(tp))
      ) {
        return false;
      }
      if (
        params.tag &&
        !n.meta.tags.some((t) => t.toLowerCase() === params.tag!.toLowerCase())
      ) {
        return false;
      }
      if (params.uncategorizedOnly && n.meta.topics.length > 0) return false;
      if (params.hasImage != null && n.meta.has_image !== params.hasImage) return false;
      if (params.hasCode != null && n.meta.has_code !== params.hasCode) return false;
      if (params.hasTodo != null && n.meta.has_todo !== params.hasTodo) return false;
      if (params.hasLink != null && n.meta.has_link !== params.hasLink) return false;
      if (params.noteKind) {
        const effectiveKind: NoteKind =
          n.meta.note_kind ??
          (n.meta.has_audio || (n.meta.recordings && n.meta.recordings.length > 0)
            ? "meeting"
            : "note");
        if (effectiveKind !== params.noteKind) return false;
      }
      if (q) {
        const hay =
          `${n.meta.title}\n${n.body}\n${n.meta.topics.join(" ")}\n${n.meta.tags.join(" ")}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    })
    .map((n) => {
      const touch = mockTouchStore[n.meta.id];
      const lastTouched = touch?.last_touched_at ?? n.meta.updated_at;
      return {
        note: toSummary(n),
        body: n.body,
        last_touched_at: lastTouched,
        touch_count: touch?.touch_count ?? 0,
        patina_level: computeMockPatina(lastTouched),
      };
    });
}

function generateNoteId(): string {
  const d = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  const datePart = `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}`;
  const timePart = `${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
  const rand = Math.random().toString(36).slice(2, 6);
  return `${datePart}-${timePart}-${rand}`;
}

function extractBodyFeatures(body: string) {
  const lines = body
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  const firstMeaningful =
    lines.find((l) => !l.startsWith("![") && !l.startsWith("```") && !l.startsWith("#")) ??
    lines[0] ??
    "无标题笔记";
  const cleanedFirst = firstMeaningful
    .replace(/^#{1,6}\s+/, "")
    .replace(/^[-*+]\s+(\[[ xX]\]\s+)?/, "");
  const autoTitle = cleanedFirst.slice(0, 36) || "无标题笔记";

  const plain = stripMarkdownPreview(body);
  const summary = plain.slice(0, 96);

  const tagMatches = Array.from(body.matchAll(/(?:^|\s)#([\p{L}\p{N}_-]{1,24})/gu)).map(
    (m) => m[1],
  );
  const tags = Array.from(new Set(tagMatches));

  return {
    autoTitle,
    summary,
    tags,
    has_image: /!\[[^\]]*\]\([^)]+\)/.test(body),
    has_code: /```[\s\S]*?```|`[^`\n]+`/.test(body),
    has_todo: /^\s*[-*+]\s+\[[ xX]\]\s+/m.test(body),
    has_link: /https?:\/\/[^\s)]+|\[[^\]]+\]\(https?:\/\/[^)]+\)/.test(body),
  };
}

function inferTopicsFromText(text: string): string[] {
  const lower = text.toLowerCase();
  const rules: Array<[string, string[]]> = [
    ["产品设计", ["产品", "设计", "极简", "信息架构", "spotlight", "笔记", "体验"]],
    ["工程架构", ["rust", "sqlite", "fts5", "wal", "架构", "性能", "代码", "tauri", "api"]],
    ["AI 与 Agent", ["ai", "llm", "mcp", "skill", "agent", "embedding", "向量", "模型"]],
    ["交互体验", ["动效", "快捷键", "ime", "聚焦", "折叠", "窗口", "交互"]],
    ["日常计划", ["待办", "清单", "计划", "本周", "会议", "todo"]],
  ];
  const matched: string[] = [];
  for (const [topic, keywords] of rules) {
    if (keywords.some((kw) => lower.includes(kw))) {
      matched.push(topic);
      break;
    }
  }
  return matched;
}

function computeTaxonomy(): TaxonomyOverview {
  const activeCutoff =
    Date.now() - (mockConfig.active_topic_days || 30) * 24 * 60 * 60 * 1000;
  const topicMap = new Map<string, { count: number; latest: string | null }>();
  const tagMap = new Map<string, number>();
  let uncategorized = 0;

  for (const note of mockNotes) {
    if (note.meta.topics.length === 0) uncategorized += 1;
    for (const topic of note.meta.topics) {
      const prev = topicMap.get(topic);
      if (!prev) {
        topicMap.set(topic, { count: 1, latest: note.meta.updated_at });
      } else {
        prev.count += 1;
        if (!prev.latest || note.meta.updated_at > prev.latest) {
          prev.latest = note.meta.updated_at;
        }
      }
    }
    for (const tag of note.meta.tags) {
      tagMap.set(tag, (tagMap.get(tag) ?? 0) + 1);
    }
  }

  const active_topics: TopicInfo[] = [];
  const archived_topics: TopicInfo[] = [];

  for (const [name, info] of topicMap.entries()) {
    const latestMs = info.latest ? new Date(info.latest).getTime() : 0;
    const isActive = latestMs >= activeCutoff;
    const item: TopicInfo = {
      name,
      note_count: info.count,
      last_updated: info.latest,
      active: isActive,
    };
    if (isActive) {
      active_topics.push(item);
    } else {
      archived_topics.push(item);
    }
  }

  active_topics.sort((a, b) => (b.last_updated ?? "").localeCompare(a.last_updated ?? ""));
  archived_topics.sort((a, b) => (b.last_updated ?? "").localeCompare(a.last_updated ?? ""));

  const top_tags = Array.from(tagMap.entries())
    .sort((a, b) => b[1] - a[1])
    .slice(0, 12);

  return {
    active_topics,
    archived_topics,
    top_tags,
    total_notes: mockNotes.length,
    uncategorized_count: uncategorized,
    correction_count: mockNotes.filter((n) => n.meta.topics_locked).length,
  };
}

function buildSnippet(note: Note, terms: string[]): { snippet: string; matchLine: number | null } {
  const lines = note.body.split(/\r?\n/);
  if (terms.length > 0) {
    for (let idx = 0; idx < lines.length; idx += 1) {
      const line = lines[idx];
      const lower = line.toLowerCase();
      if (terms.some((t) => lower.includes(t))) {
        return {
          snippet: stripMarkdownPreview(line).slice(0, 110) || note.meta.summary,
          matchLine: idx + 1,
        };
      }
    }
  }
  return {
    snippet: note.meta.summary || stripMarkdownPreview(note.body).slice(0, 110),
    matchLine: lines.length > 0 ? 1 : null,
  };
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

function hasMockRemoteAsrConfig(): boolean {
  return Boolean(mockConfig.asr_api_base_url?.trim() && mockConfig.asr_api_model?.trim());
}

function isMockActiveAsrReady(): boolean {
  const preset = mockConfig.asr_preset ?? "sense-voice-small-int8";
  if (preset === "remote-api") return hasMockRemoteAsrConfig();
  if (preset === "disabled") return false;
  return Boolean(mockAsrDownloadedPresets[preset]);
}

function buildMockAsrPresetsSnapshot(): AsrPresetsSnapshot {
  const activePreset = mockConfig.asr_preset ?? "sense-voice-small-int8";
  const svDownloaded = Boolean(mockAsrDownloadedPresets["sense-voice-small-int8"]);
  const funDownloaded = Boolean(mockAsrDownloadedPresets["fun-asr-nano-2512-int8"]);
  const remoteConfigured = hasMockRemoteAsrConfig();
  return {
    active_preset: activePreset,
    hardware: {
      arch: "arm64",
      cpu_brand: "Apple M-series (预览模式)",
      physical_cores: 10,
      total_memory_gb: 24,
      available_memory_gb: 14.5,
      disk_free_gb: 120.4,
    },
    remote_configured: remoteConfigured,
    cache_dir: "~/.config/mote/models",
    hf_endpoint: mockConfig.hf_endpoint ?? "https://huggingface.co",
    onnx_compiled: true,
    presets: [
      {
        preset: "sense-voice-small-int8",
        display_name: "SenseVoice-Small (INT8)",
        badge: "本地轻量 · 极速推荐",
        approx_size_mb: 230,
        description:
          "纯离线极速中英混说语音识别，含 Silero VAD v5 双轨切句，低内存占用，空闲 60s 自动卸载。",
        downloaded: svDownloaded,
        local_size_bytes: svDownloaded ? 241_172_480 : null,
        loaded: svDownloaded && activePreset === "sense-voice-small-int8",
        cache_dir: "~/.config/mote/models/sense-voice-small-int8",
        files: [
          { remote_path: "silero_vad.onnx", local_name: "silero_vad.onnx", required: true },
          { remote_path: "model.int8.onnx", local_name: "model.int8.onnx", required: true },
          { remote_path: "tokens.txt", local_name: "tokens.txt", required: true },
        ],
        hardware_check: {
          level: "recommended",
          can_download: true,
          requires_confirmation: false,
          headline: "当前设备可流畅运行轻量模型",
          reasons: ["可用磁盘空间充足（120.4 GB）", "内存占用低（约 350 MB 峰值）"],
        },
      },
      {
        preset: "fun-asr-nano-2512-int8",
        display_name: "Fun-ASR-Nano-2512 (INT8)",
        badge: "本地高精度大模型",
        approx_size_mb: 1020,
        description:
          "端到端 LLM 架构语音识别大模型，显著提升技术术语、中英混说与复杂口音准确度，自带标点。",
        downloaded: funDownloaded,
        local_size_bytes: funDownloaded ? 1_069_547_520 : null,
        loaded: funDownloaded && activePreset === "fun-asr-nano-2512-int8",
        cache_dir: "~/.config/mote/models/fun-asr-nano-2512-int8",
        files: [
          { remote_path: "silero_vad.onnx", local_name: "silero_vad.onnx", required: true },
          { remote_path: "encoder_adaptor.int8.onnx", local_name: "encoder_adaptor.int8.onnx", required: true },
          { remote_path: "llm.int8.onnx", local_name: "llm.int8.onnx", required: true },
        ],
        hardware_check: {
          level: "recommended",
          can_download: true,
          requires_confirmation: false,
          headline: "Apple Silicon + 24 GB 内存，推荐运行高精度档",
          reasons: ["Apple arm64 芯片", "总内存 24.0 GB ≥ 16 GB", "可用磁盘 120.4 GB ≥ 2.5 GB"],
        },
      },
      {
        preset: "remote-api",
        display_name: "第三方云端 ASR API",
        badge: "OpenAI 兼容",
        approx_size_mb: 0,
        description:
          "直连 OpenAI / 硅基流动 / Groq 或局域网自建网关，零本地模型占用，支持热词提示词。",
        downloaded: remoteConfigured,
        local_size_bytes: 0,
        loaded: remoteConfigured && activePreset === "remote-api",
        cache_dir: "~/.config/mote/models",
        files: [],
        hardware_check: {
          level: "recommended",
          can_download: true,
          requires_confirmation: false,
          headline: "云端推理无本机硬件限制",
          reasons: ["无需下载大模型权重"],
        },
      },
    ],
  };
}

const MOCK_BUILTIN_TEMPLATES: MeetingTemplate[] = [
  {
    id: "meeting-standard",
    name: "标准会议纪要",
    description: "提炼会议概览、核心结论、行动项与负责人及待决风险，适合绝大多数同步会议。",
    category: "通用会议",
    builtin: true,
    system_prompt:
      "你是严谨高效的中文会议纪要整理助手。以用户手写要点为最高权重锚点，结合上下文修正语音识别错字，标注 [mm:ss] 时间戳，区分 [我] 与 [对方] 责任归属。",
    output_structure: `## 会议概览
- 主题与背景：

## 核心结论
- 结论 1 [00:00]

## 行动项与负责人
- [ ] 待办事项（负责人 · 截止时间）[00:00]

## 待决风险与后续跟进
- `,
    updated_at: "2026-12-16T00:00:00Z",
  },
  {
    id: "tech-review",
    name: "需求与技术评审",
    description: "聚焦方案共识、争议点与最终决策、接口契约及里程碑排期。",
    category: "研发评审",
    builtin: true,
    system_prompt:
      "你是资深架构师与技术 PM。准确保留专有名词与技术参数，清晰记录争议方案权衡、最终决策结论与接口排期，并附带 [mm:ss] 溯源。",
    output_structure: `## 背景与目标
- 

## 方案共识
- 

## 争议与决策
- 争议点 → 最终决策 [00:00]

## 接口与排期
- [ ] `,
    updated_at: "2026-12-16T00:00:00Z",
  },
  {
    id: "one-on-one",
    name: "1-on-1 沟通",
    description: "沉淀进展同步、卡点与所需支持、双向反馈及下周期目标。",
    category: "团队管理",
    builtin: true,
    system_prompt:
      "你是温和客观的团队沟通记录助手。清晰区分双方观点，突出卡点、可执行的协助动作和下周期关键目标。",
    output_structure: `## 进展同步
- 

## 卡点与需要支持
- 

## 反馈与建议
- 

## 下周期行动
- [ ] `,
    updated_at: "2026-12-16T00:00:00Z",
  },
  {
    id: "interview-research",
    name: "客户与用户访谈",
    description: "提炼受访者背景画像、核心痛点、关键原话摘录与产品启示。",
    category: "用户研究",
    builtin: true,
    system_prompt:
      "你是资深用户研究员。忠实保留受访者高价值原话并标注 [mm:ss] 时间戳，归纳核心痛点与可落地的产品启示。",
    output_structure: `## 受访背景画像
- 

## 核心痛点
- 

## 关键原话摘录
> “原话内容” [00:00]

## 产品启示与后续验证
- [ ] `,
    updated_at: "2026-12-16T00:00:00Z",
  },
  {
    id: "voice-to-article",
    name: "口述成文 / 思路整理",
    description: "去除口水词与重复停顿，将零散口述顺滑重组为结构清晰的流畅正文。",
    category: "灵感写作",
    builtin: true,
    system_prompt:
      "你是文字洗练的中文编辑。去除口语赘词与重复，忠实保留作者原始思路与观点，重组为逻辑清晰、节奏舒适的 Markdown 正文。",
    output_structure: `## 核心观点

## 展开论述

## 小结与延伸`,
    updated_at: "2026-12-16T00:00:00Z",
  },
];

let mockTemplates: MeetingTemplate[] = MOCK_BUILTIN_TEMPLATES.map((t) => ({ ...t }));

function formatMockTimestamp(ms: number): string {
  const totalSecs = Math.max(0, Math.floor(ms / 1000));
  const mm = String(Math.floor(totalSecs / 60)).padStart(2, "0");
  const ss = String(totalSecs % 60).padStart(2, "0");
  return `${mm}:${ss}`;
}

function formatMockTranscriptMarkdown(segments: TranscriptSegment[]): string {
  return segments
    .map((seg) => {
      const label = seg.track === "me" ? "我" : seg.track === "other" ? "对方" : "混合";
      return `[${formatMockTimestamp(seg.start_ms)}] [${label}] ${seg.text}`;
    })
    .join("\n");
}

function applyMockSummaryBlock(
  existingBody: string,
  summaryMd: string,
  mode: SummaryApplyMode = "replace-summary-block",
): string {
  const startTag = "<!-- mote:summary:start -->";
  const endTag = "<!-- mote:summary:end -->";
  const wrapped = `${startTag}\n${summaryMd.trim()}\n${endTag}`;
  if (mode === "replace-body") {
    return summaryMd.trim();
  }
  if (mode === "append") {
    return [existingBody.trimEnd(), wrapped].filter(Boolean).join("\n\n---\n\n");
  }
  const startIdx = existingBody.indexOf(startTag);
  const endIdx = existingBody.indexOf(endTag);
  if (startIdx >= 0 && endIdx > startIdx) {
    const before = existingBody.slice(0, startIdx).trimEnd();
    const after = existingBody.slice(endIdx + endTag.length).trimStart();
    return [before, wrapped, after].filter(Boolean).join("\n\n");
  }
  if (!existingBody.trim()) {
    return wrapped;
  }
  return `${wrapped}\n\n---\n\n${existingBody.trim()}`;
}

function stopMockRecordingTimer(): void {
  if (mockRecordingTimer) {
    clearInterval(mockRecordingTimer);
    mockRecordingTimer = null;
  }
}

export const mockApi = {
  async getAppState(): Promise<AppStateDto> {
    const taxonomy = computeTaxonomy();
    return {
      vault_path: mockConfig.vault_path,
      config: { ...mockConfig },
      taxonomy,
      trash_count: mockTrash.length,
      note_count: mockNotes.length,
    };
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
    let filtered = [...mockNotes];
    const requiredTopics = normalizeTopicList([...(params?.topics ?? []), params?.topic]);
    if (requiredTopics.length > 0) {
      filtered = filtered.filter((n) =>
        requiredTopics.every((tp) => n.meta.topics.includes(tp)),
      );
    }
    if (params?.tag) {
      filtered = filtered.filter((n) => n.meta.tags.includes(params.tag!));
    }
    if (params?.uncategorizedOnly) {
      filtered = filtered.filter((n) => n.meta.topics.length === 0);
    }
    if (params?.noteKind) {
      filtered = filtered.filter((n) => {
        const kind: NoteKind =
          n.meta.note_kind ??
          (n.meta.has_audio || (n.meta.recordings && n.meta.recordings.length > 0)
            ? "meeting"
            : "note");
        return kind === params.noteKind;
      });
    }
    filtered.sort((a, b) => b.meta.updated_at.localeCompare(a.meta.updated_at));
    const offset = params?.offset ?? 0;
    const limit = params?.limit ?? filtered.length;
    return filtered.slice(offset, offset + limit).map(toSummary);
  },

  async getNote(id: string): Promise<Note> {
    const found = mockNotes.find((n) => n.meta.id === id);
    if (!found) throw new Error(`未找到笔记: ${id}`);
    return {
      ...found,
      meta: { ...found.meta, topics: [...found.meta.topics], tags: [...found.meta.tags] },
    };
  },

  async getTrashedNote(id: string): Promise<Note> {
    const found = mockTrash.find((n) => n.meta.id === id);
    if (!found) throw new Error(`回收站中未找到笔记: ${id}`);
    return {
      ...found,
      meta: { ...found.meta, topics: [...found.meta.topics], tags: [...found.meta.tags] },
    };
  },

  async createNote(input: {
    body: string;
    title?: string | null;
    topics?: string[] | null;
    tags?: string[] | null;
    summary?: string | null;
    lockTopics?: boolean;
  }): Promise<Note> {
    const id = generateNoteId();
    const nowIso = new Date().toISOString();
    const features = extractBodyFeatures(input.body);
    const hasExplicitTitle = Boolean(input.title && input.title.trim().length > 0);
    const topics =
      input.topics && input.topics.length > 0
        ? normalizeTopicList(input.topics).slice(0, 1)
        : inferTopicsFromText(`${input.title ?? ""} ${input.body}`);
    const note: Note = {
      meta: {
        id,
        title: hasExplicitTitle ? input.title!.trim() : features.autoTitle,
        title_source: hasExplicitTitle ? "user" : "auto",
        created_at: nowIso,
        updated_at: nowIso,
        deleted_at: null,
        version: 1,
        topics,
        topics_locked: Boolean(input.lockTopics && topics.length > 0),
        tags: input.tags && input.tags.length > 0 ? input.tags : features.tags,
        summary: input.summary ?? features.summary,
        has_image: features.has_image,
        has_code: features.has_code,
        has_todo: features.has_todo,
        has_link: features.has_link,
      },
      body: input.body,
      path: `${mockConfig.vault_path}/notes/${id}.md`,
    };
    mockNotes.unshift(note);
    emitMockEvent("vault-changed", { paths: [note.path], note_id: id });
    return {
      ...note,
      meta: { ...note.meta, topics: [...note.meta.topics], tags: [...note.meta.tags] },
    };
  },

  async updateNoteContent(input: {
    id: string;
    body: string;
    title?: string | null;
    expectedVersion?: number | null;
  }): Promise<Note> {
    const idx = mockNotes.findIndex((n) => n.meta.id === input.id);
    if (idx < 0) throw new Error(`未找到笔记: ${input.id}`);
    const current = mockNotes[idx];
    const features = extractBodyFeatures(input.body);
    let nextTitle = current.meta.title;
    let nextTitleSource = current.meta.title_source;

    if (input.title !== undefined && input.title !== null) {
      const trimmed = input.title.trim();
      if (trimmed.length > 0) {
        nextTitle = trimmed;
        nextTitleSource = "user";
      } else {
        nextTitle = features.autoTitle;
        nextTitleSource = "auto";
      }
    } else if (current.meta.title_source === "auto") {
      nextTitle = features.autoTitle;
    }

    const updated: Note = {
      ...current,
      body: input.body,
      meta: {
        ...current.meta,
        title: nextTitle,
        title_source: nextTitleSource,
        updated_at: new Date().toISOString(),
        version: current.meta.version + 1,
        summary: features.summary,
        tags: Array.from(new Set([...current.meta.tags, ...features.tags])),
        has_image: features.has_image,
        has_code: features.has_code,
        has_todo: features.has_todo,
        has_link: features.has_link,
      },
    };
    mockNotes[idx] = updated;
    return {
      ...updated,
      meta: { ...updated.meta, topics: [...updated.meta.topics], tags: [...updated.meta.tags] },
    };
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
    const idx = mockNotes.findIndex((n) => n.meta.id === input.id);
    if (idx < 0) throw new Error(`未找到笔记: ${input.id}`);
    const current = mockNotes[idx];
    const canModifyTopics = !current.meta.topics_locked || Boolean(input.forceOverrideLocked);
    const updated: Note = {
      ...current,
      meta: {
        ...current.meta,
        title: input.title ?? current.meta.title,
        topics:
          input.topics && canModifyTopics
            ? normalizeTopicList(input.topics).slice(0, 1)
            : [...current.meta.topics],
        tags: input.tags ? [...input.tags] : [...current.meta.tags],
        summary: input.summary ?? current.meta.summary,
        topics_locked:
          typeof input.lockTopics === "boolean"
            ? input.lockTopics
            : current.meta.topics_locked,
        updated_at: new Date().toISOString(),
        version: current.meta.version + 1,
      },
    };
    mockNotes[idx] = updated;
    return {
      ...updated,
      meta: { ...updated.meta, topics: [...updated.meta.topics], tags: [...updated.meta.tags] },
    };
  },

  async aiOrganizeNote(id: string): Promise<Note> {
    await new Promise((r) => setTimeout(r, 420));
    const idx = mockNotes.findIndex((n) => n.meta.id === id);
    if (idx < 0) throw new Error(`未找到笔记: ${id}`);
    const current = mockNotes[idx];
    const features = extractBodyFeatures(current.body);
    const inferred = inferTopicsFromText(`${current.meta.title} ${current.body}`);
    const nextTopics = current.meta.topics_locked
      ? current.meta.topics
      : inferred.length > 0
        ? inferred
        : current.meta.topics.length > 0
          ? current.meta.topics
          : ["灵感随记"];

    const updated: Note = {
      ...current,
      meta: {
        ...current.meta,
        topics: nextTopics,
        tags: Array.from(new Set([...current.meta.tags, ...features.tags])).slice(0, 5),
        summary: current.meta.summary || features.summary,
        updated_at: new Date().toISOString(),
        version: current.meta.version + 1,
      },
    };
    mockNotes[idx] = updated;
    return {
      ...updated,
      meta: { ...updated.meta, topics: [...updated.meta.topics], tags: [...updated.meta.tags] },
    };
  },

  async searchNotes(params: SearchNotesParams): Promise<SearchHit[]> {
    const q = params.query.trim().toLowerCase();
    const terms = q.split(/\s+/).filter(Boolean);
    const sinceMs = params.since
      ? new Date(params.since).getTime()
      : params.days
        ? Date.now() - params.days * 24 * 60 * 60 * 1000
        : null;
    const untilMs = params.until
      ? new Date(
          params.until.length === 10 ? `${params.until}T23:59:59.999Z` : params.until,
        ).getTime()
      : null;

    const requiredTopics = normalizeTopicList([...(params.topics ?? []), params.topic]);
    const useSoftTopics = Boolean(params.softTopics) && requiredTopics.length > 0;
    const hits: SearchHit[] = [];
    for (const note of mockNotes) {
      const hasAllRequiredTopics =
        requiredTopics.length === 0 ||
        requiredTopics.every((tp) => note.meta.topics.includes(tp));
      if (!hasAllRequiredTopics && !useSoftTopics) {
        continue;
      }
      const isSoftMatch = !hasAllRequiredTopics;
      if (params.tag && !note.meta.tags.includes(params.tag)) continue;
      if (params.uncategorizedOnly && note.meta.topics.length > 0) continue;
      if (params.hasImage && !note.meta.has_image) continue;
      if (params.hasCode && !note.meta.has_code) continue;
      if (params.hasTodo && !note.meta.has_todo) continue;
      if (params.hasLink && !note.meta.has_link) continue;
      if (params.noteKind) {
        const kind: NoteKind =
          note.meta.note_kind ??
          (note.meta.has_audio || (note.meta.recordings && note.meta.recordings.length > 0)
            ? "meeting"
            : "note");
        if (kind !== params.noteKind) continue;
      }
      if (sinceMs && new Date(note.meta.updated_at).getTime() < sinceMs) continue;
      if (untilMs && new Date(note.meta.updated_at).getTime() > untilMs) continue;

      const haystack =
        `${note.meta.title} ${note.meta.summary} ${note.meta.topics.join(" ")} ${note.meta.tags.join(" ")} ${note.body}`.toLowerCase();

      if (terms.length === 0 && !isSoftMatch) {
        const { snippet, matchLine } = buildSnippet(note, []);
        hits.push({
          note: toSummary(note),
          snippet,
          match_line: matchLine,
          score: 1,
          match_kind: "keyword",
          soft_matched: false,
        });
        continue;
      }

      const effectiveTerms =
        terms.length > 0
          ? terms
          : requiredTopics.map((tp) => tp.toLowerCase()).filter(Boolean);

      let score = 0;
      let keywordMatched = false;
      for (const term of effectiveTerms) {
        if (note.meta.title.toLowerCase().includes(term)) {
          score += 3;
          keywordMatched = true;
        }
        if (haystack.includes(term)) {
          score += 1.5;
          keywordMatched = true;
        }
      }

      if (!keywordMatched && params.mode !== "keyword") {
        const semanticHints: Record<string, string[]> = {
          搜索: ["spotlight", "fts5", "瞬查", "检索", "召回"],
          分类: ["主题", "文件夹", "熵增", "重洗"],
          agent: ["mcp", "skill", "ai", "人机共治"],
          内存: ["模型", "embedding", "onnx", "卸载"],
          待办: ["清单", "打磨", "todo"],
        };
        const probeText = q || requiredTopics.join(" ").toLowerCase();
        for (const [key, synonyms] of Object.entries(semanticHints)) {
          if (probeText.includes(key) || synonyms.some((s) => probeText.includes(s))) {
            if (haystack.includes(key) || synonyms.some((s) => haystack.includes(s))) {
              score += 0.9;
              break;
            }
          }
        }
      }

      if (score > 0) {
        const { snippet, matchLine } = buildSnippet(note, effectiveTerms);
        hits.push({
          note: toSummary(note),
          snippet,
          match_line: matchLine,
          score: isSoftMatch ? Number((score * 0.65).toFixed(3)) : score,
          match_kind: keywordMatched ? "hybrid" : "semantic",
          soft_matched: isSoftMatch,
        });
      }
    }

    hits.sort((a, b) => {
      const aSoft = a.soft_matched ? 1 : 0;
      const bSoft = b.soft_matched ? 1 : 0;
      if (aSoft !== bSoft) return aSoft - bSoft;
      if (b.score !== a.score) return b.score - a.score;
      return b.note.updated_at.localeCompare(a.note.updated_at);
    });
    return hits.slice(0, params.limit ?? 24);
  },

  async askNotes(
    question: string,
    limit = 5,
    topics?: string[] | null,
  ): Promise<AskNotesResponse> {
    await new Promise((r) => setTimeout(r, 260));
    const parsed = await mockApi.parseNaturalQuery(question);
    const explicitTopics = topics ? normalizeTopicList(topics).slice(0, 1) : [];
    const parsedTopics = normalizeTopicList([...(parsed.topics ?? []), parsed.topic]).slice(0, 1);
    const effectiveTopics = explicitTopics.length > 0 ? explicitTopics : parsedTopics;
    let hits = await mockApi.searchNotes({
      query: parsed.semantic_query || question,
      topic: effectiveTopics.length === 1 ? effectiveTopics[0] : null,
      topics: effectiveTopics.length > 0 ? effectiveTopics : null,
      softTopics: false,
      noteKind:
        parsed.note_kind_hint === "meeting" ||
        parsed.note_kind_hint === "todo" ||
        parsed.note_kind_hint === "idea" ||
        parsed.note_kind_hint === "reference" ||
        parsed.note_kind_hint === "note"
          ? parsed.note_kind_hint
          : null,
      hasTodo: parsed.has_todo ?? null,
      since: parsed.since ?? null,
      until: parsed.until ?? null,
      limit,
      mode: "hybrid",
    });
    if (hits.length === 0 && parsedTopics.length > 0) {
      hits = await mockApi.searchNotes({
        query: question,
        topic: explicitTopics.length === 1 ? explicitTopics[0] : null,
        topics: explicitTopics.length > 0 ? explicitTopics : null,
        softTopics: false,
        limit,
        mode: "hybrid",
      });
    }
    const chosen = hits.length > 0 ? hits.slice(0, Math.min(3, limit)) : [];

    if (chosen.length === 0) {
      const scopeHint =
        explicitTopics.length > 0
          ? `瀑布流「${explicitTopics[0]}」中`
          : "本地笔记中";
      return {
        answer: `暂未在${scopeHint}找到与「${question}」直接相关的片段。你可以按 Esc 返回或切回「全部」重试。`,
        used_llm: false,
        citations: [],
        parsed_query: parsed,
      };
    }

    const citations = chosen.map((hit, i) => ({
      index: i + 1,
      note_id: hit.note.id,
      title: hit.note.title,
      snippet: hit.snippet,
    }));

    const bulletLines = citations
      .map((c) => `- **${c.title}** [${c.index}]：${c.snippet}`)
      .join("\n");

    return {
      answer: `基于本地检索到的 ${citations.length} 篇相关笔记为你提炼如下（未配置云端 LLM 时由本地检索直出）：\n\n${bulletLines}\n\n点击任意引用角标可立即跳转原文核对。`,
      used_llm: false,
      citations,
      parsed_query: parsed,
    };
  },

  async parseNaturalQuery(query: string): Promise<ParsedNaturalQuery> {
    const raw = query.trim();
    let semantic = raw;
    const topics: string[] = [];
    let noteKindHint: string | null = null;
    let hasTodo: boolean | null = null;
    let since: string | null = null;
    let until: string | null = null;
    let timeLabel: string | null = null;

    const knownTopics = Array.from(
      new Set(mockNotes.flatMap((n) => n.meta.topics)),
    ).sort((a, b) => b.length - a.length);
    for (const candidate of knownTopics) {
      if (candidate.length >= 2 && semantic.includes(candidate)) {
        topics.push(candidate);
        semantic = semantic.replace(candidate, " ").trim();
        break;
      }
    }

    const now = new Date();
    const timeRules: Array<{ pattern: RegExp; label: string; days: number }> = [
      { pattern: /今天|today/i, label: "今天", days: 1 },
      { pattern: /昨天|yesterday/i, label: "昨天", days: 2 },
      { pattern: /最近\s*7\s*天|近\s*7\s*天|这周|本周|last\s*7\s*days|this\s*week/i, label: "近 7 天", days: 7 },
      { pattern: /上周|last\s*week/i, label: "上周", days: 14 },
      { pattern: /上个月|上月|last\s*month/i, label: "上个月", days: 60 },
      { pattern: /最近一个月|近\s*30\s*天|last\s*30\s*days/i, label: "近 30 天", days: 30 },
    ];
    for (const rule of timeRules) {
      if (rule.pattern.test(semantic)) {
        timeLabel = rule.label;
        since = new Date(now.getTime() - rule.days * 24 * 60 * 60 * 1000).toISOString();
        until = now.toISOString();
        semantic = semantic.replace(rule.pattern, " ").trim();
        break;
      }
    }

    if (/会议纪要|会议记录|开会|纪要|meeting/i.test(semantic)) {
      noteKindHint = "meeting";
      semantic = semantic.replace(/会议纪要|会议记录|开会|纪要|meeting/gi, " ").trim();
    }
    if (/待办|todo|to-do|任务清单/i.test(semantic)) {
      hasTodo = true;
      semantic = semantic.replace(/待办|todo|to-do|任务清单/gi, " ").trim();
    }

    semantic = semantic.replace(/[的了吗呢？?，,。.]+/g, " ").replace(/\s+/g, " ").trim();

    return {
      raw_query: raw,
      semantic_query: semantic,
      topic: topics[0] ?? null,
      topics,
      note_kind_hint: noteKindHint,
      has_todo: hasTodo,
      since,
      until,
      time_label: timeLabel,
    };
  },

  async relatedNotes(id: string, limit = 20): Promise<RelatedNotesResult> {
    const target = mockNotes.find((n) => n.meta.id === id);
    if (!target) return { items: [], total: 0, has_more: false };
    const related: RelatedNote[] = [];
    for (const candidate of mockNotes) {
      if (candidate.meta.id === id) continue;
      const sharedTopics = candidate.meta.topics.filter((t) =>
        target.meta.topics.includes(t),
      );
      const sharedTags = candidate.meta.tags.filter((t) => target.meta.tags.includes(t));
      const sim = Math.min(
        0.96,
        sharedTopics.length * 0.42 + sharedTags.length * 0.24 + 0.12,
      );
      if (sharedTopics.length > 0 || sharedTags.length > 0) {
        const reason =
          sharedTopics.length > 0
            ? `共同主题 · ${sharedTopics.join(" / ")}`
            : `共同标签 · #${sharedTags[0]}`;
        related.push({
          note: toSummary(candidate),
          similarity: Number(sim.toFixed(2)),
          reason,
        });
      }
    }
    related.sort((a, b) => b.similarity - a.similarity);
    const items = related.slice(0, limit);
    return {
      items,
      total: related.length,
      has_more: related.length > items.length,
    };
  },

  async listTaxonomy(): Promise<TaxonomyOverview> {
    return computeTaxonomy();
  },

  async getStreamExplorer(params?: {
    query?: string | null;
    selectedTopics?: string[] | null;
    includeArchived?: boolean | null;
    since?: string | null;
    until?: string | null;
  }): Promise<StreamExplorerData> {
    const queryRaw = (params?.query ?? "").trim();
    const queryLower = queryRaw.toLowerCase();
    const selectedTopics = normalizeTopicList(params?.selectedTopics ?? []);
    const includeArchived = Boolean(params?.includeArchived);
    const sinceRaw = params?.since?.trim() || null;
    const untilRaw = params?.until?.trim() || null;
    const sinceMs = sinceRaw ? Date.parse(sinceRaw) : null;
    const untilMs = untilRaw
      ? Date.parse(untilRaw.length === 10 ? `${untilRaw}T23:59:59.999Z` : untilRaw)
      : null;
    const activeCutoff =
      Date.now() - (mockConfig.active_topic_days || 30) * 24 * 60 * 60 * 1000;
    const pinnedSet = new Set(mockConfig.pinned_streams ?? []);
    const nowMs = Date.now();
    const fiveDaysMs = 5 * 24 * 60 * 60 * 1000;

    // 1. 统计全库所有流的聚合信息
    const nodeMap = new Map<
      string,
      {
        noteCount: number;
        matchedCount: number;
        todoCount: number;
        meetingCount: number;
        firstSeenAt: string;
        lastUpdated: string;
        sparkline: number[];
      }
    >();
    const ensureNode = (name: string) => {
      let entry = nodeMap.get(name);
      if (!entry) {
        entry = {
          noteCount: 0,
          matchedCount: 0,
          todoCount: 0,
          meetingCount: 0,
          firstSeenAt: "",
          lastUpdated: "",
          sparkline: [0, 0, 0, 0, 0, 0],
        };
        nodeMap.set(name, entry);
      }
      return entry;
    };

    // 确保置顶流即使 0 篇也可见
    for (const pinnedName of pinnedSet) {
      ensureNode(pinnedName);
    }

    const monthCountMap = new Map<string, number>();

    for (const n of mockNotes) {
      const topics = normalizeTopicList(n.meta.topics);
      const isMeeting =
        n.meta.note_kind === "meeting" ||
        Boolean(n.meta.has_audio || (n.meta.recordings && n.meta.recordings.length > 0));
      const ageMs = Math.max(0, nowMs - Date.parse(n.meta.created_at));
      const bucketFromEnd = Math.floor(ageMs / fiveDaysMs);
      const bucketIdx = bucketFromEnd < 6 ? 5 - bucketFromEnd : -1;

      const ym = n.meta.created_at.slice(0, 7);
      if (/^\d{4}-\d{2}$/.test(ym)) {
        monthCountMap.set(ym, (monthCountMap.get(ym) ?? 0) + 1);
      }

      for (const tp of topics) {
        const entry = ensureNode(tp);
        entry.noteCount += 1;
        if (n.meta.has_todo) entry.todoCount += 1;
        if (isMeeting) entry.meetingCount += 1;
        if (!entry.firstSeenAt || n.meta.created_at < entry.firstSeenAt) {
          entry.firstSeenAt = n.meta.created_at;
        }
        if (!entry.lastUpdated || n.meta.updated_at > entry.lastUpdated) {
          entry.lastUpdated = n.meta.updated_at;
        }
        if (bucketIdx >= 0) {
          entry.sparkline[bucketIdx] += 1;
        }
      }
    }

    // 2. 筛选命中集合（单流筛选 + query 文本过滤 + since/until 时间过滤）
    const matchesTimeRange = (n: Note) => {
      const createdMs = Date.parse(n.meta.created_at);
      if (sinceMs !== null && !Number.isNaN(sinceMs) && createdMs < sinceMs) return false;
      if (untilMs !== null && !Number.isNaN(untilMs) && createdMs > untilMs) return false;
      return true;
    };
    const hasFilter =
      selectedTopics.length > 0 ||
      queryLower.length > 0 ||
      sinceRaw !== null ||
      untilRaw !== null;
    const matchedNotes = mockNotes.filter((n) => {
      if (!matchesTimeRange(n)) return false;
      if (
        selectedTopics.length > 0 &&
        !selectedTopics.every((tp) => n.meta.topics.includes(tp))
      ) {
        return false;
      }
      if (queryLower) {
        const hay =
          `${n.meta.title}\n${n.meta.summary}\n${n.body}\n${n.meta.topics.join(" ")}\n${n.meta.tags.join(" ")}`.toLowerCase();
        if (!hay.includes(queryLower)) return false;
      }
      return true;
    });

    for (const n of matchedNotes) {
      const topics = normalizeTopicList(n.meta.topics);
      for (const tp of topics) {
        const entry = ensureNode(tp);
        entry.matchedCount += 1;
      }
    }

    // 3. 构造 StreamExplorerNode 列表（过滤 archived）
    const streams: StreamExplorerNode[] = [];
    for (const [name, info] of nodeMap.entries()) {
      const latestMs = info.lastUpdated ? Date.parse(info.lastUpdated) : 0;
      const pinned = pinnedSet.has(name);
      const archived = !pinned && info.noteCount > 0 && latestMs < activeCutoff;
      if (archived && !includeArchived && !selectedTopics.includes(name)) {
        continue;
      }
      streams.push({
        name,
        note_count: info.noteCount,
        matched_count: hasFilter ? info.matchedCount : info.noteCount,
        todo_count: info.todoCount,
        meeting_count: info.meetingCount,
        first_seen_at: info.firstSeenAt || null,
        last_updated_at: info.lastUpdated,
        sparkline: info.sparkline,
        pinned,
        archived,
      });
    }
    streams.sort((a, b) => {
      if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
      if (b.matched_count !== a.matched_count) return b.matched_count - a.matched_count;
      if (b.note_count !== a.note_count) return b.note_count - a.note_count;
      return b.last_updated_at.localeCompare(a.last_updated_at);
    });

    // 4. 即时命中预览笔记（仅当有筛选条件时返回前 8 条，按 created_at DESC）
    const preview_notes = hasFilter
      ? [...matchedNotes]
          .sort((a, b) => b.meta.created_at.localeCompare(a.meta.created_at))
          .slice(0, 8)
          .map(toSummary)
      : [];

    // 5. 语义/关键词兜底相关笔记（未归入当前流但内容包含流名或查询词）
    const matchedIdSet = new Set(matchedNotes.map((n) => n.meta.id));
    const related_notes =
      selectedTopics.length > 0
        ? mockNotes
            .filter((n) => {
              if (matchedIdSet.has(n.meta.id)) return false;
              if (!matchesTimeRange(n)) return false;
              const hay =
                `${n.meta.title}\n${n.meta.summary}\n${n.body}\n${n.meta.tags.join(" ")}`.toLowerCase();
              const topicHit = selectedTopics.some((tp) => hay.includes(tp.toLowerCase()));
              const queryHit = queryLower ? hay.includes(queryLower) : false;
              return topicHit || queryHit;
            })
            .sort((a, b) => b.meta.created_at.localeCompare(a.meta.created_at))
            .slice(0, 6)
            .map(toSummary)
        : [];

    // 6. 登山时间海拔曲线（按月聚合）
    const sortedMonths = Array.from(monthCountMap.keys()).sort();
    let cumulative = 0;
    const timeline_elevation: TimelineElevationPoint[] = sortedMonths.map((ym) => {
      const count = monthCountMap.get(ym) ?? 0;
      cumulative += count;
      const [yStr, mStr] = ym.split("-");
      const lastDay = new Date(Number(yStr), Number(mStr), 0).getDate();
      return {
        label: ym,
        start_date: `${ym}-01`,
        end_date: `${ym}-${String(lastDay).padStart(2, "0")}`,
        new_count: count,
        cumulative_count: cumulative,
      };
    });

    return {
      total_notes: mockNotes.length,
      matched_notes: matchedNotes.length,
      selected_topics: selectedTopics.slice(0, 1),
      query: queryRaw,
      streams,
      preview_notes,
      related_notes,
      timeline_elevation,
    };
  },

  async auditClassification(): Promise<ClassificationAuditReport> {
    await new Promise((r) => setTimeout(r, 240));
    const total = mockNotes.length;
    const locked = mockNotes.filter((n) => n.meta.topics_locked).length;
    const changes: ClassificationAuditReport["changes"] = [];
    for (const note of mockNotes) {
      if (note.meta.topics_locked) continue;
      if (note.meta.topics.length === 0) {
        changes.push({
          note_id: note.meta.id,
          title: note.meta.title,
          snippet: note.meta.summary || note.body.slice(0, 80),
          old_topics: [],
          new_topics: ["产品设计"],
          change_kind: "assign_uncategorized",
          reason: "未分类笔记与已有健康流语义匹配",
          confidence: 0.86,
        });
      }
    }
    const kept = Math.max(0, total - locked - changes.length);
    return {
      audit_id: `mock-audit-${Date.now()}`,
      generated_at: new Date().toISOString(),
      summary: {
        total_notes: total,
        locked_count: locked,
        kept_count: kept,
        fix_misplaced_count: 0,
        remove_noise_count: 0,
        assign_uncategorized_count: changes.length,
        merge_streams_count: 0,
        used_llm: Boolean(mockConfig.llm_base_url && mockConfig.llm_model),
        model_engine: "mock-local",
      },
      stream_merges: [],
      changes,
    };
  },

  async applyClassificationAudit(params: {
    auditId: string;
    changes: ApplyAuditNoteChange[];
    streamMerges?: StreamMergeProposal[] | null;
  }): Promise<ApplyAuditResult> {
    let updated = 0;
    const undoEntries: Array<{ note_id: string; old_topics: string[]; new_topics: string[] }> = [];
    for (const item of params.changes) {
      const idx = mockNotes.findIndex((n) => n.meta.id === item.note_id);
      if (idx < 0 || mockNotes[idx].meta.topics_locked) continue;
      const oldTopics = [...mockNotes[idx].meta.topics];
      mockNotes[idx] = {
        ...mockNotes[idx],
        meta: {
          ...mockNotes[idx].meta,
          topics: normalizeTopicList(item.new_topics),
          version: mockNotes[idx].meta.version + 1,
        },
      };
      undoEntries.push({
        note_id: item.note_id,
        old_topics: oldTopics,
        new_topics: [...mockNotes[idx].meta.topics],
      });
      updated += 1;
    }
    mockLastAuditUndo = { auditId: params.auditId, entries: undoEntries };
    return {
      audit_id: params.auditId,
      updated_notes: updated,
      merged_streams: params.streamMerges?.length ?? 0,
      skipped_changed_notes: 0,
      can_undo: undoEntries.length > 0,
    };
  },

  async undoClassificationAudit(auditId: string): Promise<UndoAuditResult> {
    if (!mockLastAuditUndo || mockLastAuditUndo.auditId !== auditId) {
      throw new Error("当前没有可撤销的分类整理记录");
    }
    let restored = 0;
    for (const entry of mockLastAuditUndo.entries) {
      const idx = mockNotes.findIndex((n) => n.meta.id === entry.note_id);
      if (idx < 0 || mockNotes[idx].meta.topics_locked) continue;
      mockNotes[idx] = {
        ...mockNotes[idx],
        meta: {
          ...mockNotes[idx].meta,
          topics: entry.old_topics,
          version: mockNotes[idx].meta.version + 1,
        },
      };
      restored += 1;
    }
    mockLastAuditUndo = null;
    return {
      audit_id: auditId,
      restored_notes: restored,
      skipped_modified_notes: 0,
    };
  },

  async getClassificationRules(): Promise<ClassificationRules> {
    return { stream_descriptions: {}, keyword_rules: [] };
  },

  async saveClassificationRules(rules: ClassificationRules): Promise<ClassificationRules> {
    return rules;
  },

  async markStreamSource(
    topic: string,
    source: "manual" | "imported" | "ai",
  ): Promise<MarkStreamSourceResult> {
    return { topic, source, updated_notes: 0 };
  },

  async trashNote(id: string): Promise<NoteSummary> {
    if (mockActiveRecording?.note_id === id) {
      throw new Error("该卡片正在录制中，请先结束录制后再删除");
    }
    const idx = mockNotes.findIndex((n) => n.meta.id === id);
    if (idx < 0) throw new Error(`未找到笔记: ${id}`);
    const [removed] = mockNotes.splice(idx, 1);
    removed.meta.deleted_at = new Date().toISOString();
    mockTrash.unshift(removed);
    return toSummary(removed);
  },

  async restoreNote(id: string): Promise<Note> {
    const idx = mockTrash.findIndex((n) => n.meta.id === id);
    if (idx < 0) throw new Error(`回收站未找到笔记: ${id}`);
    const [restored] = mockTrash.splice(idx, 1);
    restored.meta.deleted_at = null;
    restored.meta.updated_at = new Date().toISOString();
    mockNotes.unshift(restored);
    return {
      ...restored,
      meta: { ...restored.meta, topics: [...restored.meta.topics], tags: [...restored.meta.tags] },
    };
  },

  async purgeNote(id: string): Promise<void> {
    if (mockActiveRecording?.note_id === id) {
      throw new Error("该卡片正在录制中，请先结束录制后再删除");
    }
    const idx = mockTrash.findIndex((n) => n.meta.id === id);
    if (idx >= 0) mockTrash.splice(idx, 1);
  },

  async restoreNotesBatch(ids: string[]): Promise<number> {
    const idSet = new Set(ids);
    let count = 0;
    for (let i = mockTrash.length - 1; i >= 0; i--) {
      if (idSet.has(mockTrash[i].meta.id)) {
        const [restored] = mockTrash.splice(i, 1);
        restored.meta.deleted_at = null;
        restored.meta.updated_at = new Date().toISOString();
        mockNotes.unshift(restored);
        count += 1;
      }
    }
    return count;
  },

  async purgeNotesBatch(ids: string[]): Promise<number> {
    const idSet = new Set(ids);
    let count = 0;
    for (let i = mockTrash.length - 1; i >= 0; i--) {
      if (idSet.has(mockTrash[i].meta.id)) {
        mockTrash.splice(i, 1);
        count += 1;
      }
    }
    return count;
  },

  async emptyTrash(): Promise<number> {
    const count = mockTrash.length;
    mockTrash.length = 0;
    return count;
  },

  async saveAttachment(input: {
    noteId: string;
    filename: string;
    base64Data: string;
  }): Promise<SaveAttachmentResult> {
    const ext = input.filename.split(".").pop()?.toLowerCase() || "png";
    const mime =
      ext === "jpg" || ext === "jpeg"
        ? "image/jpeg"
        : ext === "webp"
          ? "image/webp"
          : ext === "gif"
            ? "image/gif"
            : ext === "svg"
              ? "image/svg+xml"
              : "image/png";
    const safeName = `img-${Date.now().toString().slice(-6)}.${ext}`;
    const relativePath = `../assets/${input.noteId}/${safeName}`;
    mockAssetStore[relativePath] = `data:${mime};base64,${input.base64Data}`;
    return {
      relative_path: relativePath,
      absolute_path: `${mockConfig.vault_path}/assets/${input.noteId}/${safeName}`,
    };
  },

  async getConfig(): Promise<GlobalConfig> {
    return { ...mockConfig };
  },

  async saveConfig(config: GlobalConfig): Promise<GlobalConfig> {
    mockConfig = { ...config };
    return { ...mockConfig };
  },

  async getEcosystemStatus(): Promise<EcosystemStatus> {
    return {
      cli_path: "/usr/local/bin/mote",
      cli_installed: true,
      mcp_json: buildMcpJson(),
      skill_installed: mockSkillInstalled,
      skill_paths: mockSkillInstalled
        ? ["~/.agents/skills/mote/SKILL.md", "~/.claude/skills/mote/SKILL.md"]
        : [],
      vault_path: mockConfig.vault_path,
      models_dir: "~/.config/mote/models",
      config_path: "~/.config/mote/config.toml",
      watcher_active: true,
    };
  },

  async installSkill(target?: string | null): Promise<InstallSkillResult> {
    mockSkillInstalled = true;
    const paths = target
      ? [target]
      : ["~/.agents/skills/mote/SKILL.md", "~/.claude/skills/mote/SKILL.md"];
    return {
      installed_paths: paths,
      installed_path: paths[0],
      message: "已安装 Mote SKILL.md 协作规范",
    };
  },

  async getModelStatus(): Promise<ModelPresetsSnapshot> {
    const preset = mockConfig.embedding_preset;
    const presets: ModelPresetsSnapshot["presets"] = [
      {
        preset: "embedding-gemma300m-q4",
        id: "embeddinggemma-300m-q4",
        display_name: "EmbeddingGemma-300M (Q4 · 默认均衡)",
        repo_id: "onnx-community/embeddinggemma-300m-ONNX",
        filename: "onnx/model_q4.onnx",
        dims: 512,
        max_context_tokens: 2048,
        approx_size_mb: 220,
        description: "默认推荐：2048 长上下文覆盖 95% 笔记免切块，中英混写表现均衡，空闲 60s 自动卸载释放内存。",
        download_url: "https://huggingface.co/onnx-community/embeddinggemma-300m-ONNX/resolve/main/onnx/model_q4.onnx",
        cache_path: "~/.config/mote/models/embeddinggemma-300m-q4/model_q4.onnx",
        cache_dir: "~/.config/mote/models/embeddinggemma-300m-q4",
        downloaded: false,
        local_size_bytes: null,
        files: [],
      },
      {
        preset: "bge-small-zh-v15-int8",
        id: "bge-small-zh-v1.5-int8",
        display_name: "bge-small-zh-v1.5 (INT8 · 极致轻量)",
        repo_id: "Xenova/bge-small-zh-v1.5",
        filename: "onnx/model_quantized.onnx",
        dims: 512,
        max_context_tokens: 512,
        approx_size_mb: 25,
        description: "极致轻量：约 25MB 体积，极速下载与加载，适合纯中文碎片速记与低内存设备。",
        download_url: "https://huggingface.co/Xenova/bge-small-zh-v1.5/resolve/main/onnx/model_quantized.onnx",
        cache_path: "~/.config/mote/models/bge-small-zh-v1.5-int8/model_quantized.onnx",
        cache_dir: "~/.config/mote/models/bge-small-zh-v1.5-int8",
        downloaded: false,
        local_size_bytes: null,
        files: [],
      },
      {
        preset: "qwen3-embedding06b-q4",
        id: "qwen3-embedding-0.6b-q4",
        display_name: "Qwen3-Embedding-0.6B (Q4 · 长文代码高精)",
        repo_id: "onnx-community/Qwen3-Embedding-0.6B-ONNX",
        filename: "onnx/model_q4.onnx",
        dims: 1024,
        max_context_tokens: 32768,
        approx_size_mb: 380,
        description: "高精度档：支持超长上下文与顶级中文/代码语义召回，约 380MB。",
        download_url: "https://huggingface.co/onnx-community/Qwen3-Embedding-0.6B-ONNX/resolve/main/onnx/model_q4.onnx",
        cache_path: "~/.config/mote/models/qwen3-embedding-0.6b-q4/model_q4.onnx",
        cache_dir: "~/.config/mote/models/qwen3-embedding-0.6b-q4",
        downloaded: false,
        local_size_bytes: null,
        files: [],
      },
      {
        preset: "lexical-only",
        id: "local-lexical-hash-v1",
        display_name: "本地词项引擎（零模型下载）",
        repo_id: "",
        filename: "",
        dims: 512,
        max_context_tokens: 8192,
        approx_size_mb: 0,
        description: "零权重纯离线词项+2-gram 特征向量，无模型下载开销，毫秒级响应。",
        download_url: "",
        cache_path: "~/.config/mote/models",
        cache_dir: "~/.config/mote/models",
        downloaded: true,
        local_size_bytes: 0,
        files: [],
      },
    ];
    return {
      status: {
        active_engine: "local-lexical",
        active_model_id: "local-lexical-hash-v1",
        configured_preset: preset,
        is_dense_semantic: false,
        onnx_compiled: true,
        fallback_reason:
          preset === "lexical-only"
            ? null
            : "模型尚未下载到本地，当前自动降级为 0MB 本地词项兜底引擎",
      },
      presets,
      hf_endpoint: mockConfig.hf_endpoint ?? "https://huggingface.co",
      cache_dir: "~/.config/mote/models",
    };
  },

  async downloadModel(
    preset: EmbeddingPreset,
    _hfEndpoint?: string | null,
  ): Promise<ModelPresetsSnapshot> {
    const progress: ModelDownloadProgress = {
      preset,
      model_id: preset,
      stage: "completed",
      file_name: "model.onnx",
      file_index: 1,
      total_files: 1,
      downloaded_bytes: 1024,
      total_bytes: 1024,
      percent: 100,
      message: "浏览器预览模式完成模拟下载",
    };
    emitMockEvent("model-download-progress", progress);
    mockConfig.embedding_preset = preset;
    return mockApi.getModelStatus();
  },

  async deleteModel(_preset: EmbeddingPreset): Promise<ModelPresetsSnapshot> {
    return mockApi.getModelStatus();
  },

  async listStream(params: StreamQueryParams = {}): Promise<StreamPage> {
    const all = buildMockStreamCards(params);
    const limit = Math.max(1, Math.min(200, params.limit ?? 40));

    let items: StreamCard[] = [];
    let hasMore = false;
    let hasNewer = false;

    if (params.anchorMonth) {
      const targetMonth = params.anchorMonth;
      const startIdx = all.findIndex((c) => c.note.created_at.slice(0, 7) <= targetMonth);
      if (startIdx >= 0) {
        items = all.slice(startIdx, startIdx + limit);
        hasNewer = startIdx > 0;
        hasMore = startIdx + limit < all.length;
      } else {
        items = [];
        hasNewer = all.length > 0;
        hasMore = false;
      }
    } else if (params.afterCreatedAt) {
      const newer = all.filter((c) => {
        const cmp = c.note.created_at.localeCompare(params.afterCreatedAt!);
        if (cmp > 0) return true;
        if (cmp === 0 && params.afterId) return c.note.id > params.afterId;
        return false;
      });
      hasNewer = newer.length > limit;
      items = newer.slice(Math.max(0, newer.length - limit));
      hasMore = all.length > newer.length;
    } else if (params.beforeCreatedAt) {
      const older = all.filter((c) => {
        const cmp = c.note.created_at.localeCompare(params.beforeCreatedAt!);
        if (cmp < 0) return true;
        if (cmp === 0 && params.beforeId) return c.note.id < params.beforeId;
        return false;
      });
      hasMore = older.length > limit;
      hasNewer = all.length > older.length;
      items = older.slice(0, limit);
    } else {
      hasMore = all.length > limit;
      hasNewer = false;
      items = all.slice(0, limit);
    }

    const first = items[0];
    const last = items[items.length - 1];
    return {
      items,
      has_more: hasMore,
      next_cursor_created_at: hasMore && last ? last.note.created_at : null,
      next_cursor_id: hasMore && last ? last.note.id : null,
      has_newer: hasNewer,
      prev_cursor_created_at: hasNewer && first ? first.note.created_at : null,
      prev_cursor_id: hasNewer && first ? first.note.id : null,
      total_matched: all.length,
    };
  },

  async getStreamCardsByIds(ids: string[]): Promise<StreamCard[]> {
    const cleaned = Array.from(new Set(ids.map((id) => id.trim()).filter(Boolean)));
    if (cleaned.length === 0) return [];
    const idSet = new Set(cleaned);
    const map = new Map<string, StreamCard>();
    for (const source of [mockNotes, mockTrash]) {
      for (const n of source) {
        if (!idSet.has(n.meta.id) || map.has(n.meta.id)) continue;
        const touch = mockTouchStore[n.meta.id];
        const lastTouched = touch?.last_touched_at ?? n.meta.updated_at;
        map.set(n.meta.id, {
          note: toSummary(n),
          body: n.body,
          last_touched_at: lastTouched,
          touch_count: touch?.touch_count ?? 0,
          patina_level: computeMockPatina(lastTouched),
        });
      }
    }
    return cleaned.map((id) => map.get(id)).filter((c): c is StreamCard => Boolean(c));
  },

  async getNoteCreatedAt(id: string): Promise<string | null> {
    const found =
      mockNotes.find((n) => n.meta.id === id) ??
      mockTrash.find((n) => n.meta.id === id);
    return found ? found.meta.created_at : null;
  },

  async listTimelineMonths(params: StreamQueryParams = {}): Promise<TimelineMonth[]> {
    const all = buildMockStreamCards(params);
    const map = new Map<string, TimelineMonth>();
    for (const c of all) {
      const month = c.note.created_at.slice(0, 7);
      const prev = map.get(month);
      if (!prev) {
        map.set(month, { month, count: 1, latest_created_at: c.note.created_at });
      } else {
        prev.count += 1;
        if (c.note.created_at > prev.latest_created_at) {
          prev.latest_created_at = c.note.created_at;
        }
      }
    }
    return [...map.values()].sort((a, b) => b.month.localeCompare(a.month));
  },

  async touchNote(id: string): Promise<void> {
    const prev = mockTouchStore[id];
    mockTouchStore[id] = {
      last_touched_at: new Date().toISOString(),
      touch_count: (prev?.touch_count ?? 0) + 1,
    };
  },

  async mergeNotes(targetId: string, sourceId: string): Promise<Note> {
    const targetIdx = mockNotes.findIndex((n) => n.meta.id === targetId);
    const sourceIdx = mockNotes.findIndex((n) => n.meta.id === sourceId);
    if (targetIdx < 0 || sourceIdx < 0) throw new Error("未找到要合并的笔记");
    const target = mockNotes[targetIdx];
    const source = mockNotes[sourceIdx];
    const mergedBody = [target.body.trimEnd(), source.body.trim()].filter(Boolean).join("\n\n");
    const topics = normalizeTopicList([...target.meta.topics, ...source.meta.topics]).slice(0, 1);
    const updated = await mockApi.updateNoteContent({
      id: targetId,
      body: mergedBody,
      title:
        target.meta.title_source === "auto" &&
        source.meta.title_source === "user" &&
        source.meta.title.trim()
          ? source.meta.title
          : null,
      expectedVersion: target.meta.version,
    });
    const organized = await mockApi.organizeNote({
      id: targetId,
      topics,
      lockTopics: target.meta.topics_locked || source.meta.topics_locked,
      forceOverrideLocked: true,
    });

    const mergedRecs: RecordingMeta[] = [...(target.meta.recordings ?? [])];
    const existingIds = new Set(mergedRecs.map((r) => r.id));
    for (const rec of source.meta.recordings ?? []) {
      const same = mergedRecs.some(
        (t) =>
          t.id === rec.id &&
          t.created_at === rec.created_at &&
          t.duration_secs === rec.duration_secs,
      );
      if (same) continue;
      let nextId = rec.id;
      let suffix = 2;
      while (existingIds.has(nextId)) {
        nextId = `${rec.id}-${suffix}`;
        suffix += 1;
      }
      existingIds.add(nextId);
      const cloned: RecordingMeta = {
        ...rec,
        id: nextId,
        audio_rel_path: `.mote/recordings/${targetId}/${nextId}.m4a`,
        transcript_rel_path: `.mote/recordings/${targetId}/${nextId}.transcript.md`,
      };
      mergedRecs.push(cloned);
      const srcSegs = mockTranscriptStore[`${sourceId}:${rec.id}`];
      if (srcSegs) {
        mockTranscriptStore[`${targetId}:${nextId}`] = srcSegs.map((s) => ({ ...s }));
      }
    }
    const latestIdx = mockNotes.findIndex((n) => n.meta.id === targetId);
    if (latestIdx >= 0) {
      mockNotes[latestIdx] = {
        ...mockNotes[latestIdx],
        meta: {
          ...mockNotes[latestIdx].meta,
          recordings: mergedRecs,
          has_audio: mergedRecs.length > 0,
        },
      };
    }

    await mockApi.trashNote(sourceId);
    const finalNote = latestIdx >= 0 ? mockNotes[latestIdx] : { ...updated, meta: organized.meta };
    return {
      ...finalNote,
      meta: {
        ...finalNote.meta,
        topics: [...finalNote.meta.topics],
        tags: [...finalNote.meta.tags],
        recordings: [...(finalNote.meta.recordings ?? [])],
      },
    };
  },

  async splitNote(id: string, firstBody: string, secondBody: string): Promise<[Note, Note]> {
    const orig = mockNotes.find((n) => n.meta.id === id);
    if (!orig) throw new Error("未找到要拆分的笔记");
    const origRecs = [...(orig.meta.recordings ?? [])];
    const first = await mockApi.updateNoteContent({
      id,
      body: firstBody,
      expectedVersion: orig.meta.version,
    });
    const second = await mockApi.createNote({
      body: secondBody,
      topics: orig.meta.topics.length ? orig.meta.topics : null,
      lockTopics: orig.meta.topics_locked,
    });
    if (origRecs.length > 0) {
      const clonedRecs: RecordingMeta[] = origRecs.map((rec) => {
        const srcSegs = mockTranscriptStore[`${id}:${rec.id}`];
        if (srcSegs) {
          mockTranscriptStore[`${second.meta.id}:${rec.id}`] = srcSegs.map((s) => ({ ...s }));
        }
        return {
          ...rec,
          audio_rel_path: `.mote/recordings/${second.meta.id}/${rec.id}.m4a`,
          transcript_rel_path: `.mote/recordings/${second.meta.id}/${rec.id}.transcript.md`,
        };
      });
      const secondIdx = mockNotes.findIndex((n) => n.meta.id === second.meta.id);
      if (secondIdx >= 0) {
        mockNotes[secondIdx] = {
          ...mockNotes[secondIdx],
          meta: {
            ...mockNotes[secondIdx].meta,
            recordings: clonedRecs,
            has_audio: true,
          },
        };
        second.meta = {
          ...mockNotes[secondIdx].meta,
          recordings: [...clonedRecs],
        };
      }
    }
    return [first, second];
  },

  async updatePinnedStreams(streams: string[]): Promise<GlobalConfig> {
    const cleaned = Array.from(new Set(streams.map((s) => s.trim()).filter(Boolean)));
    mockConfig = { ...mockConfig, pinned_streams: cleaned };
    return { ...mockConfig };
  },

  async deleteStream(
    name: string,
  ): Promise<{ config: GlobalConfig; updated_notes: number }> {
    const trimmed = name.trim();
    let updated = 0;
    for (const note of mockNotes) {
      const before = note.meta.topics.length;
      note.meta.topics = note.meta.topics.filter((t) => t !== trimmed);
      if (note.meta.topics.length !== before) {
        if (note.meta.topics.length === 0) note.meta.topics_locked = false;
        updated += 1;
      }
    }
    mockConfig = {
      ...mockConfig,
      pinned_streams: (mockConfig.pinned_streams ?? []).filter((s) => s !== trimmed),
    };
    return { config: { ...mockConfig }, updated_notes: updated };
  },

  async renameStream(
    fromName: string,
    toName: string,
  ): Promise<{ config: GlobalConfig; updated_notes: number }> {
    const from = fromName.trim();
    const to = toName.trim();
    let updated = 0;
    if (from && to && from !== to) {
      for (const note of mockNotes) {
        if (note.meta.topics.includes(from)) {
          note.meta.topics = Array.from(
            new Set(note.meta.topics.map((t) => (t === from ? to : t))),
          );
          updated += 1;
        }
      }
      mockConfig = {
        ...mockConfig,
        pinned_streams: Array.from(
          new Set((mockConfig.pinned_streams ?? []).map((s) => (s === from ? to : s))),
        ),
      };
    }
    return { config: { ...mockConfig }, updated_notes: updated };
  },

  async revealNoteInFinder(_id: string, _inTrash = false): Promise<void> {
    // 浏览器预览模式无本地 Finder
  },

  async testLlmConnection(params: {
    baseUrl: string;
    apiKey?: string | null;
    model: string;
  }): Promise<LlmConnectionTestResult> {
    return {
      ok: true,
      latency_ms: 42,
      model: params.model,
      endpoint: params.baseUrl,
      message: "预览模式模拟通过 · 42ms",
    };
  },

  async fetchLlmModels(_params: {
    baseUrl: string;
    apiKey?: string | null;
  }): Promise<string[]> {
    return [];
  },

  async hideQuickCapture(): Promise<void> {
    emitMockEvent("quick-capture-hidden");
  },

  async getAsrModelStatus(): Promise<AsrModelStatus> {
    const svDownloaded = Boolean(mockAsrDownloadedPresets["sense-voice-small-int8"]);
    return {
      downloaded: svDownloaded,
      preset: mockConfig.asr_preset ?? "sense-voice-small-int8",
      display_name: "Silero VAD v5 + SenseVoice-Small (INT8)",
      approx_size_mb: 230,
      local_size_bytes: svDownloaded ? 241_172_480 : null,
      cache_dir: "~/.config/mote/models/sense-voice-small-int8",
      files: [
        { remote_path: "silero_vad.onnx", local_name: "silero_vad.onnx", required: true },
        { remote_path: "model.int8.onnx", local_name: "model.int8.onnx", required: true },
        { remote_path: "tokens.txt", local_name: "tokens.txt", required: true },
      ],
      onnx_compiled: true,
      loaded: svDownloaded,
    };
  },

  async downloadAsrModel(): Promise<AsrModelStatus> {
    await mockApi.downloadAsrPreset({ preset: "sense-voice-small-int8", force: false });
    return mockApi.getAsrModelStatus();
  },

  async deleteAsrModel(): Promise<AsrModelStatus> {
    mockAsrDownloadedPresets["sense-voice-small-int8"] = false;
    return mockApi.getAsrModelStatus();
  },

  async getAsrPresetsSnapshot(): Promise<AsrPresetsSnapshot> {
    return buildMockAsrPresetsSnapshot();
  },

  async downloadAsrPreset(params: {
    preset: AsrPreset;
    force?: boolean;
  }): Promise<AsrDownloadAndCheckResult> {
    const isHigh = params.preset === "fun-asr-nano-2512-int8";
    const totalBytes = isHigh ? 1_069_547_520 : 241_172_480;
    const steps = [16, 44, 78, 100];
    for (let i = 0; i < steps.length; i += 1) {
      await new Promise((r) => setTimeout(r, 160));
      const pct = steps[i];
      const progress: AsrDownloadProgress = {
        preset: params.preset,
        stage: pct >= 100 ? "completed" : "downloading",
        file_name:
          pct < 25
            ? "silero_vad.onnx"
            : isHigh
              ? "llm.int8.onnx"
              : "model.int8.onnx",
        file_index: pct < 25 ? 1 : 2,
        total_files: 3,
        downloaded_bytes: Math.round((totalBytes * pct) / 100),
        total_bytes: totalBytes,
        percent: pct,
        message:
          pct >= 100
            ? "模型下载完成，正在执行冷启动自检…"
            : `正在下载 ${isHigh ? "Fun-ASR-Nano-2512" : "SenseVoice-Small"} ${pct}%`,
      };
      emitMockEvent("asr-model-download-progress", progress);
    }
    mockAsrDownloadedPresets[params.preset] = true;
    const smoke_test: AsrSmokeTestResult = {
      ok: true,
      preset: params.preset,
      load_ms: isHigh ? 1120 : 260,
      infer_ms: isHigh ? 240 : 28,
      rtf: isHigh ? 0.24 : 0.028,
      sample_text: "",
      message: "冷启动加载与前向推理自检通过（预览模式模拟）",
    };
    return {
      snapshot: buildMockAsrPresetsSnapshot(),
      smoke_test,
    };
  },

  async deleteAsrPreset(preset: AsrPreset): Promise<AsrPresetsSnapshot> {
    mockAsrDownloadedPresets[preset] = false;
    return buildMockAsrPresetsSnapshot();
  },

  async smokeTestAsrPreset(preset: AsrPreset): Promise<AsrSmokeTestResult> {
    await new Promise((r) => setTimeout(r, 260));
    const isHigh = preset === "fun-asr-nano-2512-int8";
    return {
      ok: true,
      preset,
      load_ms: isHigh ? 980 : 240,
      infer_ms: isHigh ? 210 : 25,
      rtf: isHigh ? 0.21 : 0.025,
      sample_text: "",
      message: "模型加载与推理链路正常（预览模式模拟）",
    };
  },

  async testAsrApiConnection(params: {
    baseUrl: string;
    apiKey?: string | null;
    model: string;
  }): Promise<AsrConnectionTestResult> {
    await new Promise((r) => setTimeout(r, 280));
    return {
      ok: true,
      latency_ms: 148,
      model: params.model,
      endpoint: params.baseUrl,
      message: "云端 ASR 接口连接成功 · 148ms（预览模式模拟）",
    };
  },

  async retranscribeNoteRecording(params: {
    noteId: string;
    recordingId: string;
    presetOverride?: AsrPreset | null;
  }): Promise<TranscriptResponse> {
    await new Promise((r) => setTimeout(r, 620));
    const note = mockNotes.find((n) => n.meta.id === params.noteId);
    const recording = note?.meta.recordings?.find((r) => r.id === params.recordingId);
    if (!recording) throw new Error("未找到对应的录音记录");
    const target = params.presetOverride ?? mockConfig.asr_preset ?? "sense-voice-small-int8";
    const engineLabel =
      target === "fun-asr-nano-2512-int8"
        ? "本地高精度 Fun-ASR-Nano"
        : target === "remote-api"
          ? `云端 ASR (${mockConfig.asr_api_model || "API"})`
          : "本地轻量 SenseVoice";
    const segments: TranscriptSegment[] = [
      {
        start_ms: 1000,
        end_ms: 4800,
        track: "me",
        text: `已使用「${engineLabel}」完成全段重新转写：今天下午三点评审 Redis 缓存和 API 方案，下周三前定稿。`,
      },
      {
        start_ms: 5200,
        end_ms: 9100,
        track: recording.dual_track ? "other" : "mixed",
        text: "收到，我们同步补齐压测基准和降级预案，评审完直接写入会议纪要。",
      },
    ];
    mockTranscriptStore[`${params.noteId}:${params.recordingId}`] = segments;
    return {
      recording,
      audio_abs_path: `${mockConfig.vault_path}/${recording.audio_rel_path}`,
      segments,
      raw_markdown: formatMockTranscriptMarkdown(segments),
    };
  },

  async checkAudioPermissions(): Promise<AudioPermissionStatus> {
    return {
      mic_status: "authorized",
      system_audio_supported: true,
      macos_version: "15.0 (预览模式)",
      hint: "建议佩戴耳机以获得最佳双轨分离效果",
    };
  },

  async startCardRecording(params: {
    noteId: string;
    captureMic: boolean;
    captureSystem: boolean;
  }): Promise<ActiveRecordingState> {
    if (mockActiveRecording) {
      throw new Error("当前已有正在进行的录制，请先结束后再开录新卡片");
    }
    const recId = `rec-${generateNoteId()}`;
    mockRecordingSegments = [];
    mockActiveRecording = {
      recording_id: recId,
      note_id: params.noteId,
      status: "recording",
      started_at: new Date().toISOString(),
      elapsed_secs: 0,
      capture_mic: params.captureMic,
      capture_system: params.captureSystem,
      model_ready: isMockActiveAsrReady(),
    };

    let ticks = 0;
    const mockLines: Array<{ track: "me" | "other"; text: string }> = [
      { track: "me", text: "今天主要对齐一下离线语音录制和会议纪要模板的交付节奏。" },
      { track: "other", text: "好的，Core Audio Process Tap 双轨采集这边接口已经锁定，输出 16kHz PCM。" },
      { track: "me", text: "太棒了，前端会同步把时间戳做成可点击跳转徽章，并无损保留手写要点。" },
    ];
    stopMockRecordingTimer();
    mockRecordingTimer = setInterval(() => {
      if (!mockActiveRecording || mockActiveRecording.status !== "recording") return;
      ticks += 1;
      const elapsed = Math.floor(ticks / 5);
      mockActiveRecording = { ...mockActiveRecording, elapsed_secs: elapsed };
      emitMockEvent("recording-level", {
        recording_id: mockActiveRecording.recording_id,
        note_id: mockActiveRecording.note_id,
        mic_level: mockActiveRecording.capture_mic ? 0.12 + Math.random() * 0.55 : 0,
        system_level: mockActiveRecording.capture_system ? 0.08 + Math.random() * 0.45 : 0,
        elapsed_secs: elapsed,
      });
      if (isMockActiveAsrReady() && ticks % 15 === 0) {
        const idx = Math.floor(ticks / 15) - 1;
        if (idx < mockLines.length) {
          const item = mockLines[idx];
          const seg: TranscriptSegment = {
            start_ms: Math.max(0, (elapsed - 2) * 1000),
            end_ms: elapsed * 1000,
            track: item.track,
            text: item.text,
          };
          mockRecordingSegments.push(seg);
          emitMockEvent("recording-segment", {
            recording_id: mockActiveRecording.recording_id,
            note_id: mockActiveRecording.note_id,
            segment: seg,
          });
        }
      }
    }, 200);

    return { ...mockActiveRecording };
  },

  async pauseCardRecording(): Promise<ActiveRecordingState> {
    if (!mockActiveRecording) throw new Error("当前没有进行中的录音");
    mockActiveRecording = { ...mockActiveRecording, status: "paused" };
    return { ...mockActiveRecording };
  },

  async resumeCardRecording(): Promise<ActiveRecordingState> {
    if (!mockActiveRecording) throw new Error("当前没有进行中的录音");
    mockActiveRecording = { ...mockActiveRecording, status: "recording" };
    return { ...mockActiveRecording };
  },

  async stopCardRecording(): Promise<StopRecordingResult> {
    stopMockRecordingTimer();
    const active = mockActiveRecording;
    if (!active) throw new Error("当前没有进行中的录音");
    mockActiveRecording = null;

    const noteIdx = mockNotes.findIndex((n) => n.meta.id === active.note_id);
    if (noteIdx < 0) throw new Error(`未找到笔记: ${active.note_id}`);

    const recMeta: RecordingMeta = {
      id: active.recording_id,
      created_at: active.started_at,
      duration_secs: Math.max(1, active.elapsed_secs),
      audio_rel_path: `.mote/recordings/${active.note_id}/${active.recording_id}.m4a`,
      transcript_rel_path: `.mote/recordings/${active.note_id}/${active.recording_id}.transcript.md`,
      dual_track: active.capture_mic && active.capture_system,
      template_id: null,
    };

    const segments =
      mockRecordingSegments.length > 0
        ? [...mockRecordingSegments]
        : [
            {
              start_ms: 1000,
              end_ms: 4000,
              track: "me" as const,
              text: "这是一段浏览器预览模式下的示例逐字稿，可在桌面端体验真实离线转写。",
            },
          ];
    mockTranscriptStore[`${active.note_id}:${active.recording_id}`] = segments;

    const current = mockNotes[noteIdx];
    const nextRecordings = [...(current.meta.recordings ?? []), recMeta];
    const updated: Note = {
      ...current,
      meta: {
        ...current.meta,
        has_audio: true,
        recordings: nextRecordings,
        updated_at: new Date().toISOString(),
        version: current.meta.version + 1,
      },
    };
    mockNotes[noteIdx] = updated;
    return { note: updated, recording: recMeta, segments };
  },

  async getActiveRecordingState(): Promise<ActiveRecordingState | null> {
    return mockActiveRecording ? { ...mockActiveRecording } : null;
  },

  async getNoteTranscript(params: {
    noteId: string;
    recordingId: string;
  }): Promise<TranscriptResponse> {
    const note = mockNotes.find((n) => n.meta.id === params.noteId);
    const recording = note?.meta.recordings?.find((r) => r.id === params.recordingId);
    if (!recording) throw new Error("未找到对应的录音记录");
    const segments = mockTranscriptStore[`${params.noteId}:${params.recordingId}`] ?? [];
    return {
      recording,
      audio_abs_path: `${mockConfig.vault_path}/${recording.audio_rel_path}`,
      segments,
      raw_markdown: formatMockTranscriptMarkdown(segments),
    };
  },

  async deleteNoteRecording(params: {
    noteId: string;
    recordingId: string;
  }): Promise<Note> {
    const noteIdx = mockNotes.findIndex((n) => n.meta.id === params.noteId);
    if (noteIdx < 0) throw new Error(`未找到笔记: ${params.noteId}`);
    const current = mockNotes[noteIdx];
    const nextRecordings = (current.meta.recordings ?? []).filter(
      (r) => r.id !== params.recordingId,
    );
    delete mockTranscriptStore[`${params.noteId}:${params.recordingId}`];
    const updated: Note = {
      ...current,
      meta: {
        ...current.meta,
        recordings: nextRecordings,
        has_audio: nextRecordings.length > 0,
        updated_at: new Date().toISOString(),
        version: current.meta.version + 1,
      },
    };
    mockNotes[noteIdx] = updated;
    return updated;
  },

  async listMeetingTemplates(): Promise<MeetingTemplate[]> {
    return mockTemplates.map((t) => ({ ...t }));
  },

  async saveMeetingTemplate(input: SaveTemplateInput): Promise<MeetingTemplate> {
    const nowIso = new Date().toISOString();
    const id =
      input.id?.trim() ||
      `custom-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 5)}`;
    const existingIdx = mockTemplates.findIndex((t) => t.id === id);
    const saved: MeetingTemplate = {
      id,
      name: input.name.trim(),
      description: input.description.trim(),
      category: input.category.trim() || "自定义",
      builtin: existingIdx >= 0 ? mockTemplates[existingIdx].builtin : false,
      system_prompt: input.system_prompt,
      output_structure: input.output_structure,
      updated_at: nowIso,
    };
    if (existingIdx >= 0) {
      mockTemplates[existingIdx] = saved;
    } else {
      mockTemplates.push(saved);
    }
    return { ...saved };
  },

  async deleteMeetingTemplate(id: string): Promise<MeetingTemplate[]> {
    mockTemplates = mockTemplates.filter((t) => t.id !== id || t.builtin);
    return mockTemplates.map((t) => ({ ...t }));
  },

  async resetBuiltinTemplate(id: string): Promise<MeetingTemplate> {
    const preset = MOCK_BUILTIN_TEMPLATES.find((t) => t.id === id);
    if (!preset) throw new Error(`未找到内置模板: ${id}`);
    const reset = { ...preset, updated_at: new Date().toISOString() };
    const idx = mockTemplates.findIndex((t) => t.id === id);
    if (idx >= 0) mockTemplates[idx] = reset;
    else mockTemplates.unshift(reset);
    return reset;
  },

  async generateMeetingSummary(params: {
    noteId: string;
    recordingId: string;
    templateId: string;
    applyMode?: SummaryApplyMode | null;
  }): Promise<Note> {
    const noteIdx = mockNotes.findIndex((n) => n.meta.id === params.noteId);
    if (noteIdx < 0) throw new Error(`未找到笔记: ${params.noteId}`);
    const tpl =
      mockTemplates.find((t) => t.id === params.templateId) ?? mockTemplates[0];
    const chunks = [
      `## ${tpl?.name ?? "会议纪要"}\n`,
      `- **会议概览**：围绕离线双轨录音转写与模板化纪要整理达成一致 [00:01]\n`,
      `- **核心结论**：采用本地 SenseVoice 离线识别 + 云端 LLM 模板整理，无损保留手写要点 [00:03]\n`,
      `\n### 行动项\n`,
      `- [ ] [我] 完成卡片语音条与时间戳跳转联调 [00:04]\n`,
    ];
    let full = "";
    for (const chunk of chunks) {
      await new Promise((r) => setTimeout(r, 160));
      full += chunk;
      emitMockEvent("meeting-summary-delta", {
        note_id: params.noteId,
        recording_id: params.recordingId,
        template_id: params.templateId,
        delta: chunk,
        done: false,
      });
    }
    emitMockEvent("meeting-summary-delta", {
      note_id: params.noteId,
      recording_id: params.recordingId,
      template_id: params.templateId,
      delta: "",
      done: true,
    });

    const current = mockNotes[noteIdx];
    const nextBody = applyMockSummaryBlock(
      current.body,
      full,
      params.applyMode ?? "replace-summary-block",
    );
    const nextRecs = (current.meta.recordings ?? []).map((r) =>
      r.id === params.recordingId ? { ...r, template_id: params.templateId } : r,
    );
    const updated: Note = {
      ...current,
      body: nextBody,
      meta: {
        ...current.meta,
        recordings: nextRecs,
        updated_at: new Date().toISOString(),
        version: current.meta.version + 1,
      },
    };
    mockNotes[noteIdx] = updated;
    return updated;
  },

  async getAppInfo(): Promise<AppInfoDto> {
    return {
      name: "Mote",
      version: MOCK_APP_VERSION,
      os: "macos",
      arch: "aarch64",
      platform_label: "macOS (Browser Preview)",
      is_dev: true,
      in_app_update_ready: false,
      repository_url: "https://github.com/fanjiashun/mote",
      releases_url: "https://github.com/fanjiashun/mote/releases",
      cli_version: MOCK_APP_VERSION,
    };
  },

  async getUpdateState(): Promise<UpdateStateDto> {
    return { ...mockUpdateState };
  },

  async checkForUpdates(manual = true): Promise<UpdateStateDto> {
    mockUpdateState = {
      ...mockUpdateState,
      status: "checking",
      error: null,
      manual,
    };
    emitMockEvent("update-state-changed", mockUpdateState);
    await new Promise((resolve) => setTimeout(resolve, 420));
    mockUpdateState = {
      ...mockUpdateState,
      status: "up_to_date",
      available: null,
      downloaded_bytes: 0,
      total_bytes: null,
      progress_percent: null,
      last_checked_at: new Date().toISOString(),
      error: null,
      manual,
    };
    emitMockEvent("update-state-changed", mockUpdateState);
    return { ...mockUpdateState };
  },

  async downloadUpdate(): Promise<UpdateStateDto> {
    return { ...mockUpdateState };
  },

  async installUpdateAndRestart(): Promise<void> {
    return;
  },

  async openReleasePage(url?: string | null): Promise<void> {
    const target = url?.trim() || "https://github.com/fanjiashun/mote/releases";
    if (typeof window !== "undefined") {
      window.open(target, "_blank", "noopener,noreferrer");
    }
  },

  async listenEvent<T = unknown>(
    eventName: string,
    handler: (payload: T) => void,
  ): Promise<UnlistenFn> {
    let set = mockEventListeners.get(eventName);
    if (!set) {
      set = new Set();
      mockEventListeners.set(eventName, set);
    }
    const wrapped = (payload: unknown) => handler(payload as T);
    set.add(wrapped);
    return () => {
      set?.delete(wrapped);
    };
  },
};
