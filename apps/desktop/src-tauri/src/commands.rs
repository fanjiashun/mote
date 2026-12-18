use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use base64::Engine as _;
use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone};
use mote_core::config::{expand_tilde, AsrPreset};
use mote_core::frontmatter::{fallback_meta_from_raw, parse_note_file, validate_note_id};
use mote_core::local_asr::{
    parse_transcript_markdown, AsrConnectionTestResult, AsrModelStatus, AsrPresetsSnapshot,
    AsrSmokeTestResult, RemoteAsrClient,
};
use mote_core::model::{RecordingMeta, TranscriptSegment};
use mote_core::organize::{analyze_body, infer_note_kind, load_taxonomy_store};
use mote_core::storage::write_atomic;
use mote_core::templates::{
    self, apply_summary_to_body, generate_meeting_summary_streaming, MeetingTemplate,
    SaveTemplateInput, SummaryApplyMode,
};
use mote_core::vault::build_local_ask_summary;
use mote_core::{
    parse_natural_query as parse_natural_query_core, ApplyAuditNoteChange, ApplyAuditResult,
    AskCitation, AskNotesResponse, ClassificationAuditReport, ClassificationRules, CreateNoteInput,
    EmbeddingPreset, GlobalConfig, ListNotesFilter, LlmClient, LlmConnectionTestResult,
    LocalModelManager, MarkStreamSourceResult, ModelDownloadProgress, ModelPresetsSnapshot, Note,
    NoteKind, NoteSummary, OrganizeNoteInput, ParsedNaturalQuery, RelatedNotesResult,
    SavedAttachment, SearchHit, SearchMode, SearchQuery, StreamCard, StreamExplorerData,
    StreamMergeProposal, StreamPage, StreamQuery, TaxonomyOverview, TimelineMonth, TopicSource,
    UndoAuditResult,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::audio::{
    self, ActiveRecordingState, AudioPermissionStatus, LocalAsrHook, MeetingSummaryDeltaEvent,
    StartRecordingParams,
};
use crate::ecosystem::{self, EcosystemStatus, InstallSkillResult};
use crate::shortcuts;
use crate::updater::{self, AppInfoDto, UpdateStateDto};
use crate::state::{
    emit_vault_changed, maybe_unload_embedder_for_local_asr_with, open_vault_bundle, AppState,
    SharedVaultHandles, VaultRuntime,
};

const SUMMARY_DELTA_THROTTLE: StdDuration = StdDuration::from_millis(40);

#[derive(Debug, Clone, Serialize)]
pub struct AppStateDto {
    pub vault_path: String,
    pub config: GlobalConfig,
    pub taxonomy: TaxonomyOverview,
    pub trash_count: usize,
    pub note_count: usize,
}

fn map_err(err: impl std::fmt::Display) -> String {
    err.to_string()
}

async fn run_with_runtime<T, F>(state: &State<'_, AppState>, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&mut VaultRuntime) -> Result<T, String> + Send + 'static,
{
    let runtime = Arc::clone(&state.runtime);
    tauri::async_runtime::spawn_blocking(move || {
        let mut guard = runtime
            .lock()
            .map_err(|_| "应用状态锁异常，请重试".to_string())?;
        f(&mut guard)
    })
    .await
    .map_err(|e| format!("后台任务异常: {}", e))?
}

fn parse_datetime_opt(raw: Option<String>) -> Result<Option<DateTime<Local>>, String> {
    let Some(s) = raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(Some(dt.with_timezone(&Local)));
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if let Some(naive_dt) = d.and_hms_opt(0, 0, 0) {
            if let Some(local_dt) = Local.from_local_datetime(&naive_dt).earliest() {
                return Ok(Some(local_dt));
            }
        }
    }
    Err(format!("无法解析时间格式: {}", s))
}

// ============================================================================
// 无锁只读文件与附件落盘辅助（彻底脱离全局 runtime 写锁）
// ============================================================================

fn note_file_path_lockfree(vault_path: &Path, id: &str, in_trash: bool) -> Result<PathBuf, String> {
    validate_note_id(id).map_err(map_err)?;
    let dir = if in_trash { ".trash" } else { "notes" };
    Ok(vault_path.join(dir).join(format!("{}.md", id)))
}

fn read_note_lockfree(vault_path: &Path, id: &str, in_trash: bool) -> Result<Note, String> {
    let path = note_file_path_lockfree(vault_path, id, in_trash)?;
    if !path.exists() {
        return Err(if in_trash {
            format!("trash note not found: {}", id)
        } else {
            format!("note not found: {}", id)
        });
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("读取笔记失败: {}", e))?;
    let (parsed_meta, body) = parse_note_file(&raw).map_err(map_err)?;
    let meta = match parsed_meta {
        Some(m) => m,
        None => {
            let analysis = analyze_body(&body);
            let mut m = fallback_meta_from_raw(id.to_string(), &body, Local::now());
            m.note_kind = infer_note_kind(&analysis.auto_title, &body, &analysis, false);
            m.title = analysis.auto_title;
            m.summary = analysis.auto_summary;
            m.tags = analysis.inline_tags;
            m.has_image = analysis.has_image;
            m.has_code = analysis.has_code;
            m.has_todo = analysis.has_todo;
            m.has_link = analysis.has_link;
            m
        }
    };
    Ok(Note { meta, body, path })
}

fn resolve_recording_abs_path(vault_path: &Path, relative_path: &str) -> Result<PathBuf, String> {
    let trimmed = relative_path.trim().replace('\\', "/");
    let stripped = trimmed.strip_prefix("./").unwrap_or(&trimmed);

    if !stripped.starts_with(".mote/recordings/") {
        return Err(format!(
            "invalid recording relative path (must point under .mote/recordings/): {}",
            relative_path
        ));
    }

    let rel_path = Path::new(stripped);
    for comp in rel_path.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(format!(
                "unsafe path traversal in recording path: {}",
                relative_path
            ));
        }
    }

    Ok(vault_path.join(rel_path))
}

fn read_transcript_lockfree(
    vault_path: &Path,
    note_id: &str,
    recording_id: &str,
) -> Result<(RecordingMeta, PathBuf, String, Vec<TranscriptSegment>), String> {
    let note = read_note_lockfree(vault_path, note_id, false)?;
    let rec = if recording_id.trim().is_empty() {
        note.meta.recordings.last().cloned()
    } else {
        note.meta
            .recordings
            .iter()
            .find(|r| r.id == recording_id)
            .cloned()
    }
    .ok_or_else(|| format!("笔记 {} 中未找到录音记录 {}", note_id, recording_id))?;

    let raw_markdown = match resolve_recording_abs_path(vault_path, &rec.transcript_rel_path) {
        Ok(path) if path.exists() => fs::read_to_string(&path).map_err(map_err)?,
        _ => String::new(),
    };
    let audio_abs = resolve_recording_abs_path(vault_path, &rec.audio_rel_path)
        .unwrap_or_else(|_| vault_path.join(&rec.audio_rel_path));
    let segments = parse_transcript_markdown(&raw_markdown);
    Ok((rec, audio_abs, raw_markdown, segments))
}

fn sanitize_attachment_filename(file_name: &str) -> String {
    let base = Path::new(file_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_start_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        format!("img-{}.png", Local::now().format("%Y%m%d-%H%M%S"))
    } else {
        trimmed.to_string()
    }
}

fn save_attachment_base64_lockfree(
    vault_path: &Path,
    note_id: &str,
    file_name: &str,
    base64_data: &str,
) -> Result<SavedAttachment, String> {
    static ATT_SEQ: AtomicU64 = AtomicU64::new(1);

    validate_note_id(note_id).map_err(map_err)?;
    let payload = match base64_data.trim().split_once(";base64,") {
        Some((_, rest)) => rest,
        None => base64_data.trim(),
    };
    let compact: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .map_err(|e| format!("Base64 解码失败: {}", e))?;

    let dir = vault_path.join("assets").join(note_id);
    fs::create_dir_all(&dir).map_err(|e| format!("创建附件目录失败: {}", e))?;

    let base_name = sanitize_attachment_filename(file_name);
    let mut final_name = base_name.clone();
    if dir.join(&final_name).exists() {
        let seq = ATT_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = Path::new(&base_name);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("att");
        let ext = p.extension().and_then(|e| e.to_str());
        let suffix = format!("{}-{}", Local::now().format("%H%M%S"), seq % 10_000);
        final_name = match ext {
            Some(e) if !e.is_empty() => format!("{}-{}.{}", stem, suffix, e),
            _ => format!("{}-{}", stem, suffix),
        };
    }

    let absolute_path = dir.join(&final_name);
    write_atomic(&absolute_path, &bytes).map_err(|e| format!("写入附件失败: {}", e))?;
    let relative_path = format!("../assets/{}/{}", note_id, final_name);
    Ok(SavedAttachment {
        relative_path,
        absolute_path,
    })
}

/// 在持有 `runtime` 锁时安全合并并发配置变更：
/// 若 `save_config` 执行期间发生了 `update_pinned_streams`/`rename_stream`/`delete_stream` 等操作
/// 修改了 `pinned_streams` 而本次 `save_config` 未主动改动该字段，则保留最新值防 TOCTOU 覆写。
fn merge_config_safely(
    latest: &GlobalConfig,
    old_snapshot: &GlobalConfig,
    incoming: &GlobalConfig,
) -> GlobalConfig {
    let mut merged = incoming.clone();
    if incoming.pinned_streams == old_snapshot.pinned_streams
        && latest.pinned_streams != old_snapshot.pinned_streams
    {
        merged.pinned_streams = latest.pinned_streams.clone();
    }
    merged
}

#[tauri::command]
pub async fn get_app_state(state: State<'_, AppState>) -> Result<AppStateDto, String> {
    let (vault_path, config, _embedder, read_pool) = state.snapshot_read_context()?;
    tauri::async_runtime::spawn_blocking(move || {
        let taxonomy_path = vault_path.join(".mote").join("taxonomy.json");
        let correction_count = load_taxonomy_store(&taxonomy_path)
            .map(|s| s.corrections.len())
            .unwrap_or(0);
        read_pool.with_conn(|db| {
            let taxonomy = db
                .taxonomy_overview(config.active_topic_days, correction_count)
                .map_err(map_err)?;
            let trash_count = db.count_trash().map_err(map_err)?;
            let note_count = taxonomy.total_notes;
            Ok(AppStateDto {
                vault_path: vault_path.to_string_lossy().to_string(),
                config: config.clone(),
                taxonomy,
                trash_count,
                note_count,
            })
        })
    })
    .await
    .map_err(|e| format!("读取应用状态任务异常: {}", e))?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn list_notes(
    state: State<'_, AppState>,
    topic: Option<String>,
    topics: Option<Vec<String>>,
    tag: Option<String>,
    note_kind: Option<NoteKind>,
    uncategorized_only: Option<bool>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<Vec<NoteSummary>, String> {
    let read_pool = state.read_pool()?;
    let filter = ListNotesFilter {
        topic: topic.filter(|s| !s.trim().is_empty()),
        topics: topics.unwrap_or_default(),
        tag: tag.filter(|s| !s.trim().is_empty()),
        note_kind,
        uncategorized_only: uncategorized_only.unwrap_or(false),
        limit,
        offset,
    };
    tauri::async_runtime::spawn_blocking(move || {
        read_pool.with_conn(|db| db.list_notes(&filter, false).map_err(map_err))
    })
    .await
    .map_err(|e| format!("读取笔记列表任务异常: {}", e))?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn list_stream(
    state: State<'_, AppState>,
    topic: Option<String>,
    topics: Option<Vec<String>>,
    tag: Option<String>,
    query: Option<String>,
    has_image: Option<bool>,
    has_code: Option<bool>,
    has_todo: Option<bool>,
    has_link: Option<bool>,
    note_kind: Option<NoteKind>,
    uncategorized_only: Option<bool>,
    in_trash: Option<bool>,
    before_created_at: Option<String>,
    before_id: Option<String>,
    after_created_at: Option<String>,
    after_id: Option<String>,
    anchor_month: Option<String>,
    limit: Option<usize>,
) -> Result<StreamPage, String> {
    let parsed_before = parse_datetime_opt(before_created_at)?;
    let parsed_after = parse_datetime_opt(after_created_at)?;
    let stream_query = StreamQuery {
        topic: topic.filter(|s| !s.trim().is_empty()),
        topics: topics.unwrap_or_default(),
        tag: tag.filter(|s| !s.trim().is_empty()),
        query: query.filter(|s| !s.trim().is_empty()),
        has_image,
        has_code,
        has_todo,
        has_link,
        note_kind,
        uncategorized_only: uncategorized_only.unwrap_or(false),
        in_trash: in_trash.unwrap_or(false),
        before_created_at: parsed_before,
        before_id: before_id.filter(|s| !s.trim().is_empty()),
        after_created_at: parsed_after,
        after_id: after_id.filter(|s| !s.trim().is_empty()),
        anchor_month: anchor_month.filter(|s| !s.trim().is_empty()),
        limit,
    };
    let (_vault_path, _config, embedder, read_pool) = state.snapshot_read_context()?;
    tauri::async_runtime::spawn_blocking(move || {
        read_pool.with_conn(|db| db.list_stream(&stream_query, embedder.as_ref()).map_err(map_err))
    })
    .await
    .map_err(|e| format!("读取笔记流任务异常: {}", e))?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn list_timeline_months(
    state: State<'_, AppState>,
    topic: Option<String>,
    topics: Option<Vec<String>>,
    tag: Option<String>,
    query: Option<String>,
    has_image: Option<bool>,
    has_code: Option<bool>,
    has_todo: Option<bool>,
    has_link: Option<bool>,
    note_kind: Option<NoteKind>,
    uncategorized_only: Option<bool>,
    in_trash: Option<bool>,
) -> Result<Vec<TimelineMonth>, String> {
    let stream_query = StreamQuery {
        topic: topic.filter(|s| !s.trim().is_empty()),
        topics: topics.unwrap_or_default(),
        tag: tag.filter(|s| !s.trim().is_empty()),
        query: query.filter(|s| !s.trim().is_empty()),
        has_image,
        has_code,
        has_todo,
        has_link,
        note_kind,
        uncategorized_only: uncategorized_only.unwrap_or(false),
        in_trash: in_trash.unwrap_or(false),
        ..Default::default()
    };
    let (_vault_path, _config, embedder, read_pool) = state.snapshot_read_context()?;
    tauri::async_runtime::spawn_blocking(move || {
        read_pool.with_conn(|db| {
            db.list_timeline_months(&stream_query, embedder.as_ref())
                .map_err(map_err)
        })
    })
    .await
    .map_err(|e| format!("读取时间轴聚合任务异常: {}", e))?
}

#[tauri::command]
pub async fn get_stream_cards_by_ids(
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<Vec<StreamCard>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let read_pool = state.read_pool()?;
    tauri::async_runtime::spawn_blocking(move || {
        read_pool.with_conn(|db| db.get_stream_cards_by_ids(&ids).map_err(map_err))
    })
    .await
    .map_err(|e| format!("批量读取卡片任务异常: {}", e))?
}

#[tauri::command]
pub async fn get_note_created_at(
    state: State<'_, AppState>,
    id: String,
) -> Result<Option<String>, String> {
    let trimmed = id.trim().to_string();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let read_pool = state.read_pool()?;
    tauri::async_runtime::spawn_blocking(move || {
        read_pool.with_conn(|db| {
            db.get_note_created_at(&trimmed)
                .map(|opt| opt.map(|dt| dt.to_rfc3339()))
                .map_err(map_err)
        })
    })
    .await
    .map_err(|e| format!("读取笔记创建时间任务异常: {}", e))?
}

#[tauri::command]
pub async fn touch_note(state: State<'_, AppState>, id: String) -> Result<(), String> {
    run_with_runtime(&state, move |rt| rt.vault.touch_note(&id).map_err(map_err)).await
}

#[tauri::command]
pub async fn merge_notes(
    app: AppHandle,
    state: State<'_, AppState>,
    target_id: String,
    source_id: String,
) -> Result<Note, String> {
    // 合并会将 source_id 移入回收站并改写 target_id，严格禁止操作正在录音的卡片
    ensure_not_recording_note(&state, &source_id)?;
    ensure_not_recording_note(&state, &target_id)?;
    let note = run_with_runtime(&state, move |rt| {
        rt.vault.merge_notes(&target_id, &source_id).map_err(map_err)
    })
    .await?;
    emit_vault_changed(
        &app,
        vec![note.path.to_string_lossy().to_string()],
        Some(&note.meta.id),
    );
    Ok(note)
}

#[tauri::command]
pub async fn split_note(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    first_body: String,
    second_body: String,
) -> Result<(Note, Note), String> {
    let pair = run_with_runtime(&state, move |rt| {
        rt.vault
            .split_note(&id, first_body, second_body)
            .map_err(map_err)
    })
    .await?;
    emit_vault_changed(
        &app,
        vec![
            pair.0.path.to_string_lossy().to_string(),
            pair.1.path.to_string_lossy().to_string(),
        ],
        Some(&pair.1.meta.id),
    );
    Ok(pair)
}

#[tauri::command]
pub async fn update_pinned_streams(
    state: State<'_, AppState>,
    streams: Vec<String>,
) -> Result<GlobalConfig, String> {
    let mut cleaned = Vec::new();
    for s in streams {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !cleaned.iter().any(|x| x == trimmed) {
            cleaned.push(trimmed.to_string());
        }
    }
    let (vault_path, updated_cfg) = run_with_runtime(&state, move |rt| {
        rt.config.pinned_streams = cleaned.clone();
        rt.vault.set_pinned_streams(cleaned);
        rt.config.save().map_err(map_err)?;
        Ok((rt.vault_path.clone(), rt.config.clone()))
    })
    .await?;
    state.update_config_snapshot(vault_path, updated_cfg.clone());
    Ok(updated_cfg)
}

#[derive(Debug, Clone, Serialize)]
pub struct DeleteStreamResult {
    pub config: GlobalConfig,
    pub updated_notes: usize,
}

#[tauri::command]
pub async fn delete_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<DeleteStreamResult, String> {
    let trimmed = name.trim().to_string();
    let handles = state.snapshot_shared_vault_handles()?;
    let trimmed_for_vault = trimmed.clone();
    let updated_notes = tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        vault.delete_stream(&trimmed_for_vault).map_err(map_err)
    })
    .await
    .map_err(|e| format!("删除瀑布流任务异常: {}", e))??;

    let (vault_path, updated_cfg) = run_with_runtime(&state, move |rt| {
        rt.config.pinned_streams.retain(|s| s != &trimmed);
        rt.vault.set_pinned_streams(rt.config.pinned_streams.clone());
        rt.config.save().map_err(map_err)?;
        Ok((rt.vault_path.clone(), rt.config.clone()))
    })
    .await?;
    state.update_config_snapshot(vault_path, updated_cfg.clone());

    emit_vault_changed(&app, Vec::new(), None);
    Ok(DeleteStreamResult {
        config: updated_cfg,
        updated_notes,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct RenameStreamResult {
    pub config: GlobalConfig,
    pub updated_notes: usize,
}

#[tauri::command]
pub async fn rename_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    from_name: String,
    to_name: String,
) -> Result<RenameStreamResult, String> {
    let from = from_name.trim().to_string();
    let to = to_name.trim().to_string();
    if from.is_empty() || to.is_empty() {
        return Err("Stream name cannot be empty".to_string());
    }
    let handles = state.snapshot_shared_vault_handles()?;
    let from_for_vault = from.clone();
    let to_for_vault = to.clone();
    let updated_notes = tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        vault
            .rename_stream(&from_for_vault, &to_for_vault)
            .map_err(map_err)
    })
    .await
    .map_err(|e| format!("重命名瀑布流任务异常: {}", e))??;

    let (vault_path, updated_cfg) = run_with_runtime(&state, move |rt| {
        let mut next_pinned = Vec::with_capacity(rt.config.pinned_streams.len());
        for s in &rt.config.pinned_streams {
            let mapped = if s == &from { to.as_str() } else { s.as_str() };
            if !next_pinned.iter().any(|x: &String| x == mapped) {
                next_pinned.push(mapped.to_string());
            }
        }
        rt.config.pinned_streams = next_pinned;
        rt.vault.set_pinned_streams(rt.config.pinned_streams.clone());
        rt.config.save().map_err(map_err)?;
        Ok((rt.vault_path.clone(), rt.config.clone()))
    })
    .await?;
    state.update_config_snapshot(vault_path, updated_cfg.clone());

    emit_vault_changed(&app, Vec::new(), None);
    Ok(RenameStreamResult {
        config: updated_cfg,
        updated_notes,
    })
}

/// 纯只读文件操作：直接基于 config_snapshot 无锁直读，绝不争抢全局 runtime 写锁
#[tauri::command]
pub async fn get_note(state: State<'_, AppState>, id: String) -> Result<Note, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || read_note_lockfree(&vault_path, &id, false))
        .await
        .map_err(|e| format!("读取笔记任务异常: {}", e))?
}

/// 纯只读文件操作：无锁直读回收站笔记
#[tauri::command]
pub async fn get_trashed_note(state: State<'_, AppState>, id: String) -> Result<Note, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || read_note_lockfree(&vault_path, &id, true))
        .await
        .map_err(|e| format!("读取回收站笔记任务异常: {}", e))?
}

#[tauri::command]
pub async fn reveal_note_in_finder(
    state: State<'_, AppState>,
    id: String,
    in_trash: Option<bool>,
) -> Result<(), String> {
    let trimmed = id.trim().to_string();
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    let trash = in_trash.unwrap_or(false);

    tauri::async_runtime::spawn_blocking(move || {
        let path = note_file_path_lockfree(&vault_path, &trimmed, trash)?;
        if !path.exists() {
            return Err(format!("Note file not found: {}", path.display()));
        }

        #[cfg(target_os = "macos")]
        {
            // 使用绝对路径 `/usr/bin/open` 并等待子进程退出回收，避免僵尸进程与 PATH 劫持
            let status = std::process::Command::new("/usr/bin/open")
                .arg("-R")
                .arg(&path)
                .status()
                .map_err(|e| format!("Failed to reveal file in Finder: {}", e))?;
            if !status.success() {
                return Err(format!("Finder open exited with status {:?}", status.code()));
            }
        }
        #[cfg(target_os = "windows")]
        {
            let _ = std::process::Command::new("explorer")
                .arg(format!("/select,{}", path.display()))
                .status()
                .map_err(|e| format!("Failed to reveal file in Explorer: {}", e))?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let parent = path.parent().unwrap_or(&path);
            let _ = std::process::Command::new("xdg-open")
                .arg(parent)
                .status()
                .map_err(|e| format!("Failed to reveal file: {}", e))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("在文件管理器中定位笔记异常: {}", e))?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn create_note(
    app: AppHandle,
    state: State<'_, AppState>,
    body: String,
    title: Option<String>,
    topics: Option<Vec<String>>,
    tags: Option<Vec<String>>,
    summary: Option<String>,
    lock_topics: Option<bool>,
) -> Result<Note, String> {
    let (note, needs_async_embed) = run_with_runtime(&state, move |rt| {
        rt.vault
            .create_note_fast(CreateNoteInput {
                body,
                title,
                topics,
                tags,
                summary,
                lock_topics: lock_topics.unwrap_or(false),
            })
            .map_err(map_err)
    })
    .await?;

    let note_path_str = note.path.to_string_lossy().to_string();
    emit_vault_changed(&app, vec![note_path_str.clone()], Some(&note.meta.id));

    if needs_async_embed {
        // 投递给常驻后台 Embedding 回填 worker（长持连接 + 200ms 微批合入），不再每篇新建 SQLite 连接
        state.enqueue_embedding_backfill(note.meta.id.clone(), note_path_str);
    }

    Ok(note)
}

#[tauri::command]
pub async fn update_note_content(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    body: String,
    title: Option<String>,
    expected_version: Option<u64>,
) -> Result<Note, String> {
    let note = run_with_runtime(&state, move |rt| {
        rt.vault
            .update_note_content(&id, body, title, expected_version)
            .map_err(map_err)
    })
    .await?;
    emit_vault_changed(
        &app,
        vec![note.path.to_string_lossy().to_string()],
        Some(&note.meta.id),
    );
    Ok(note)
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn organize_note(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    title: Option<String>,
    topics: Option<Vec<String>>,
    tags: Option<Vec<String>>,
    summary: Option<String>,
    lock_topics: Option<bool>,
    force_override_locked: Option<bool>,
) -> Result<Note, String> {
    let note = run_with_runtime(&state, move |rt| {
        rt.vault
            .organize_note(
                &id,
                OrganizeNoteInput {
                    title,
                    topics,
                    tags,
                    summary,
                    lock_topics,
                    force_override_locked: force_override_locked.unwrap_or(false),
                    source: Some(TopicSource::Manual),
                },
            )
            .map_err(map_err)
    })
    .await?;
    emit_vault_changed(
        &app,
        vec![note.path.to_string_lossy().to_string()],
        Some(&note.meta.id),
    );
    Ok(note)
}

#[tauri::command]
pub async fn ai_organize_note(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Note, String> {
    let handles = state.snapshot_shared_vault_handles()?;
    let note = tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        vault.ai_organize_note(&id, &handles.config).map_err(map_err)
    })
    .await
    .map_err(|e| format!("后台归类任务失败: {}", e))??;

    emit_vault_changed(
        &app,
        vec![note.path.to_string_lossy().to_string()],
        Some(&note.meta.id),
    );
    Ok(note)
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn search_notes(
    state: State<'_, AppState>,
    query: String,
    topic: Option<String>,
    topics: Option<Vec<String>>,
    tag: Option<String>,
    uncategorized_only: Option<bool>,
    has_image: Option<bool>,
    has_code: Option<bool>,
    has_todo: Option<bool>,
    has_link: Option<bool>,
    note_kind: Option<NoteKind>,
    since: Option<String>,
    until: Option<String>,
    days: Option<i64>,
    limit: Option<usize>,
    offset: Option<usize>,
    mode: Option<SearchMode>,
    soft_topics: Option<bool>,
) -> Result<Vec<SearchHit>, String> {
    let parsed_since = match parse_datetime_opt(since)? {
        Some(dt) => Some(dt),
        None => days.map(|d| Local::now() - Duration::days(d.clamp(1, 36_500))),
    };
    let parsed_until = parse_datetime_opt(until)?;
    let search_query = SearchQuery {
        query,
        topic: topic.filter(|s| !s.trim().is_empty()),
        topics: topics.unwrap_or_default(),
        tag: tag.filter(|s| !s.trim().is_empty()),
        uncategorized_only: uncategorized_only.unwrap_or(false),
        has_image,
        has_code,
        has_todo,
        has_link,
        note_kind,
        since: parsed_since,
        until: parsed_until,
        limit,
        offset,
        mode: mode.unwrap_or_default(),
        soft_topics: soft_topics.unwrap_or(false),
    };
    let (_vault_path, _config, embedder, read_pool) = state.snapshot_read_context()?;
    tauri::async_runtime::spawn_blocking(move || {
        read_pool.with_conn(|db| db.search(&search_query, embedder.as_ref()).map_err(map_err))
    })
    .await
    .map_err(|e| format!("检索任务异常: {}", e))?
}

/// 纯只读自然语言拆解：无锁读取 `note_topics` 去重索引，毫秒级返回多瀑布流结构化检索意图
#[tauri::command]
pub async fn parse_natural_query(
    state: State<'_, AppState>,
    query: String,
) -> Result<ParsedNaturalQuery, String> {
    let (_vault_path, _config, _embedder, read_pool) = state.snapshot_read_context()?;
    tauri::async_runtime::spawn_blocking(move || {
        let known_topics = read_pool
            .with_conn(|db| db.list_distinct_topics().map_err(map_err))
            .unwrap_or_default();
        Ok(parse_natural_query_core(&query, Local::now(), &known_topics))
    })
    .await
    .map_err(|e| format!("自然语言解析任务异常: {}", e))?
}

/// 检索阶段直接复用 ReadPool + 无锁读盘，避免每次问答新建 SQLite 写连接（单流极简语义）
#[tauri::command]
pub async fn ask_notes(
    state: State<'_, AppState>,
    question: String,
    limit: Option<usize>,
    topics: Option<Vec<String>>,
) -> Result<AskNotesResponse, String> {
    let (vault_path, config, embedder, read_pool) = state.snapshot_read_context()?;
    let effective_limit = match limit.unwrap_or(6) {
        0 => 6,
        n => n.min(20),
    };
    // 单流极简：即便外部传入数组也仅取首个非空主瀑布流，绝不拼多流 AND 交集
    let explicit_topic: Option<String> = topics
        .unwrap_or_default()
        .into_iter()
        .map(|raw| raw.trim().trim_start_matches('#').trim().to_string())
        .find(|s| !s.is_empty());
    tauri::async_runtime::spawn_blocking(move || {
        let trimmed_q = question.trim();
        if trimmed_q.is_empty() {
            return Ok(AskNotesResponse {
                answer: "请输入你想向笔记库提出的问题。".to_string(),
                used_llm: false,
                citations: Vec::new(),
                parsed_query: None,
            });
        }

        let known_topics = read_pool
            .with_conn(|db| db.list_distinct_topics().map_err(map_err))
            .unwrap_or_default();
        let parsed = parse_natural_query_core(trimmed_q, Local::now(), &known_topics);
        let has_structured = parsed.has_structured_filters();
        let parsed_for_resp = has_structured.then_some(parsed.clone());

        let apply_single_topic_scope = |q: &mut SearchQuery| {
            if let Some(ref tp) = explicit_topic {
                q.topic = Some(tp.clone());
                q.topics = vec![tp.clone()];
                q.soft_topics = false;
            }
        };

        let mut hits = if has_structured {
            let mut structured_q = parsed.to_search_query(effective_limit);
            apply_single_topic_scope(&mut structured_q);
            read_pool.with_conn(|db| {
                db.search(&structured_q, embedder.as_ref())
                    .map_err(map_err)
            })?
        } else {
            let mut fallback_q = SearchQuery {
                query: trimmed_q.to_string(),
                limit: Some(effective_limit),
                mode: SearchMode::Hybrid,
                ..Default::default()
            };
            apply_single_topic_scope(&mut fallback_q);
            read_pool.with_conn(|db| {
                db.search(&fallback_q, embedder.as_ref())
                    .map_err(map_err)
            })?
        };

        if hits.is_empty() && has_structured {
            let mut fallback_q = SearchQuery {
                query: trimmed_q.to_string(),
                limit: Some(effective_limit),
                mode: SearchMode::Hybrid,
                ..Default::default()
            };
            apply_single_topic_scope(&mut fallback_q);
            hits = read_pool.with_conn(|db| {
                db.search(&fallback_q, embedder.as_ref())
                    .map_err(map_err)
            })?;
        }

        if hits.is_empty() {
            let empty_msg = match explicit_topic {
                Some(ref tp) => format!("在瀑布流「{}」中未检索到与「{}」直接相关的笔记。", tp, trimmed_q),
                None => format!("在当前笔记库中未检索到与「{}」直接相关的笔记。", trimmed_q),
            };
            return Ok(AskNotesResponse {
                answer: empty_msg,
                used_llm: false,
                citations: Vec::new(),
                parsed_query: parsed_for_resp,
            });
        }

        let citations: Vec<AskCitation> = hits
            .iter()
            .enumerate()
            .map(|(i, hit)| AskCitation {
                index: i + 1,
                note_id: hit.note.id.clone(),
                title: hit.note.title.clone(),
                snippet: hit.snippet.clone(),
            })
            .collect();

        if let Some(client) = LlmClient::from_config(&config) {
            let bodies: Vec<String> = hits
                .iter()
                .map(|h| {
                    read_note_lockfree(&vault_path, &h.note.id, false)
                        .map(|n| n.body)
                        .unwrap_or_else(|_| h.snippet.clone())
                })
                .collect();
            let sources: Vec<(&SearchHit, &str)> = hits
                .iter()
                .zip(bodies.iter())
                .map(|(h, b)| (h, b.as_str()))
                .collect();

            match client.ask_notes_with_bodies(trimmed_q, &sources) {
                Ok(answer) if !answer.trim().is_empty() => {
                    return Ok(AskNotesResponse {
                        answer,
                        used_llm: true,
                        citations,
                        parsed_query: parsed_for_resp,
                    });
                }
                Ok(_) | Err(_) => {
                    let fallback = build_local_ask_summary(trimmed_q, &hits, true);
                    return Ok(AskNotesResponse {
                        answer: fallback,
                        used_llm: false,
                        citations,
                        parsed_query: parsed_for_resp,
                    });
                }
            }
        }

        let answer = build_local_ask_summary(trimmed_q, &hits, false);
        Ok(AskNotesResponse {
            answer,
            used_llm: false,
            citations,
            parsed_query: parsed_for_resp,
        })
    })
    .await
    .map_err(|e| format!("后台问答任务失败: {}", e))?
}

#[tauri::command]
pub async fn related_notes(
    state: State<'_, AppState>,
    id: String,
    limit: Option<usize>,
) -> Result<RelatedNotesResult, String> {
    let lim = limit.unwrap_or(20).min(100);
    let (_vault_path, _config, embedder, read_pool) = state.snapshot_read_context()?;
    tauri::async_runtime::spawn_blocking(move || {
        read_pool.with_conn(|db| {
            db.related_notes_with_total(&id, lim, embedder.as_ref())
                .map_err(map_err)
        })
    })
    .await
    .map_err(|e| format!("读取关联笔记任务异常: {}", e))?
}

#[tauri::command]
pub async fn list_taxonomy(state: State<'_, AppState>) -> Result<TaxonomyOverview, String> {
    let (vault_path, config, _embedder, read_pool) = state.snapshot_read_context()?;
    tauri::async_runtime::spawn_blocking(move || {
        let taxonomy_path = vault_path.join(".mote").join("taxonomy.json");
        let correction_count = load_taxonomy_store(&taxonomy_path)
            .map(|s| s.corrections.len())
            .unwrap_or(0);
        read_pool.with_conn(|db| {
            db.taxonomy_overview(config.active_topic_days, correction_count)
                .map_err(map_err)
        })
    })
    .await
    .map_err(|e| format!("读取主题概览任务异常: {}", e))?
}

/// 瀑布流全景台聚合视图（纯只读无锁 SQLite 聚合，万条笔记毫秒级返回）
#[tauri::command]
pub async fn get_stream_explorer(
    state: State<'_, AppState>,
    query: Option<String>,
    selected_topics: Option<Vec<String>>,
    include_archived: Option<bool>,
    since: Option<String>,
    until: Option<String>,
) -> Result<StreamExplorerData, String> {
    let (_vault_path, config, embedder, read_pool) = state.snapshot_read_context()?;
    let topics_vec = selected_topics.unwrap_or_default();
    let inc_archived = include_archived.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        read_pool.with_conn(|db| {
            db.get_stream_explorer(
                query.as_deref(),
                &topics_vec,
                inc_archived,
                config.active_topic_days,
                &config.pinned_streams,
                embedder.as_ref(),
                since.as_deref(),
                until.as_deref(),
            )
            .map_err(map_err)
        })
    })
    .await
    .map_err(|e| format!("读取瀑布流全景台任务异常: {}", e))?
}

/// 老文件分类体检（纯只读分析、零写盘）：返回完整变更账单供前端展示与勾选确认
#[tauri::command]
pub async fn audit_classification(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ClassificationAuditReport, String> {
    let handles = state.snapshot_shared_vault_handles()?;
    let app_for_ev = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        let mut last_stage = String::new();
        let mut last_emit = Instant::now() - StdDuration::from_secs(1);
        vault
            .audit_classification_with_progress(&handles.config, |progress| {
                let stage_changed = progress.stage != last_stage;
                let is_boundary = progress.processed == 0 || progress.processed >= progress.total;
                if stage_changed
                    || is_boundary
                    || last_emit.elapsed() >= StdDuration::from_millis(80)
                {
                    let _ = app_for_ev.emit("classification-audit-progress", &progress);
                    last_stage = progress.stage.clone();
                    last_emit = Instant::now();
                }
            })
            .map_err(map_err)
    })
    .await
    .map_err(|e| format!("后台分类体检任务失败: {}", e))?
}

/// 应用用户审阅勾选的分类体检变更账单（零重算向量，落盘含置顶流快照的可撤销记录）
#[tauri::command]
pub async fn apply_classification_audit(
    app: AppHandle,
    state: State<'_, AppState>,
    audit_id: String,
    changes: Vec<ApplyAuditNoteChange>,
    stream_merges: Option<Vec<StreamMergeProposal>>,
) -> Result<ApplyAuditResult, String> {
    let handles = state.snapshot_shared_vault_handles()?;
    let current_pins = handles.config.pinned_streams.clone();
    let merges = stream_merges.unwrap_or_default();
    let merges_for_pins = merges.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        vault
            .apply_classification_audit_with_pins(&audit_id, &changes, &merges, Some(&current_pins))
            .map_err(map_err)
    })
    .await
    .map_err(|e| format!("应用分类体检变更失败: {}", e))??;

    // 若用户勾选了流合并/旧编号规范化提案，同步迁移置顶流列表并立即更新共享配置快照（不吞错）
    if !merges_for_pins.is_empty() && result.merged_streams > 0 {
        let maybe_updated = run_with_runtime(&state, move |rt| {
            let mut changed = false;
            let mut next_pins: Vec<String> = Vec::with_capacity(rt.config.pinned_streams.len());
            for p in &rt.config.pinned_streams {
                let mut mapped = p.clone();
                for m in &merges_for_pins {
                    if m.from_topics.iter().any(|f| f.trim() == p.trim()) {
                        mapped = m.target_topic.trim().to_string();
                        changed = true;
                        break;
                    }
                }
                if !mapped.is_empty() && !next_pins.contains(&mapped) {
                    next_pins.push(mapped);
                }
            }
            if changed {
                rt.config.pinned_streams = next_pins.clone();
                rt.vault.set_pinned_streams(next_pins);
                rt.config.save().map_err(map_err)?;
                Ok(Some((rt.vault_path.clone(), rt.config.clone())))
            } else {
                Ok(None)
            }
        })
        .await?;
        if let Some((vault_path, updated_cfg)) = maybe_updated {
            state.update_config_snapshot(vault_path, updated_cfg);
        }
    }

    if result.updated_notes > 0 || result.merged_streams > 0 {
        emit_vault_changed(&app, Vec::new(), None);
    }
    Ok(result)
}

/// 一键无损撤销最近一次分类体检应用（恢复笔记分类与来源、规则/别名及置顶流快照）
#[tauri::command]
pub async fn undo_classification_audit(
    app: AppHandle,
    state: State<'_, AppState>,
    audit_id: String,
) -> Result<UndoAuditResult, String> {
    let handles = state.snapshot_shared_vault_handles()?;
    let (result, old_pins_opt) = tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        vault
            .undo_classification_audit_with_pins(&audit_id)
            .map_err(map_err)
    })
    .await
    .map_err(|e| format!("撤销分类整理失败: {}", e))??;

    if let Some(old_pins) = old_pins_opt {
        let (vault_path, restored_cfg) = run_with_runtime(&state, move |rt| {
            rt.config.pinned_streams = old_pins.clone();
            rt.vault.set_pinned_streams(old_pins);
            rt.config.save().map_err(map_err)?;
            Ok((rt.vault_path.clone(), rt.config.clone()))
        })
        .await?;
        state.update_config_snapshot(vault_path, restored_cfg);
    }

    // 无论是否仅恢复了规则/别名/置顶流，撤销成功即通知前端同步刷新
    emit_vault_changed(&app, Vec::new(), None);
    Ok(result)
}

/// 读取用户自定义的分类规则（纯只读直读 taxonomy.json，绝不重开 SQLite 或 ensure_layout）
#[tauri::command]
pub async fn get_classification_rules(
    state: State<'_, AppState>,
) -> Result<ClassificationRules, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || {
        let store = load_taxonomy_store(&vault_path.join(".mote").join("taxonomy.json"))
            .map_err(map_err)?;
        Ok(ClassificationRules {
            stream_descriptions: store.stream_descriptions,
            keyword_rules: store.keyword_rules,
        })
    })
    .await
    .map_err(|e| format!("读取分类规则失败: {}", e))?
}

/// 保存用户自定义的分类规则（流说明 + 确定性关键词规则）
#[tauri::command]
pub async fn save_classification_rules(
    app: AppHandle,
    state: State<'_, AppState>,
    rules: ClassificationRules,
) -> Result<ClassificationRules, String> {
    let handles = state.snapshot_shared_vault_handles()?;
    let saved = tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        vault.save_classification_rules(rules).map_err(map_err)
    })
    .await
    .map_err(|e| format!("保存分类规则失败: {}", e))??;
    emit_vault_changed(&app, Vec::new(), None);
    Ok(saved)
}

/// 按瀑布流批量标记该流下所有活跃笔记的标签来源（如一键标记为「我手动建的流」）
#[tauri::command]
pub async fn mark_stream_source(
    app: AppHandle,
    state: State<'_, AppState>,
    topic: String,
    source: TopicSource,
) -> Result<MarkStreamSourceResult, String> {
    let handles = state.snapshot_shared_vault_handles()?;
    let res = tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        vault.mark_stream_source(&topic, source).map_err(map_err)
    })
    .await
    .map_err(|e| format!("批量标记流来源失败: {}", e))??;
    if res.updated_notes > 0 {
        emit_vault_changed(&app, Vec::new(), None);
    }
    Ok(res)
}

fn ensure_not_recording_note(state: &State<'_, AppState>, note_id: &str) -> Result<(), String> {
    if state.recording.is_note_busy(note_id)? {
        return Err("该卡片正在录制或保存录音中，请等待结束后再删除".to_string());
    }
    Ok(())
}

fn ensure_not_recording_notes(
    state: &State<'_, AppState>,
    note_ids: &[String],
) -> Result<(), String> {
    for id in note_ids {
        if state.recording.is_note_busy(id)? {
            return Err("所选卡片正在录制或保存录音中，请等待结束后再删除".to_string());
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn trash_note(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<NoteSummary, String> {
    ensure_not_recording_note(&state, &id)?;
    let summary =
        run_with_runtime(&state, move |rt| rt.vault.trash_note(&id).map_err(map_err)).await?;
    emit_vault_changed(&app, Vec::new(), Some(&summary.id));
    Ok(summary)
}

#[tauri::command]
pub async fn restore_note(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Note, String> {
    let note =
        run_with_runtime(&state, move |rt| rt.vault.restore_note(&id).map_err(map_err)).await?;
    emit_vault_changed(
        &app,
        vec![note.path.to_string_lossy().to_string()],
        Some(&note.meta.id),
    );
    Ok(note)
}

#[tauri::command]
pub async fn purge_note(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    ensure_not_recording_note(&state, &id)?;
    let id_for_ev = id.clone();
    run_with_runtime(&state, move |rt| rt.vault.purge_note(&id).map_err(map_err)).await?;
    emit_vault_changed(&app, Vec::new(), Some(&id_for_ev));
    Ok(())
}

#[tauri::command]
pub async fn restore_notes_batch(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<usize, String> {
    let count =
        run_with_runtime(&state, move |rt| rt.vault.restore_notes(&ids).map_err(map_err)).await?;
    emit_vault_changed(&app, Vec::new(), None);
    Ok(count)
}

#[tauri::command]
pub async fn purge_notes_batch(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<usize, String> {
    ensure_not_recording_notes(&state, &ids)?;
    let count =
        run_with_runtime(&state, move |rt| rt.vault.purge_notes(&ids).map_err(map_err)).await?;
    emit_vault_changed(&app, Vec::new(), None);
    Ok(count)
}

#[tauri::command]
pub async fn empty_trash(app: AppHandle, state: State<'_, AppState>) -> Result<usize, String> {
    if state.is_recording_active() {
        return Err("正在录制或保存会议录音，请等待结束后再清空回收站".to_string());
    }
    let count = run_with_runtime(&state, |rt| rt.vault.empty_trash().map_err(map_err)).await?;
    emit_vault_changed(&app, Vec::new(), None);
    Ok(count)
}

/// 附件落盘纯文件系统操作：脱离全局 runtime 写锁，避免大图片 Base64 解码与写盘阻塞笔记读写
#[tauri::command]
pub async fn save_attachment(
    state: State<'_, AppState>,
    note_id: String,
    filename: String,
    base64_data: String,
) -> Result<SavedAttachment, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || {
        save_attachment_base64_lockfree(&vault_path, &note_id, &filename, &base64_data)
    })
    .await
    .map_err(|e| format!("保存附件任务异常: {}", e))?
}

fn spawn_background_reindex(
    app: AppHandle,
    handles: SharedVaultHandles,
    reindex_generation: Arc<AtomicU64>,
    gen: u64,
    cancel: Arc<AtomicBool>,
    preset: EmbeddingPreset,
) {
    let model_id = handles.embedder.model_id().to_string();

    tauri::async_runtime::spawn(async move {
        let app_for_task = app.clone();
        let gen_for_task = Arc::clone(&reindex_generation);
        let cancel_for_task = Arc::clone(&cancel);
        let preset_for_task = preset.clone();
        let model_id_for_task = model_id.clone();

        let _ = app_for_task.emit(
            "model-download-progress",
            &ModelDownloadProgress {
                preset: preset_for_task.clone(),
                model_id: model_id_for_task.clone(),
                stage: "reindexing".into(),
                file_name: String::new(),
                file_index: 0,
                total_files: 1,
                downloaded_bytes: 0,
                total_bytes: 1,
                percent: 0.0,
                message: Some("正在后台重算全库语义向量…".into()),
            },
        );

        let result = tauri::async_runtime::spawn_blocking(move || {
            let vault = handles.open_vault()?;
            let mut last_emit = Instant::now() - StdDuration::from_secs(1);
            vault
                .reindex_with_progress_cancellable(&cancel_for_task, |done, total| {
                    if cancel_for_task.load(Ordering::Relaxed)
                        || gen_for_task.load(Ordering::SeqCst) != gen
                    {
                        return;
                    }
                    let is_boundary = done == 0 || done >= total;
                    if is_boundary || last_emit.elapsed() >= StdDuration::from_millis(120) {
                        let pct = if total > 0 {
                            ((done as f64) / (total as f64) * 99.5).clamp(0.0, 99.5)
                        } else {
                            99.5
                        };
                        let _ = app_for_task.emit(
                            "model-download-progress",
                            &ModelDownloadProgress {
                                preset: preset_for_task.clone(),
                                model_id: model_id_for_task.clone(),
                                stage: "reindexing".into(),
                                file_name: String::new(),
                                file_index: done,
                                total_files: total.max(1),
                                downloaded_bytes: done as u64,
                                total_bytes: total.max(1) as u64,
                                percent: pct,
                                message: Some(format!(
                                    "正在后台重算全库语义向量 ({}/{})…",
                                    done, total
                                )),
                            },
                        );
                        last_emit = Instant::now();
                    }
                })
                .map_err(map_err)
        })
        .await;

        if cancel.load(Ordering::Relaxed) || reindex_generation.load(Ordering::SeqCst) != gen {
            return;
        }

        match result {
            Ok(Ok(indexed_count)) => {
                let _ = app.emit(
                    "model-download-progress",
                    &ModelDownloadProgress {
                        preset,
                        model_id,
                        stage: "completed".into(),
                        file_name: String::new(),
                        file_index: indexed_count,
                        total_files: indexed_count.max(1),
                        downloaded_bytes: indexed_count as u64,
                        total_bytes: indexed_count.max(1) as u64,
                        percent: 100.0,
                        message: Some(format!("已完成 {} 篇笔记向量重算", indexed_count)),
                    },
                );
                emit_vault_changed(&app, Vec::new(), None);
            }
            Ok(Err(err)) => {
                let _ = app.emit(
                    "model-download-progress",
                    &ModelDownloadProgress {
                        preset,
                        model_id,
                        stage: "error".into(),
                        file_name: String::new(),
                        file_index: 0,
                        total_files: 1,
                        downloaded_bytes: 0,
                        total_bytes: 1,
                        percent: 0.0,
                        message: Some(format!("后台向量重算失败：{}", err)),
                    },
                );
            }
            Err(join_err) => {
                eprintln!("[mote-desktop] 后台向量重算任务异常: {}", join_err);
            }
        }
    });
}

#[tauri::command]
pub fn get_config(state: State<'_, AppState>) -> Result<GlobalConfig, String> {
    let (_vault_path, config) = state.snapshot_vault_and_config()?;
    Ok(config)
}

#[tauri::command]
pub async fn save_config(
    app: AppHandle,
    state: State<'_, AppState>,
    mut config: GlobalConfig,
) -> Result<GlobalConfig, String> {
    let normalized_vault = expand_tilde(&config.vault_path);
    config.vault_path = normalized_vault.clone();
    config.sidebar_stream_limit = config.sidebar_stream_limit.clamp(1, 100);

    let (old_vault_path, old_config) = state.snapshot_vault_and_config()?;
    let path_changed = normalized_vault != old_vault_path;
    let active_topic_days_changed = config.active_topic_days != old_config.active_topic_days;
    let embedding_cfg_changed = config.embedding_preset != old_config.embedding_preset
        || config.embedding_base_url != old_config.embedding_base_url
        || config.embedding_api_key != old_config.embedding_api_key
        || config.embedding_api_model != old_config.embedding_api_model;
    let asr_cfg_changed =
        config.asr_preset != old_config.asr_preset || config.hf_endpoint != old_config.hf_endpoint;
    let shortcuts_changed = config.quick_capture_shortcut != old_config.quick_capture_shortcut
        || config.quick_search_shortcut != old_config.quick_search_shortcut;

    // 1. 若快捷键变更，先安全重绑；冲突或格式非法直接返回错误且保持原快捷键可用
    let previous_shortcuts = if shortcuts_changed {
        let app_for_sc = app.clone();
        let qc = config.quick_capture_shortcut.clone();
        let qs = config.quick_search_shortcut.clone();
        Some(
            run_with_runtime(&state, move |rt| {
                let prev = rt.shortcuts.clone();
                let new_shortcuts = shortcuts::rebind_shortcuts(
                    &app_for_sc,
                    &rt.shortcuts,
                    Some(qc.as_str()),
                    qs.as_deref(),
                )?;
                rt.shortcuts = new_shortcuts;
                Ok(prev)
            })
            .await?,
        )
    } else {
        None
    };

    // 2. 分场景处理：
    if path_changed || embedding_cfg_changed {
        // 先取消任何进行中的旧代后台 reindex，防止与新 Vault/新模型互相清表冲突
        if path_changed || embedding_cfg_changed {
            state.cancel_active_reindex();
        }
        if embedding_cfg_changed {
            state.maybe_unload_asr_for_local_reindex(
                &config.embedding_preset,
                config.has_remote_embedding_config(),
            );
        }

        if path_changed {
            state.clear_suppressed_hashes();
        }

        let existing_embedder = if embedding_cfg_changed {
            None
        } else {
            Some(state.embedder()?)
        };
        let suppressed_hashes = state.suppressed_hashes();
        let app_for_open = app.clone();
        let cfg_for_open = config.clone();

        let bundle_res = tauri::async_runtime::spawn_blocking(move || {
            open_vault_bundle(
                &app_for_open,
                &cfg_for_open,
                existing_embedder,
                suppressed_hashes,
            )
        })
        .await
        .map_err(|e| format!("热切换 Vault 任务异常: {}", e))?;

        let bundle = match bundle_res {
            Ok(b) => b,
            Err(err) => {
                if let Some(prev_sc) = previous_shortcuts {
                    let app_rb = app.clone();
                    let _ = run_with_runtime(&state, move |rt| {
                        if let Ok(restored) = shortcuts::rebind_shortcuts(
                            &app_rb,
                            &rt.shortcuts,
                            prev_sc.quick_capture.as_deref(),
                            prev_sc.quick_search.as_deref(),
                        ) {
                            rt.shortcuts = restored;
                        }
                        Ok(())
                    })
                    .await;
                }
                return Err(err);
            }
        };

        config.vault_path = bundle.vault_path.clone();
        let new_embedder = Arc::clone(&bundle.embedder);
        let new_vector_cache = bundle.vector_cache.clone();
        let new_read_pool = Arc::clone(&bundle.read_pool);
        let resolved_path = bundle.vault_path.clone();
        let new_watcher_active = bundle.watcher.is_some();
        let cfg_incoming = config.clone();
        let old_cfg_for_merge = old_config.clone();

        // 在短锁内合并最新并发配置，并把旧 Watcher / 旧 Vault 移出锁外再 Drop（绝不锁内 join）
        let (final_cfg, old_watcher, old_vault) = run_with_runtime(&state, move |rt| {
            let mut merged = merge_config_safely(&rt.config, &old_cfg_for_merge, &cfg_incoming);
            merged.vault_path = bundle.vault_path.clone();
            let mut new_vault = bundle.vault;
            new_vault.set_pinned_streams(merged.pinned_streams.clone());
            new_vault.set_auto_organize_enabled(merged.auto_organize_enabled);
            merged.save().map_err(map_err)?;

            let prev_vault = std::mem::replace(&mut rt.vault, new_vault);
            let prev_watcher = std::mem::replace(&mut rt.watcher, bundle.watcher);
            rt.vault_path = bundle.vault_path;
            rt.config = merged.clone();
            Ok((merged, prev_watcher, prev_vault))
        })
        .await?;

        // 在释放全局 runtime 锁之后于后台安全析构旧 Watcher（避免 join() 阻塞）
        tauri::async_runtime::spawn_blocking(move || {
            drop(old_watcher);
            drop(old_vault);
        });

        config = final_cfg;
        state.set_watcher_active(new_watcher_active);
        state.replace_shared_resources(
            resolved_path,
            config.clone(),
            new_embedder,
            new_vector_cache,
            new_read_pool,
        );

        if embedding_cfg_changed {
            let handles = state.snapshot_shared_vault_handles()?;
            let (gen, cancel) = state.begin_reindex();
            spawn_background_reindex(
                app.clone(),
                handles,
                Arc::clone(&state.reindex_generation),
                gen,
                cancel,
                config.embedding_preset.clone(),
            );
        }
    } else {
        let cfg_incoming = config.clone();
        let old_cfg_for_merge = old_config.clone();
        let (resolved_path, saved_cfg) = run_with_runtime(&state, move |rt| {
            let mut merged = merge_config_safely(&rt.config, &old_cfg_for_merge, &cfg_incoming);
            merged.vault_path = rt.vault_path.clone();
            if active_topic_days_changed {
                rt.vault.set_active_topic_days(merged.active_topic_days);
            }
            if merged.pinned_streams != rt.config.pinned_streams {
                rt.vault.set_pinned_streams(merged.pinned_streams.clone());
            }
            if merged.auto_organize_enabled != rt.config.auto_organize_enabled {
                rt.vault
                    .set_auto_organize_enabled(merged.auto_organize_enabled);
            }
            merged.save().map_err(map_err)?;
            rt.config = merged.clone();
            Ok((rt.vault_path.clone(), merged))
        })
        .await?;
        config = saved_cfg.clone();
        state.update_config_snapshot(resolved_path, saved_cfg);
    }

    if asr_cfg_changed {
        state.refresh_asr_manager(&config);
    }

    if path_changed || active_topic_days_changed {
        emit_vault_changed(&app, Vec::new(), None);
    }

    Ok(config)
}

#[tauri::command]
pub async fn get_model_status(
    state: State<'_, AppState>,
) -> Result<ModelPresetsSnapshot, String> {
    let (_vault_path, config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || {
        let manager = LocalModelManager::from_config(&config);
        Ok(manager.snapshot(&config))
    })
    .await
    .map_err(|e| format!("读取模型状态任务异常: {}", e))?
}

#[tauri::command]
pub async fn download_model(
    app: AppHandle,
    state: State<'_, AppState>,
    preset: EmbeddingPreset,
    hf_endpoint: Option<String>,
) -> Result<ModelPresetsSnapshot, String> {
    let (_vault_path, mut config) = state.snapshot_vault_and_config()?;
    if let Some(ep) = hf_endpoint {
        let trimmed = ep.trim();
        config.hf_endpoint = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }

    let app_for_progress = app.clone();
    let preset_for_dl = preset.clone();
    let cfg_for_dl = config.clone();

    let downloaded_info = tauri::async_runtime::spawn_blocking(move || {
        let manager = LocalModelManager::from_config(&cfg_for_dl);
        manager
            .download_preset_with_progress(&preset_for_dl, |progress| {
                let _ = app_for_progress.emit("model-download-progress", &progress);
            })
            .map_err(map_err)
    })
    .await
    .map_err(|e| format!("模型下载任务异常: {}", e))??;

    // 取消任何进行中的旧代重算，并释放闲置本地 ASR 内存
    let (gen, cancel) = state.begin_reindex();
    state.maybe_unload_asr_for_local_reindex(&preset, config.has_remote_embedding_config());

    let _ = app.emit(
        "model-download-progress",
        &ModelDownloadProgress {
            preset: preset.clone(),
            model_id: downloaded_info.id.clone(),
            stage: "reindexing".into(),
            file_name: String::new(),
            file_index: downloaded_info.files.len(),
            total_files: downloaded_info.files.len(),
            downloaded_bytes: downloaded_info.local_size_bytes.unwrap_or(0),
            total_bytes: downloaded_info.local_size_bytes.unwrap_or(1),
            percent: 90.0,
            message: Some("正在使用新本地模型重算全库语义向量…".into()),
        },
    );

    config.embedding_preset = preset.clone();

    let app_for_open = app.clone();
    let cfg_for_open = config.clone();
    let suppressed_hashes = state.suppressed_hashes();
    let bundle = tauri::async_runtime::spawn_blocking(move || {
        open_vault_bundle(&app_for_open, &cfg_for_open, None, suppressed_hashes)
    })
    .await
    .map_err(|e| format!("加载新模型任务异常: {}", e))??;

    let new_embedder = Arc::clone(&bundle.embedder);
    let new_vector_cache = bundle.vector_cache.clone();
    let new_read_pool = Arc::clone(&bundle.read_pool);
    let resolved_path = bundle.vault_path.clone();
    let new_watcher_active = bundle.watcher.is_some();
    let new_hf_endpoint = config.hf_endpoint.clone();
    let new_preset = preset.clone();

    let (saved_cfg, old_watcher, old_vault) = run_with_runtime(&state, move |rt| {
        let mut updated = rt.config.clone();
        updated.vault_path = bundle.vault_path.clone();
        updated.embedding_preset = new_preset;
        updated.hf_endpoint = new_hf_endpoint;
        updated.save().map_err(map_err)?;

        let mut new_vault = bundle.vault;
        new_vault.set_pinned_streams(updated.pinned_streams.clone());
        new_vault.set_auto_organize_enabled(updated.auto_organize_enabled);

        let prev_vault = std::mem::replace(&mut rt.vault, new_vault);
        let prev_watcher = std::mem::replace(&mut rt.watcher, bundle.watcher);
        rt.vault_path = bundle.vault_path;
        rt.config = updated.clone();
        Ok((updated, prev_watcher, prev_vault))
    })
    .await?;

    tauri::async_runtime::spawn_blocking(move || {
        drop(old_watcher);
        drop(old_vault);
    });

    config = saved_cfg;
    state.set_watcher_active(new_watcher_active);
    state.replace_shared_resources(
        resolved_path,
        config.clone(),
        new_embedder,
        new_vector_cache,
        new_read_pool,
    );

    let handles = state.snapshot_shared_vault_handles()?;
    let app_for_reindex = app.clone();
    let preset_for_reindex = preset.clone();
    let model_id_for_reindex = downloaded_info.id.clone();
    let total_files_count = downloaded_info.files.len();
    let local_size = downloaded_info.local_size_bytes.unwrap_or(1).max(1);
    let cancel_for_reindex = Arc::clone(&cancel);
    let gen_ref = Arc::clone(&state.reindex_generation);

    let indexed_count = tauri::async_runtime::spawn_blocking(move || {
        let vault = handles.open_vault()?;
        let mut last_emit = Instant::now() - StdDuration::from_secs(1);
        vault
            .reindex_with_progress_cancellable(&cancel_for_reindex, |done, total| {
                if cancel_for_reindex.load(Ordering::Relaxed)
                    || gen_ref.load(Ordering::SeqCst) != gen
                {
                    return;
                }
                let is_boundary = done == 0 || done >= total;
                if is_boundary || last_emit.elapsed() >= StdDuration::from_millis(120) {
                    let ratio = if total > 0 {
                        (done as f64) / (total as f64)
                    } else {
                        1.0
                    };
                    let pct = (90.0 + ratio * 9.5).clamp(90.0, 99.5);
                    let _ = app_for_reindex.emit(
                        "model-download-progress",
                        &ModelDownloadProgress {
                            preset: preset_for_reindex.clone(),
                            model_id: model_id_for_reindex.clone(),
                            stage: "reindexing".into(),
                            file_name: String::new(),
                            file_index: total_files_count,
                            total_files: total_files_count,
                            downloaded_bytes: local_size,
                            total_bytes: local_size,
                            percent: pct,
                            message: Some(format!(
                                "正在使用新本地模型重算全库语义向量 ({}/{})…",
                                done, total
                            )),
                        },
                    );
                    last_emit = Instant::now();
                }
            })
            .map_err(map_err)
    })
    .await
    .map_err(|e| format!("向量重建任务异常: {}", e))??;

    let cfg_for_snap = config.clone();
    let snapshot = tauri::async_runtime::spawn_blocking(move || {
        LocalModelManager::from_config(&cfg_for_snap).snapshot(&cfg_for_snap)
    })
    .await
    .map_err(|e| format!("读取模型快照异常: {}", e))?;

    if !cancel.load(Ordering::Relaxed) && state.reindex_generation.load(Ordering::SeqCst) == gen {
        let _ = app.emit(
            "model-download-progress",
            &ModelDownloadProgress {
                preset,
                model_id: downloaded_info.id,
                stage: "completed".into(),
                file_name: String::new(),
                file_index: downloaded_info.files.len(),
                total_files: downloaded_info.files.len(),
                downloaded_bytes: downloaded_info.local_size_bytes.unwrap_or(0),
                total_bytes: downloaded_info.local_size_bytes.unwrap_or(1),
                percent: 100.0,
                message: Some(format!("模型已就绪，已完成 {} 篇笔记向量索引", indexed_count)),
            },
        );
        emit_vault_changed(&app, Vec::new(), None);
    }

    Ok(snapshot)
}

#[tauri::command]
pub async fn delete_model(
    app: AppHandle,
    state: State<'_, AppState>,
    preset: EmbeddingPreset,
) -> Result<ModelPresetsSnapshot, String> {
    let (_vault_path, config) = state.snapshot_vault_and_config()?;
    let cfg_for_del = config.clone();
    let preset_for_del = preset.clone();

    tauri::async_runtime::spawn_blocking(move || {
        let manager = LocalModelManager::from_config(&cfg_for_del);
        manager.delete_preset_cache(&preset_for_del).map_err(map_err)
    })
    .await
    .map_err(|e| format!("清理模型缓存异常: {}", e))??;

    if config.embedding_preset == preset {
        let (_gen, cancel) = state.begin_reindex();
        let app_for_open = app.clone();
        let cfg_for_open = config.clone();
        let suppressed_hashes = state.suppressed_hashes();
        let bundle = tauri::async_runtime::spawn_blocking(move || {
            open_vault_bundle(&app_for_open, &cfg_for_open, None, suppressed_hashes)
        })
        .await
        .map_err(|e| format!("重建运行态异常: {}", e))??;

        let new_embedder = Arc::clone(&bundle.embedder);
        let new_vector_cache = bundle.vector_cache.clone();
        let new_read_pool = Arc::clone(&bundle.read_pool);
        let resolved_path = bundle.vault_path.clone();
        let new_watcher_active = bundle.watcher.is_some();

        let (latest_cfg, old_watcher, old_vault) = run_with_runtime(&state, move |rt| {
            let mut new_vault = bundle.vault;
            new_vault.set_pinned_streams(rt.config.pinned_streams.clone());
            new_vault.set_auto_organize_enabled(rt.config.auto_organize_enabled);
            let prev_vault = std::mem::replace(&mut rt.vault, new_vault);
            let prev_watcher = std::mem::replace(&mut rt.watcher, bundle.watcher);
            rt.vault_path = bundle.vault_path;
            Ok((rt.config.clone(), prev_watcher, prev_vault))
        })
        .await?;

        tauri::async_runtime::spawn_blocking(move || {
            drop(old_watcher);
            drop(old_vault);
        });

        state.set_watcher_active(new_watcher_active);
        state.replace_shared_resources(
            resolved_path,
            latest_cfg,
            new_embedder,
            new_vector_cache,
            new_read_pool,
        );

        let handles = state.snapshot_shared_vault_handles()?;
        if let Err(err) = tauri::async_runtime::spawn_blocking(move || {
            let vault = handles.open_vault()?;
            vault
                .reindex_with_progress_cancellable(&cancel, |_, _| {})
                .map_err(map_err)
        })
        .await
        .map_err(|e| format!("重建索引任务异常: {}", e))
        .and_then(|r| r)
        {
            eprintln!("[mote-desktop] 删除当前模型后重建索引提示: {}", err);
        }
    }

    let cfg_for_snap = config.clone();
    let snapshot = tauri::async_runtime::spawn_blocking(move || {
        LocalModelManager::from_config(&cfg_for_snap).snapshot(&cfg_for_snap)
    })
    .await
    .map_err(|e| format!("读取模型状态异常: {}", e))?;
    emit_vault_changed(&app, Vec::new(), None);
    Ok(snapshot)
}

/// 异步无锁读取生态状态：不再在主线程抢占 runtime 全局写锁，遍历 `$PATH` 下沉到后台线程
#[tauri::command]
pub async fn get_ecosystem_status(state: State<'_, AppState>) -> Result<EcosystemStatus, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    let watcher_active = state.is_watcher_active();
    tauri::async_runtime::spawn_blocking(move || {
        Ok(ecosystem::get_ecosystem_status(&vault_path, watcher_active))
    })
    .await
    .map_err(|e| format!("读取生态状态任务异常: {}", e))?
}

#[tauri::command]
pub async fn install_skill(target: Option<String>) -> Result<InstallSkillResult, String> {
    tauri::async_runtime::spawn_blocking(move || ecosystem::install_skill(target.as_deref()))
        .await
        .map_err(|e| format!("安装 Skill 任务异常: {}", e))?
}

#[tauri::command]
pub async fn test_llm_connection(
    base_url: String,
    api_key: Option<String>,
    model: String,
) -> Result<LlmConnectionTestResult, String> {
    let url = base_url.trim().to_string();
    let model_id = model.trim().to_string();
    if url.is_empty() {
        return Err("请先填写 Base URL".to_string());
    }
    if model_id.is_empty() {
        return Err("请先选择或填写模型名称".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let client = LlmClient::new(url, api_key, model_id);
        client.test_connection().map_err(map_err)
    })
    .await
    .map_err(|e| format!("测试任务异常: {}", e))?
}

#[tauri::command]
pub async fn fetch_llm_models(
    base_url: String,
    api_key: Option<String>,
) -> Result<Vec<String>, String> {
    let url = base_url.trim().to_string();
    if url.is_empty() {
        return Err("请先填写 Base URL".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let client = LlmClient::new(url, api_key, "");
        client.list_models().map_err(map_err)
    })
    .await
    .map_err(|e| format!("拉取模型列表异常: {}", e))?
}

#[tauri::command]
pub fn hide_quick_capture(app: AppHandle) -> Result<(), String> {
    shortcuts::hide_quick_capture(&app);
    Ok(())
}

// ============================================================================
// 语音识别（ASR）多档位模型、硬件预检、自检与云端连接测试
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct AsrDownloadAndCheckResult {
    pub snapshot: AsrPresetsSnapshot,
    pub smoke_test: AsrSmokeTestResult,
}

/// 临时文件 RAII 守护，确保压缩音频解码产物在转写完成或出错后自动清理
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn validate_preset_download_gate(
    check: &mote_core::local_asr::AsrHardwareCheck,
    force: bool,
) -> Result<(), String> {
    if check.level == "blocked" || !check.can_download {
        let detail = if check.reasons.is_empty() {
            check.headline.clone()
        } else {
            format!("{}：{}", check.headline, check.reasons.join("；"))
        };
        return Err(format!("当前设备不满足该模型运行条件，已阻止下载（{}）", detail));
    }
    if check.requires_confirmation && !force {
        let detail = if check.reasons.is_empty() {
            check.headline.clone()
        } else {
            format!("{}：{}", check.headline, check.reasons.join("；"))
        };
        return Err(format!(
            "当前设备运行该模型存在性能或内存压力，需二次确认后再下载（{}）",
            detail
        ));
    }
    Ok(())
}

#[tauri::command]
pub async fn get_asr_model_status(state: State<'_, AppState>) -> Result<AsrModelStatus, String> {
    let manager = state.asr_manager()?;
    tauri::async_runtime::spawn_blocking(move || Ok(manager.status()))
        .await
        .map_err(|e| format!("读取语音模型状态任务异常: {}", e))?
}

#[tauri::command]
pub async fn download_asr_model(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AsrModelStatus, String> {
    let (_vault_path, config) = state.snapshot_vault_and_config()?;
    state.refresh_asr_manager(&config);
    let manager = state.asr_manager()?;
    let app_for_ev = app.clone();

    tauri::async_runtime::spawn_blocking(move || {
        manager
            .download_with_progress(|progress| {
                let _ = app_for_ev.emit("asr-model-download-progress", &progress);
            })
            .map_err(map_err)
    })
    .await
    .map_err(|e| format!("离线语音模型下载任务异常: {}", e))?
}

#[tauri::command]
pub async fn delete_asr_model(state: State<'_, AppState>) -> Result<AsrModelStatus, String> {
    let manager = state.asr_manager()?;
    tauri::async_runtime::spawn_blocking(move || {
        manager.delete_cache().map_err(map_err)?;
        Ok(manager.status())
    })
    .await
    .map_err(|e| format!("删除离线语音模型任务异常: {}", e))?
}

#[tauri::command]
pub async fn get_asr_presets_snapshot(
    state: State<'_, AppState>,
) -> Result<AsrPresetsSnapshot, String> {
    let (_vault_path, config) = state.snapshot_vault_and_config()?;
    let manager = state.asr_manager()?;
    tauri::async_runtime::spawn_blocking(move || Ok(manager.presets_snapshot(&config)))
        .await
        .map_err(|e| format!("获取语音识别档位快照异常: {}", e))?
}

#[tauri::command]
pub async fn download_asr_preset(
    app: AppHandle,
    state: State<'_, AppState>,
    preset: AsrPreset,
    force: Option<bool>,
) -> Result<AsrDownloadAndCheckResult, String> {
    if matches!(preset, AsrPreset::RemoteApi | AsrPreset::Disabled) {
        return Err("仅本地离线语音模型档位需要下载".to_string());
    }

    let (_vault_path, config) = state.snapshot_vault_and_config()?;
    state.refresh_asr_manager(&config);
    let manager = state.asr_manager()?;
    let app_for_ev = app.clone();
    let force_download = force.unwrap_or(false);

    tauri::async_runtime::spawn_blocking(move || {
        let (_hw, check) = manager.hardware_check_for_preset(preset);
        validate_preset_download_gate(&check, force_download)?;

        manager
            .download_preset_with_progress(preset, |progress| {
                let _ = app_for_ev.emit("asr-model-download-progress", &progress);
            })
            .map_err(map_err)?;

        let smoke_test = match manager.smoke_test_preset(preset) {
            Ok(res) => res,
            Err(err) => AsrSmokeTestResult {
                ok: false,
                preset,
                load_ms: 0,
                infer_ms: 0,
                rtf: 0.0,
                sample_text: String::new(),
                message: format!("冷启动自检失败：{}", err),
            },
        };

        let snapshot = manager.presets_snapshot(&config);
        Ok(AsrDownloadAndCheckResult {
            snapshot,
            smoke_test,
        })
    })
    .await
    .map_err(|e| format!("语音模型下载与自检任务异常: {}", e))?
}

#[tauri::command]
pub async fn delete_asr_preset(
    state: State<'_, AppState>,
    preset: AsrPreset,
) -> Result<AsrPresetsSnapshot, String> {
    let (_vault_path, config) = state.snapshot_vault_and_config()?;
    let manager = state.asr_manager()?;
    tauri::async_runtime::spawn_blocking(move || {
        manager.delete_preset_cache(preset).map_err(map_err)?;
        Ok(manager.presets_snapshot(&config))
    })
    .await
    .map_err(|e| format!("删除语音模型缓存任务异常: {}", e))?
}

#[tauri::command]
pub async fn smoke_test_asr_preset(
    state: State<'_, AppState>,
    preset: AsrPreset,
) -> Result<AsrSmokeTestResult, String> {
    let manager = state.asr_manager()?;
    tauri::async_runtime::spawn_blocking(move || manager.smoke_test_preset(preset).map_err(map_err))
        .await
        .map_err(|e| format!("语音模型冷启动自检任务异常: {}", e))?
}

#[tauri::command]
pub async fn test_asr_api_connection(
    base_url: String,
    api_key: Option<String>,
    model: String,
) -> Result<AsrConnectionTestResult, String> {
    let url = base_url.trim().to_string();
    let model_id = model.trim().to_string();
    if url.is_empty() {
        return Err("请先填写云端 ASR Base URL".to_string());
    }
    if model_id.is_empty() {
        return Err("请先选择或填写云端 ASR 模型名称".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let client = RemoteAsrClient::new(url, api_key, model_id, None).map_err(map_err)?;
        client.test_connection().map_err(map_err)
    })
    .await
    .map_err(|e| format!("云端 ASR 连接测试任务异常: {}", e))?
}

// ============================================================================
// 卡片双轨录制与逐字稿管理
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct StopRecordingResult {
    pub note: Note,
    pub recording: RecordingMeta,
    pub segments: Vec<TranscriptSegment>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TranscriptResponse {
    pub recording: RecordingMeta,
    pub audio_abs_path: String,
    pub segments: Vec<TranscriptSegment>,
    pub raw_markdown: String,
}

#[tauri::command]
pub async fn check_audio_permissions() -> Result<AudioPermissionStatus, String> {
    tauri::async_runtime::spawn_blocking(audio::check_audio_permissions)
        .await
        .map_err(|e| format!("检查音频权限任务异常: {}", e))
}

#[tauri::command]
pub async fn start_card_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    note_id: String,
    capture_mic: bool,
    capture_system: bool,
) -> Result<ActiveRecordingState, String> {
    let (vault_root, config, embedder, _read_pool) = state.snapshot_read_context()?;
    let asr_manager = state.asr_manager()?;
    let recording = Arc::clone(&state.recording);
    let app_handle = app.clone();

    tauri::async_runtime::spawn_blocking(move || {
        // 无锁校验目标笔记存在（不阻塞全局 runtime 写锁）
        let _ = read_note_lockfree(&vault_root, &note_id, false)?;

        let active_preset = config.asr_preset;
        let model_ready = match active_preset {
            AsrPreset::Disabled => false,
            AsrPreset::RemoteApi => config.has_remote_asr_config(),
            AsrPreset::SenseVoiceSmallInt8 | AsrPreset::FunAsrNano2512Int8 => {
                asr_manager.is_preset_downloaded(active_preset)
            }
        };
        let asr_hook: Option<Arc<dyn audio::AsrTranscriptionHook>> = if model_ready {
            Some(Arc::new(LocalAsrHook::new(
                asr_manager,
                active_preset,
                config.clone(),
            )))
        } else {
            None
        };

        if model_ready {
            maybe_unload_embedder_for_local_asr_with(&vault_root, &embedder, active_preset);
        }

        recording.start(
            app_handle,
            StartRecordingParams {
                note_id,
                vault_root,
                capture_mic,
                capture_system,
                asr_language: config.asr_language.clone(),
                model_ready,
                asr_hook,
            },
        )
    })
    .await
    .map_err(|e| format!("启动录音任务异常: {}", e))?
}

#[tauri::command]
pub async fn pause_card_recording(
    state: State<'_, AppState>,
) -> Result<ActiveRecordingState, String> {
    let recording = Arc::clone(&state.recording);
    tauri::async_runtime::spawn_blocking(move || recording.pause())
        .await
        .map_err(|e| format!("暂停录音任务异常: {}", e))?
}

#[tauri::command]
pub async fn resume_card_recording(
    state: State<'_, AppState>,
) -> Result<ActiveRecordingState, String> {
    let recording = Arc::clone(&state.recording);
    tauri::async_runtime::spawn_blocking(move || recording.resume())
        .await
        .map_err(|e| format!("恢复录音任务异常: {}", e))?
}

#[tauri::command]
pub async fn stop_card_recording(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<StopRecordingResult, String> {
    let recording = Arc::clone(&state.recording);
    let (note_id, rec_meta, segments) = tauri::async_runtime::spawn_blocking(move || recording.stop())
        .await
        .map_err(|e| format!("停止录音任务异常: {}", e))??;

    let rec_for_attach = rec_meta.clone();
    let note = run_with_runtime(&state, move |rt| {
        rt.vault
            .attach_recording(&note_id, rec_for_attach)
            .map_err(map_err)
    })
    .await?;

    emit_vault_changed(
        &app,
        vec![note.path.to_string_lossy().to_string()],
        Some(&note.meta.id),
    );

    Ok(StopRecordingResult {
        note,
        recording: rec_meta,
        segments,
    })
}

#[tauri::command]
pub async fn get_active_recording_state(
    state: State<'_, AppState>,
) -> Result<Option<ActiveRecordingState>, String> {
    let recording = Arc::clone(&state.recording);
    tauri::async_runtime::spawn_blocking(move || recording.active_state())
        .await
        .map_err(|e| format!("查询录音状态任务异常: {}", e))?
}

/// 纯只读文件操作：无锁直读笔记与逐字稿，绝不争抢全局 runtime 写锁
#[tauri::command]
pub async fn get_note_transcript(
    state: State<'_, AppState>,
    note_id: String,
    recording_id: String,
) -> Result<TranscriptResponse, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || {
        let (recording, abs_path, raw_markdown, segments) =
            read_transcript_lockfree(&vault_path, &note_id, &recording_id)?;
        Ok(TranscriptResponse {
            recording,
            audio_abs_path: abs_path.to_string_lossy().to_string(),
            segments,
            raw_markdown,
        })
    })
    .await
    .map_err(|e| format!("读取逐字稿任务异常: {}", e))?
}

#[tauri::command]
pub async fn delete_note_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    note_id: String,
    recording_id: String,
) -> Result<Note, String> {
    if state.recording.is_recording_busy(&recording_id)? {
        return Err("该录音正在录制或保存中，请先等待结束后再删除".to_string());
    }

    let note = run_with_runtime(&state, move |rt| {
        rt.vault
            .delete_recording(&note_id, &recording_id)
            .map_err(map_err)
    })
    .await?;

    emit_vault_changed(
        &app,
        vec![note.path.to_string_lossy().to_string()],
        Some(&note.meta.id),
    );
    Ok(note)
}

#[tauri::command]
pub async fn retranscribe_note_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    note_id: String,
    recording_id: String,
    preset_override: Option<AsrPreset>,
) -> Result<TranscriptResponse, String> {
    if state.recording.is_recording_busy(&recording_id)? {
        return Err("该录音正在录制或保存中，请先等待结束后再重新转写".to_string());
    }

    // 1. 无锁直读配置与录音文件路径，完全不抢占全局 runtime 写锁
    let (vault_path, config, embedder_for_mem, _read_pool) = state.snapshot_read_context()?;
    let note_id_read = note_id.clone();
    let rec_id_read = recording_id.clone();
    let vault_for_read = vault_path.clone();

    let (resolved_recording_id, audio_abs_path, note_path) =
        tauri::async_runtime::spawn_blocking(move || {
            let note = read_note_lockfree(&vault_for_read, &note_id_read, false)?;
            let rec = if rec_id_read.trim().is_empty() {
                note.meta.recordings.last().cloned()
            } else {
                note.meta
                    .recordings
                    .iter()
                    .find(|r| r.id == rec_id_read)
                    .cloned()
            }
            .ok_or_else(|| format!("未找到对应的录音记录: {}", rec_id_read))?;

            let abs_path = resolve_recording_abs_path(&vault_for_read, &rec.audio_rel_path)?;
            Ok::<_, String>((rec.id, abs_path, note.path.to_string_lossy().to_string()))
        })
        .await
        .map_err(|e| format!("读取录音信息异常: {}", e))??;

    if !audio_abs_path.exists() {
        return Err(format!(
            "录音音频文件不存在或已被移除: {}",
            audio_abs_path.display()
        ));
    }

    let target_preset = preset_override.unwrap_or(config.asr_preset);
    let asr_manager = state.asr_manager()?;

    match target_preset {
        AsrPreset::Disabled => {
            return Err(
                "当前未启用语音识别引擎，请在「重新转写」菜单中选择识别引擎，或前往设置页开启"
                    .to_string(),
            );
        }
        AsrPreset::RemoteApi => {
            if !config.has_remote_asr_config() {
                return Err(
                    "尚未配置云端 ASR API，请先前往「设置 → 语音与模板」填写 Base URL 与模型"
                        .to_string(),
                );
            }
        }
        AsrPreset::SenseVoiceSmallInt8 | AsrPreset::FunAsrNano2512Int8 => {
            if !asr_manager.is_preset_downloaded(target_preset) {
                return Err(
                    "目标本地语音模型尚未下载，请先前往「设置 → 语音与模板」完成下载"
                        .to_string(),
                );
            }
        }
    }

    // 2. 在后台线程执行音频解码与完整重转
    let audio_for_infer = audio_abs_path.clone();
    let cfg_for_infer = config.clone();
    let segments = tauri::async_runtime::spawn_blocking(move || {
        static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

        maybe_unload_embedder_for_local_asr_with(&vault_path, &embedder_for_mem, target_preset);

        let is_wav = audio_for_infer
            .extension()
            .and_then(|e| e.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("wav"))
            .unwrap_or(false);

        let (_tmp_guard, wav_path) = if is_wav {
            (None, audio_for_infer)
        } else {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_wav = std::env::temp_dir().join(format!(
                "mote_retranscribe_{}_{}_{}.wav",
                std::process::id(),
                Local::now().timestamp_millis(),
                seq
            ));
            let guard = TempFileGuard(tmp_wav.clone());
            audio::decode_audio_to_16k_wav(&audio_for_infer, &tmp_wav)?;
            (Some(guard), tmp_wav)
        };

        asr_manager
            .transcribe_wav_file_with_preset(
                &wav_path,
                &cfg_for_infer.asr_language,
                target_preset,
                &cfg_for_infer,
            )
            .map_err(map_err)
    })
    .await
    .map_err(|e| format!("后台重新转写任务异常: {}", e))??;

    // 3. 短锁原子写回 .transcript.md 并同步刷新 SQLite FTS5 全文索引
    let note_id_write = note_id.clone();
    let rec_id_write = resolved_recording_id.clone();
    let segs_for_write = segments.clone();
    let (recording, raw_markdown) = run_with_runtime(&state, move |rt| {
        rt.vault
            .replace_recording_transcript(&note_id_write, &rec_id_write, &segs_for_write)
            .map_err(map_err)
    })
    .await?;

    emit_vault_changed(&app, vec![note_path], Some(&note_id));

    Ok(TranscriptResponse {
        recording,
        audio_abs_path: audio_abs_path.to_string_lossy().to_string(),
        segments,
        raw_markdown,
    })
}

// ============================================================================
// 会议纪要模板管理与流式整理
// ============================================================================

#[tauri::command]
pub async fn list_meeting_templates(
    state: State<'_, AppState>,
) -> Result<Vec<MeetingTemplate>, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || {
        templates::list_templates(&vault_path).map_err(map_err)
    })
    .await
    .map_err(|e| format!("读取会议模板列表异常: {}", e))?
}

#[tauri::command]
pub async fn save_meeting_template(
    state: State<'_, AppState>,
    input: SaveTemplateInput,
) -> Result<MeetingTemplate, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || {
        templates::save_template(&vault_path, input).map_err(map_err)
    })
    .await
    .map_err(|e| format!("保存会议模板异常: {}", e))?
}

#[tauri::command]
pub async fn delete_meeting_template(
    state: State<'_, AppState>,
    id: String,
) -> Result<Vec<MeetingTemplate>, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || {
        templates::delete_template(&vault_path, &id).map_err(map_err)
    })
    .await
    .map_err(|e| format!("删除会议模板异常: {}", e))?
}

#[tauri::command]
pub async fn reset_builtin_template(
    state: State<'_, AppState>,
    id: String,
) -> Result<MeetingTemplate, String> {
    let (vault_path, _config) = state.snapshot_vault_and_config()?;
    tauri::async_runtime::spawn_blocking(move || {
        templates::reset_builtin_template(&vault_path, &id).map_err(map_err)
    })
    .await
    .map_err(|e| format!("恢复内置模板异常: {}", e))?
}

#[tauri::command]
pub async fn generate_meeting_summary(
    app: AppHandle,
    state: State<'_, AppState>,
    note_id: String,
    recording_id: String,
    template_id: String,
    apply_mode: Option<String>,
) -> Result<Note, String> {
    let (vault_path, config) = state.snapshot_vault_and_config()?;
    if !config.has_llm_config() {
        return Err(
            "尚未配置 LLM API，请前往「设置 → 归类与 AI」配置 Base URL 与模型后再整理会议纪要"
                .to_string(),
        );
    }

    let base_url = config
        .llm_base_url
        .clone()
        .unwrap_or_default()
        .trim()
        .to_string();
    let api_key = config.llm_api_key.clone();
    let model = config
        .llm_model
        .clone()
        .unwrap_or_default()
        .trim()
        .to_string();

    // 1. 无锁直读模板、当前正文与逐字稿快照，彻底避免抢占全局 runtime 写锁
    let note_id_read = note_id.clone();
    let rec_id_read = recording_id.clone();
    let tpl_id_read = template_id.clone();
    let vault_for_read = vault_path.clone();

    let (template, user_notes_snapshot, resolved_recording_id, raw_transcript) =
        tauri::async_runtime::spawn_blocking(move || {
            let tpl = templates::get_template(&vault_for_read, &tpl_id_read).map_err(map_err)?;
            let note = read_note_lockfree(&vault_for_read, &note_id_read, false)?;
            let (rec, _audio_abs, raw_md, _segs) =
                read_transcript_lockfree(&vault_for_read, &note_id_read, &rec_id_read)?;
            Ok::<_, String>((tpl, note.body, rec.id, raw_md))
        })
        .await
        .map_err(|e| format!("读取会议纪要上下文异常: {}", e))??;

    // 2. 在后台线程执行 SSE 流式 LLM 生成，并按 40ms 合批节流推送 `meeting-summary-delta`
    let app_ev = app.clone();
    let ev_note_id = note_id.clone();
    let ev_rec_id = resolved_recording_id.clone();
    let ev_tpl_id = template.id.clone();
    let tpl_for_gen = template.clone();

    let summary_md = tauri::async_runtime::spawn_blocking(move || {
        let client = LlmClient::new(base_url, api_key, model);
        let mut delta_buf = String::new();
        let mut last_emit = Instant::now() - SUMMARY_DELTA_THROTTLE;

        let result = generate_meeting_summary_streaming(
            &client,
            &tpl_for_gen,
            &user_notes_snapshot,
            &raw_transcript,
            &mut |delta| {
                if delta.is_empty() {
                    return;
                }
                delta_buf.push_str(delta);
                if last_emit.elapsed() >= SUMMARY_DELTA_THROTTLE {
                    let chunk = std::mem::take(&mut delta_buf);
                    let _ = app_ev.emit(
                        "meeting-summary-delta",
                        MeetingSummaryDeltaEvent {
                            note_id: ev_note_id.clone(),
                            recording_id: ev_rec_id.clone(),
                            template_id: ev_tpl_id.clone(),
                            delta: chunk,
                            done: false,
                        },
                    );
                    last_emit = Instant::now();
                }
            },
        )
        .map_err(map_err);

        // 冲刷最后一块残余缓冲
        if !delta_buf.is_empty() {
            let _ = app_ev.emit(
                "meeting-summary-delta",
                MeetingSummaryDeltaEvent {
                    note_id: ev_note_id.clone(),
                    recording_id: ev_rec_id.clone(),
                    template_id: ev_tpl_id.clone(),
                    delta: delta_buf,
                    done: false,
                },
            );
        }

        result
    })
    .await
    .map_err(|e| format!("会议纪要流式生成任务异常: {}", e))??;

    // 3. 重新读取最新笔记正文并无损合入纪要区块（防止生成期间用户手写补充丢失）
    let mode = SummaryApplyMode::from_opt_str(apply_mode.as_deref());
    let note_id_write = note_id.clone();
    let rec_id_write = resolved_recording_id.clone();
    let tpl_id_write = template.id.clone();

    let updated_note = run_with_runtime(&state, move |rt| {
        let latest = rt.vault.get_note(&note_id_write).map_err(map_err)?;
        let merged_body = apply_summary_to_body(&latest.body, &summary_md, mode);
        rt.vault
            .update_note_content(&note_id_write, merged_body, None, None)
            .map_err(map_err)?;
        rt.vault
            .update_recording_template(&note_id_write, &rec_id_write, &tpl_id_write)
            .map_err(map_err)
    })
    .await?;

    // 4. 通知前端流式结束并触发 Vault 刷新
    let _ = app.emit(
        "meeting-summary-delta",
        MeetingSummaryDeltaEvent {
            note_id: note_id.clone(),
            recording_id: resolved_recording_id,
            template_id: template.id,
            delta: String::new(),
            done: true,
        },
    );
    emit_vault_changed(
        &app,
        vec![updated_note.path.to_string_lossy().to_string()],
        Some(&updated_note.meta.id),
    );

    Ok(updated_note)
}

// ============================================================================
// 应用版本信息与软件更新（Tauri Minisign 自动更新 + GitHub Releases 降级检测）
// ============================================================================

#[tauri::command]
pub async fn get_app_info(app: AppHandle) -> Result<AppInfoDto, String> {
    tauri::async_runtime::spawn_blocking(move || updater::build_app_info(&app))
        .await
        .map_err(|e| format!("读取应用版本信息异常: {}", e))
}

#[tauri::command]
pub async fn get_update_state(state: State<'_, AppState>) -> Result<UpdateStateDto, String> {
    Ok(state.updater.snapshot())
}

#[tauri::command]
pub async fn check_for_updates(
    app: AppHandle,
    state: State<'_, AppState>,
    manual: Option<bool>,
) -> Result<UpdateStateDto, String> {
    let manager = Arc::clone(&state.updater);
    updater::check_for_updates(&app, &manager, manual.unwrap_or(true)).await
}

#[tauri::command]
pub async fn download_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<UpdateStateDto, String> {
    let manager = Arc::clone(&state.updater);
    updater::download_update(&app, &manager).await
}

#[tauri::command]
pub async fn install_update_and_restart(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    updater::install_update_and_restart(&app, &state).await
}

#[tauri::command]
pub async fn open_release_page(url: Option<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        updater::open_external_release_url(url.as_deref())
    })
    .await
    .map_err(|e| format!("打开发布页面异常: {}", e))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_datetime_opt_handles_iso_date_and_empty() {
        assert!(parse_datetime_opt(None).unwrap().is_none());
        assert!(parse_datetime_opt(Some("   ".into())).unwrap().is_none());
        assert!(parse_datetime_opt(Some("2026-12-16T10:30:00+08:00".into()))
            .unwrap()
            .is_some());
        assert!(parse_datetime_opt(Some("2026-12-16".into()))
            .unwrap()
            .is_some());
        assert!(parse_datetime_opt(Some("invalid-date".into())).is_err());
    }

    #[test]
    fn validate_preset_download_gate_enforces_blocked_and_caution() {
        use mote_core::local_asr::AsrHardwareCheck;

        let blocked = AsrHardwareCheck {
            level: "blocked".into(),
            can_download: false,
            requires_confirmation: false,
            headline: "空间不足".into(),
            reasons: vec!["可用磁盘空间不足 2.5 GB".into()],
        };
        assert!(validate_preset_download_gate(&blocked, false).is_err());
        assert!(validate_preset_download_gate(&blocked, true).is_err());

        let caution = AsrHardwareCheck {
            level: "caution".into(),
            can_download: true,
            requires_confirmation: true,
            headline: "谨慎运行".into(),
            reasons: vec!["内存 8 GB 可能较慢".into()],
        };
        assert!(validate_preset_download_gate(&caution, false).is_err());
        assert!(validate_preset_download_gate(&caution, true).is_ok());

        let recommended = AsrHardwareCheck {
            level: "recommended".into(),
            can_download: true,
            requires_confirmation: false,
            headline: "推荐运行".into(),
            reasons: vec![],
        };
        assert!(validate_preset_download_gate(&recommended, false).is_ok());
    }

    #[test]
    fn temp_file_guard_removes_file_on_drop() {
        let tmp = std::env::temp_dir().join(format!(
            "mote_temp_guard_test_{}.wav",
            std::process::id()
        ));
        std::fs::write(&tmp, b"dummy").unwrap();
        assert!(tmp.exists());
        {
            let _guard = TempFileGuard(tmp.clone());
        }
        assert!(!tmp.exists());
    }

    #[test]
    fn save_attachment_lockfree_avoids_overwrite_and_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!(
            "mote_att_lockfree_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let b64 = base64::engine::general_purpose::STANDARD.encode(b"hello-img");
        let r1 = save_attachment_base64_lockfree(&dir, "20261217-101010-abcd", "pic.png", &b64)
            .unwrap();
        let r2 = save_attachment_base64_lockfree(&dir, "20261217-101010-abcd", "pic.png", &b64)
            .unwrap();
        assert_ne!(r1.absolute_path, r2.absolute_path);
        assert!(r1.absolute_path.exists());
        assert!(r2.absolute_path.exists());

        // 非法 note_id 必须拒绝
        assert!(save_attachment_base64_lockfree(&dir, "../escape", "pic.png", &b64).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_config_safely_preserves_concurrent_pinned_streams() {
        let mut old = GlobalConfig::default();
        old.pinned_streams = vec!["工作".into()];

        let mut latest = old.clone();
        latest.pinned_streams = vec!["工作".into(), "灵感".into()];

        let mut incoming = old.clone();
        incoming.active_topic_days = 60;

        let merged = merge_config_safely(&latest, &old, &incoming);
        assert_eq!(merged.active_topic_days, 60);
        assert_eq!(merged.pinned_streams, vec!["工作".to_string(), "灵感".to_string()]);
    }
}
