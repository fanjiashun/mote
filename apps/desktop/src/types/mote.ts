export type TitleSource = "user" | "auto";
export type NoteKind = "note" | "meeting" | "todo" | "idea" | "reference";
export type ThemePreference = "system" | "light" | "dark";
export type SearchMode = "keyword" | "semantic" | "hybrid";
export type MatchKind = "keyword" | "semantic" | "hybrid";

export type EmbeddingPreset =
  | "embedding-gemma300m-q4"
  | "bge-small-zh-v15-int8"
  | "qwen3-embedding06b-q4"
  | "lexical-only";

export type AsrPreset =
  | "sense-voice-small-int8"
  | "fun-asr-nano-2512-int8"
  | "remote-api"
  | "disabled";
export type AudioTrack = "me" | "other" | "mixed";
export type SummaryApplyMode = "replace-summary-block" | "append" | "replace-body";

export interface RecordingMeta {
  id: string;
  created_at: string;
  duration_secs: number;
  audio_rel_path: string;
  transcript_rel_path: string;
  dual_track: boolean;
  template_id?: string | null;
}

export interface TranscriptSegment {
  start_ms: number;
  end_ms: number;
  track: AudioTrack;
  text: string;
}

export interface NoteMeta {
  id: string;
  title: string;
  title_source: TitleSource;
  created_at: string;
  updated_at: string;
  deleted_at?: string | null;
  version: number;
  topics: string[];
  topics_locked: boolean;
  topic_sources?: Record<string, TopicSource>;
  tags: string[];
  summary: string;
  has_image: boolean;
  has_code: boolean;
  has_todo: boolean;
  has_link: boolean;
  has_audio?: boolean;
  note_kind?: NoteKind;
  recordings?: RecordingMeta[];
}

export interface Note {
  meta: NoteMeta;
  body: string;
  path: string;
}

export interface NoteSummary {
  id: string;
  title: string;
  title_source: TitleSource;
  summary: string;
  created_at: string;
  updated_at: string;
  deleted_at?: string | null;
  version: number;
  topics: string[];
  topics_locked: boolean;
  tags: string[];
  has_image: boolean;
  has_code: boolean;
  has_todo: boolean;
  has_link: boolean;
  has_audio?: boolean;
  note_kind?: NoteKind;
  recording_count?: number;
}

export type TopicSource = "manual" | "imported" | "ai";

export type KeywordRuleMode = "include" | "exclude";

export interface TopicKeywordRule {
  id: string;
  keyword: string;
  topic: string;
  mode: KeywordRuleMode;
}

export interface ClassificationRules {
  stream_descriptions: Record<string, string>;
  keyword_rules: TopicKeywordRule[];
}

export interface MarkStreamSourceResult {
  topic: string;
  source: TopicSource;
  updated_notes: number;
}

export interface TopicInfo {
  name: string;
  note_count: number;
  last_updated?: string | null;
  active: boolean;
  has_manual_or_imported?: boolean;
}

export interface TaxonomyOverview {
  active_topics: TopicInfo[];
  archived_topics: TopicInfo[];
  top_tags: [string, number][];
  total_notes: number;
  uncategorized_count: number;
  correction_count: number;
}

export interface SearchHit {
  note: NoteSummary;
  snippet: string;
  match_line?: number | null;
  score: number;
  match_kind: MatchKind;
  soft_matched?: boolean;
}

export interface AskCitation {
  index: number;
  note_id: string;
  title: string;
  snippet: string;
}

export interface ParsedNaturalQuery {
  raw_query: string;
  semantic_query: string;
  topic?: string | null;
  topics?: string[];
  note_kind_hint?: string | null;
  has_todo?: boolean | null;
  since?: string | null;
  until?: string | null;
  time_label?: string | null;
}

export interface AskNotesResponse {
  answer: string;
  used_llm: boolean;
  citations: AskCitation[];
  parsed_query?: ParsedNaturalQuery | null;
}

export interface RelatedNote {
  note: NoteSummary;
  similarity: number;
  reason: string;
}

export interface RelatedNotesResult {
  items: RelatedNote[];
  total: number;
  has_more: boolean;
}

export type AuditChangeKind =
  | "fix_misplaced"
  | "remove_noise_tag"
  | "assign_uncategorized"
  | "merge_stream";

export interface StreamMergeProposal {
  from_topics: string[];
  target_topic: string;
  affected_count: number;
  reason: string;
  default_selected?: boolean;
  proposal_kind?: string;
}

export interface NoteClassificationChange {
  note_id: string;
  title: string;
  snippet: string;
  old_topics: string[];
  new_topics: string[];
  change_kind: AuditChangeKind;
  reason: string;
  confidence: number;
  default_selected?: boolean;
  is_new_stream?: boolean;
  new_stream_names?: string[];
  touches_imported?: boolean;
}

export interface ClassificationAuditSummary {
  total_notes: number;
  locked_count: number;
  kept_count: number;
  fix_misplaced_count: number;
  remove_noise_count: number;
  assign_uncategorized_count: number;
  merge_streams_count: number;
  used_llm: boolean;
  model_engine: string;
}

export interface ClassificationAuditReport {
  audit_id: string;
  generated_at: string;
  summary: ClassificationAuditSummary;
  stream_merges: StreamMergeProposal[];
  changes: NoteClassificationChange[];
}

export interface ClassificationAuditProgress {
  stage: string;
  processed: number;
  total: number;
  message: string;
}

export interface ApplyAuditNoteChange {
  note_id: string;
  old_topics: string[];
  new_topics: string[];
}

export interface ApplyAuditResult {
  audit_id: string;
  updated_notes: number;
  merged_streams: number;
  skipped_changed_notes: number;
  can_undo: boolean;
}

export interface UndoAuditResult {
  audit_id: string;
  restored_notes: number;
  skipped_modified_notes: number;
}

export interface VaultChangedEvent {
  paths?: string[];
  note_id?: string | null;
}

export interface SaveAttachmentResult {
  relative_path: string;
  absolute_path: string;
}

export interface LlmConnectionTestResult {
  ok: boolean;
  latency_ms: number;
  model: string;
  endpoint: string;
  message: string;
}

export interface GlobalConfig {
  vault_path: string;
  trash_retention_days: number;
  embedding_preset: EmbeddingPreset;
  hf_endpoint?: string | null;
  active_topic_days: number;
  theme?: ThemePreference;
  quick_capture_shortcut?: string;
  quick_search_shortcut?: string | null;
  auto_organize_enabled?: boolean;
  audit_allow_modify_manual?: boolean;
  audit_treat_imported_as_manual?: boolean;
  auto_create_stream_enabled?: boolean;
  audit_split_mixed_streams?: boolean;
  short_note_fallback_mode?: "quick_notes" | "uncategorized" | (string & {});
  custom_classification_prompt?: string;
  llm_base_url?: string | null;
  llm_api_key?: string | null;
  llm_model?: string | null;
  embedding_base_url?: string | null;
  embedding_api_key?: string | null;
  embedding_api_model?: string | null;
  pinned_streams?: string[];
  sidebar_stream_limit?: number;
  asr_preset?: AsrPreset;
  asr_language?: string;
  asr_api_base_url?: string | null;
  asr_api_key?: string | null;
  asr_api_model?: string | null;
  asr_api_prompt?: string | null;
  recording_default_template?: string;
  document_writing_style?: WritingStyle;
  auto_check_updates?: boolean;
  ignored_update_version?: string | null;
}

export interface AppStateDto {
  vault_path: string;
  config: GlobalConfig;
  taxonomy: TaxonomyOverview;
  trash_count: number;
  note_count?: number;
}

export interface EcosystemStatus {
  cli_path?: string | null;
  cli_installed: boolean;
  mcp_json?: string;
  mcp_config_json?: string;
  skill_installed: boolean;
  skill_paths?: string[];
  skill_path?: string | null;
  vault_path: string;
  models_dir?: string;
  config_path?: string;
  watcher_active?: boolean;
}

export interface InstallSkillResult {
  installed_paths?: string[];
  installed_path?: string;
  message?: string;
}

export interface SearchNotesParams {
  query: string;
  topic?: string | null;
  topics?: string[] | null;
  softTopics?: boolean | null;
  tag?: string | null;
  uncategorizedOnly?: boolean | null;
  hasImage?: boolean | null;
  hasCode?: boolean | null;
  hasTodo?: boolean | null;
  hasLink?: boolean | null;
  noteKind?: NoteKind | null;
  since?: string | null;
  until?: string | null;
  days?: number | null;
  limit?: number | null;
  offset?: number | null;
  mode?: SearchMode | null;
}

export interface ModelFileSpec {
  remote_path: string;
  local_name: string;
  required: boolean;
}

export interface LocalModelPresetInfo {
  preset: EmbeddingPreset;
  id: string;
  display_name: string;
  repo_id: string;
  filename: string;
  dims: number;
  max_context_tokens: number;
  approx_size_mb: number;
  description: string;
  download_url: string;
  cache_path: string;
  cache_dir: string;
  downloaded: boolean;
  local_size_bytes?: number | null;
  files: ModelFileSpec[];
}

export interface ActiveEmbeddingStatus {
  active_engine: "local-onnx" | "remote-http" | "local-lexical" | string;
  active_model_id: string;
  configured_preset: EmbeddingPreset;
  is_dense_semantic: boolean;
  onnx_compiled: boolean;
  fallback_reason?: string | null;
}

export interface ModelPresetsSnapshot {
  status: ActiveEmbeddingStatus;
  presets: LocalModelPresetInfo[];
  hf_endpoint: string;
  cache_dir: string;
}

export interface ModelDownloadProgress {
  preset: EmbeddingPreset;
  model_id: string;
  stage: "downloading" | "reindexing" | "completed" | "error" | string;
  file_name: string;
  file_index: number;
  total_files: number;
  downloaded_bytes: number;
  total_bytes: number;
  percent: number;
  message?: string | null;
}

export type SidebarView =
  | { kind: "all" }
  | { kind: "explorer" }
  | { kind: "topic"; topic: string }
  | { kind: "trash" };

export function normalizeTopicList(raw: Iterable<string | null | undefined>): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of raw) {
    const cleaned = (item ?? "").trim();
    if (!cleaned || seen.has(cleaned)) continue;
    seen.add(cleaned);
    out.push(cleaned);
  }
  return out;
}

export function getViewTopics(view: SidebarView): string[] {
  if (view.kind !== "topic") return [];
  const cleaned = view.topic.trim();
  return cleaned ? [cleaned] : [];
}

export function makeTopicView(topics: string[]): SidebarView {
  const cleaned = normalizeTopicList(topics);
  if (cleaned.length === 0) return { kind: "all" };
  return { kind: "topic", topic: cleaned[0] };
}

export function getParsedQueryTopics(
  parsed?: Pick<ParsedNaturalQuery, "topic" | "topics"> | null,
): string[] {
  if (!parsed) return [];
  return normalizeTopicList([...(parsed.topics ?? []), parsed.topic]).slice(0, 1);
}

export interface StreamCard {
  note: NoteSummary;
  body: string;
  last_touched_at: string;
  touch_count: number;
  /** 纸张氧化阶梯：0=鲜活(<3天), 1=微温(3~14天), 2=沉淀(14~60天), 3=氧化(>=60天) */
  patina_level: 0 | 1 | 2 | 3 | number;
}

export interface StreamQueryParams {
  topic?: string | null;
  topics?: string[] | null;
  tag?: string | null;
  query?: string | null;
  hasImage?: boolean | null;
  hasCode?: boolean | null;
  hasTodo?: boolean | null;
  hasLink?: boolean | null;
  noteKind?: NoteKind | null;
  uncategorizedOnly?: boolean;
  inTrash?: boolean;
  beforeCreatedAt?: string | null;
  beforeId?: string | null;
  afterCreatedAt?: string | null;
  afterId?: string | null;
  anchorMonth?: string | null;
  limit?: number | null;
}

export interface StreamPage {
  items: StreamCard[];
  has_more: boolean;
  next_cursor_created_at?: string | null;
  next_cursor_id?: string | null;
  has_newer?: boolean;
  prev_cursor_created_at?: string | null;
  prev_cursor_id?: string | null;
  total_matched: number;
}

export interface TimelineMonth {
  month: string;
  count: number;
  latest_created_at: string;
}

export interface StreamLens {
  query: string;
  hasTodo: boolean;
  hasImage: boolean;
  hasCode: boolean;
  hasLink: boolean;
  uncategorizedOnly: boolean;
  noteKind: NoteKind | null;
}

export type StreamDensity = "comfortable" | "compact";

// ============================================================================
// 离线语音录制（ASR）与会议纪要模板类型契约
// ============================================================================

export interface AsrModelStatus {
  downloaded: boolean;
  preset: AsrPreset;
  display_name: string;
  approx_size_mb: number;
  local_size_bytes?: number | null;
  cache_dir: string;
  files: ModelFileSpec[];
  onnx_compiled: boolean;
  loaded: boolean;
}

export interface SystemHardwareSummary {
  arch: string;
  cpu_brand: string;
  physical_cores: number;
  total_memory_gb: number;
  available_memory_gb: number;
  disk_free_gb: number;
}

export type AsrHardwareCheckLevel = "recommended" | "caution" | "blocked";

export interface AsrHardwareCheck {
  level: AsrHardwareCheckLevel;
  can_download: boolean;
  requires_confirmation: boolean;
  headline: string;
  reasons: string[];
}

export interface AsrPresetInfo {
  preset: AsrPreset;
  display_name: string;
  badge: string;
  approx_size_mb: number;
  description: string;
  downloaded: boolean;
  local_size_bytes?: number | null;
  loaded: boolean;
  cache_dir: string;
  files: ModelFileSpec[];
  hardware_check: AsrHardwareCheck;
}

export interface AsrPresetsSnapshot {
  active_preset: AsrPreset;
  presets: AsrPresetInfo[];
  hardware: SystemHardwareSummary;
  remote_configured: boolean;
  cache_dir: string;
  hf_endpoint: string;
  onnx_compiled: boolean;
}

export interface AsrSmokeTestResult {
  ok: boolean;
  preset: AsrPreset;
  load_ms: number;
  infer_ms: number;
  rtf: number;
  sample_text: string;
  message: string;
}

export interface AsrDownloadAndCheckResult {
  snapshot: AsrPresetsSnapshot;
  smoke_test: AsrSmokeTestResult;
}

export interface AsrConnectionTestResult {
  ok: boolean;
  latency_ms: number;
  model: string;
  endpoint: string;
  message: string;
}

export interface AsrDownloadProgress {
  preset: AsrPreset;
  stage: "downloading" | "completed" | "error" | string;
  file_name: string;
  file_index: number;
  total_files: number;
  downloaded_bytes: number;
  total_bytes: number;
  percent: number;
  message?: string | null;
}

export interface AudioPermissionStatus {
  mic_status: "authorized" | "denied" | "not_determined" | "restricted" | string;
  system_audio_supported: boolean;
  macos_version: string;
  hint?: string | null;
}

export interface ActiveRecordingState {
  recording_id: string;
  note_id: string;
  status: "recording" | "paused" | "stopping" | string;
  started_at: string;
  elapsed_secs: number;
  capture_mic: boolean;
  capture_system: boolean;
  model_ready: boolean;
}

export interface StopRecordingResult {
  note: Note;
  recording: RecordingMeta;
  segments: TranscriptSegment[];
}

export interface ImportRecordingResult {
  note: Note;
  recording: RecordingMeta;
  audio_abs_path: string;
  source_file_name: string;
}

export interface TranscriptResponse {
  recording: RecordingMeta;
  audio_abs_path: string;
  segments: TranscriptSegment[];
  raw_markdown: string;
}

export type DocxRowKind =
  | "normal"
  | "spacer"
  | "dynamic_header"
  | "dynamic_template_row"
  | "dropped_sample_row";

export type DocxCellRole =
  | "static_label"
  | "field_slot"
  | "rich_block_slot"
  | "dynamic_cell"
  | "spacer";

export interface DocxCellLayout {
  cell_index: number;
  colspan: number;
  rowspan: number;
  vmerge_continue?: boolean;
  bg_color?: string | null;
  align?: string | null;
  bold?: boolean;
  role: DocxCellRole;
  label_text: string;
  slot_key?: string | null;
  preserve_prefix?: string | null;
  placeholder: string;
  sub_headings?: string[];
}

export interface DocxRowLayout {
  row_index: number;
  kind: DocxRowKind;
  cells: DocxCellLayout[];
}

export interface DocxDynamicTableGroup {
  section_key: string;
  header_row_index: number;
  template_row_index: number;
  drop_row_indices: number[];
  columns: string[];
}

export interface DocxTableLayout {
  table_index: number;
  col_count: number;
  col_width_percents: number[];
  has_double_border?: boolean;
  rows: DocxRowLayout[];
  dynamic_groups: DocxDynamicTableGroup[];
}

export interface DocxTemplateLayout {
  has_tables: boolean;
  header_text?: string | null;
  footer_text?: string | null;
  has_header_media?: boolean;
  has_footer_media?: boolean;
  tables: DocxTableLayout[];
}

export interface MeetingTemplate {
  id: string;
  name: string;
  description: string;
  category: string;
  builtin: boolean;
  default_style?: string | null;
  header_text?: string | null;
  footer_text?: string | null;
  has_docx_template?: boolean;
  docx_layout?: DocxTemplateLayout | null;
  system_prompt: string;
  output_structure: string;
  updated_at: string;
}

export interface SaveTemplateInput {
  id?: string | null;
  name: string;
  description: string;
  category: string;
  default_style?: string | null;
  header_text?: string | null;
  footer_text?: string | null;
  docx_template_base64?: string | null;
  docx_layout?: DocxTemplateLayout | null;
  system_prompt: string;
  output_structure: string;
}

export interface RecordingLevelEvent {
  recording_id: string;
  note_id: string;
  mic_level: number;
  system_level: number;
  elapsed_secs: number;
}

export interface RecordingSegmentEvent {
  recording_id: string;
  note_id: string;
  segment: TranscriptSegment;
}

export interface RetranscribeProgressEvent {
  note_id: string;
  recording_id: string;
  preset: AsrPreset;
  processed_ms: number;
  total_ms: number;
  percent: number;
  new_segments: TranscriptSegment[];
  total_segments: number;
}

export interface RecordingErrorEvent {
  recording_id: string;
  note_id: string;
  message: string;
}

export interface MeetingSummaryDeltaEvent {
  note_id: string;
  recording_id: string;
  template_id: string;
  delta: string;
  done: boolean;
}

export type UpdateStatus =
  | "idle"
  | "checking"
  | "up_to_date"
  | "available"
  | "downloading"
  | "ready_to_install"
  | "installing"
  | "error";

export type UpdateMode = "in_app" | "external_release";

export interface UpdateReleaseInfo {
  version: string;
  pub_date?: string | null;
  notes?: string | null;
  download_url?: string | null;
  release_url: string;
  asset_size?: number | null;
  mode: UpdateMode;
}

export interface UpdateStateDto {
  status: UpdateStatus;
  current_version: string;
  available?: UpdateReleaseInfo | null;
  downloaded_bytes: number;
  total_bytes?: number | null;
  progress_percent?: number | null;
  last_checked_at?: string | null;
  error?: string | null;
  manual: boolean;
}

export interface AppInfoDto {
  name: string;
  version: string;
  os: string;
  arch: string;
  platform_label: string;
  is_dev: boolean;
  in_app_update_ready: boolean;
  repository_url: string;
  releases_url: string;
  cli_version?: string | null;
}

export interface ExportDocxResult {
  saved: boolean;
  path?: string | null;
  file_name?: string | null;
}

export type WritingStyle = string;

export interface WritingStyleItem {
  id: string;
  name: string;
  description: string;
  prompt: string;
  builtin: boolean;
  updated_at: string;
}

export interface SaveWritingStyleInput {
  id?: string | null;
  name: string;
  description: string;
  prompt: string;
}

export type PreferenceCategory = "structure" | "tone" | "terminology";
export type PreferenceStatus = "candidate" | "active";

export interface LearnedPreference {
  id: string;
  category: PreferenceCategory;
  scope: string;
  rule: string;
  wrong_term?: string | null;
  correct_term?: string | null;
  hits: number;
  status: PreferenceStatus;
  synced_to_hotwords: boolean;
  created_at: string;
  updated_at: string;
}

export interface LearnedPreferencesUpdatedEvent {
  added_candidates: number;
  updated_hits: number;
  promoted_to_active: number;
  newly_synced_hotwords: string[];
}

export interface ExtractedSampleDocument {
  file_name: string;
  format: string;
  text: string;
  char_count: number;
  header_text?: string | null;
  footer_text?: string | null;
  docx_layout?: DocxTemplateLayout | null;
}

export interface DistilledTemplateDraft {
  name: string;
  category: string;
  description: string;
  default_style?: string | null;
  header_text?: string | null;
  footer_text?: string | null;
  docx_layout?: DocxTemplateLayout | null;
  system_prompt: string;
  output_structure: string;
  used_llm: boolean;
}

export type RevisionSource =
  | "create"
  | "edit"
  | "ai_generate"
  | "delete_notes"
  | "delete_generated"
  | "restore"
  | "external_edit";

export interface NoteRevisionSummary {
  id: number;
  note_id: string;
  note_title: string;
  primary_topic: string;
  source: RevisionSource;
  detail: string;
  created_at: string;
  updated_at: string;
  before_title: string;
  after_title: string;
  added_chars: number;
  removed_chars: number;
}

export interface NoteRevisionDetail {
  summary: NoteRevisionSummary;
  before_body: string;
  after_body: string;
}
