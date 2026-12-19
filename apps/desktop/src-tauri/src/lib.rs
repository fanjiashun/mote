mod audio;
mod commands;
mod ecosystem;
mod shortcuts;
mod state;
mod tray;
mod updater;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use mote_core::local_asr::LocalAsrManager;
use mote_core::{default_vault_path, resolve_vault_path, GlobalConfig};
use tauri::{AppHandle, Manager, RunEvent, WindowEvent};

use crate::shortcuts::ShortcutRegistration;
use crate::state::{
    build_shared_embedder, emit_vault_changed, open_vault_bundle, AppState,
    EmbeddingBackfillWorker, SharedResources, SharedVaultHandles, VaultRuntime,
};

static SHUTDOWN_STARTED: AtomicBool = AtomicBool::new(false);

/// 应用退出前的幂等优雅收尾：
/// 1. 取消活跃的后台全库重算任务；
/// 2. 若有正在进行的录音，先完整停止、转码 `.m4a` 并挂载回笔记 Frontmatter，绝不丢失会议录音；
/// 3. 优雅停止后台 Embedding 回填 worker。
pub fn graceful_shutdown(app: &AppHandle) {
    if SHUTDOWN_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    state.cancel_active_reindex();

    if let Some(stop_res) = state.recording.stop_if_active() {
        match stop_res {
            Ok((note_id, rec_meta, _segments)) => {
                // 退出前即使 runtime 锁曾 poisoned 也必须恢复内部句柄完成挂载，绝不丢失会议录音
                let rt = state
                    .runtime
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Err(err) = rt.vault.attach_recording(&note_id, rec_meta) {
                    eprintln!(
                        "[mote-desktop] 退出前挂载录音至笔记 {} 失败: {}",
                        note_id, err
                    );
                } else {
                    eprintln!(
                        "[mote-desktop] 退出前已优雅保存并挂载录音至笔记 {}",
                        note_id
                    );
                }
            }
            Err(err) => {
                eprintln!("[mote-desktop] 退出前停止录音失败: {}", err);
            }
        }
    }

    // 等待任何由前端 `stop_card_recording` 触发且仍在 `attach_recording` 落盘途中的挂载完成
    state.recording.wait_for_finishing_attachments();

    state.backfill_worker.shutdown();
    state.history.shutdown();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let mut config = GlobalConfig::load().unwrap_or_default();
            let vault_path = resolve_vault_path(None).unwrap_or_else(|_| config.vault_path.clone());
            config.vault_path = vault_path.clone();

            let suppressed_hashes: Arc<Mutex<HashMap<PathBuf, String>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let shared_embedder = build_shared_embedder(&config);

            // 若配置的 Vault 目录因 macOS TCC 权限或外接盘不可用而无法打开，
            // 自动优雅回退至不受 TCC 限制的 ~/Mote，绝不闪退
            let bundle = match open_vault_bundle(
                app.handle(),
                &config,
                Some(Arc::clone(&shared_embedder)),
                Arc::clone(&suppressed_hashes),
            ) {
                Ok(ok) => ok,
                Err(first_err) => {
                    let fallback = default_vault_path();
                    eprintln!(
                        "[mote-desktop] 打开配置 Vault ({}) 失败: {}，自动回退至 {}",
                        config.vault_path.display(),
                        first_err,
                        fallback.display()
                    );
                    config.vault_path = fallback;
                    open_vault_bundle(
                        app.handle(),
                        &config,
                        Some(Arc::clone(&shared_embedder)),
                        Arc::clone(&suppressed_hashes),
                    )
                    .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?
                }
            };

            // 启动时注册全局快捷键（冲突时记录日志但不阻断启动）
            let initial_shortcuts = match shortcuts::rebind_shortcuts(
                app.handle(),
                &ShortcutRegistration::default(),
                Some(config.quick_capture_shortcut.as_str()),
                config.quick_search_shortcut.as_deref(),
            ) {
                Ok(reg) => reg,
                Err(err) => {
                    eprintln!("[mote-desktop] 启动时全局快捷键注册提示: {}", err);
                    ShortcutRegistration::default()
                }
            };

            let asr_manager = Arc::new(LocalAsrManager::from_config(&config));
            config.vault_path = bundle.vault_path.clone();
            let watcher_active = bundle.watcher.is_some();

            let initial_handles = SharedVaultHandles {
                vault_path: bundle.vault_path.clone(),
                config: config.clone(),
                embedder: Arc::clone(&bundle.embedder),
                vector_cache: bundle.vector_cache.clone(),
                suppressed_hashes: Arc::clone(&suppressed_hashes),
            };
            let backfill_worker =
                EmbeddingBackfillWorker::spawn(app.handle().clone(), initial_handles.clone());

            // 将非关键路径的过期回收站清理下沉到后台线程，加速冷启动首屏渲染
            let trash_retention_days = config.trash_retention_days;
            let app_for_purge = app.handle().clone();
            std::thread::Builder::new()
                .name("mote-startup-purge".to_string())
                .spawn(move || {
                    if let Ok(vault) = initial_handles.open_vault() {
                        if let Ok(purged) = vault.purge_expired_trash(trash_retention_days) {
                            if !purged.is_empty() {
                                emit_vault_changed(&app_for_purge, Vec::new(), None);
                            }
                        }
                    }
                })
                .ok();

            let current_version = app.package_info().version.to_string();

            app.manage(AppState {
                runtime: Arc::new(Mutex::new(VaultRuntime {
                    vault_path: bundle.vault_path.clone(),
                    vault: bundle.vault,
                    config: config.clone(),
                    watcher: bundle.watcher,
                    shortcuts: initial_shortcuts,
                })),
                shared: RwLock::new(SharedResources {
                    vault_path: bundle.vault_path,
                    config,
                    embedder: bundle.embedder,
                    vector_cache: bundle.vector_cache,
                    read_pool: bundle.read_pool,
                }),
                suppressed_hashes,
                watcher_active: AtomicBool::new(watcher_active),
                recording: Arc::new(audio::RecordingManager::new()),
                asr_manager: Mutex::new(asr_manager),
                retranscribe_cancels: Arc::new(Mutex::new(std::collections::HashMap::new())),
                reindex_generation: Arc::new(AtomicU64::new(0)),
                reindex_cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
                backfill_worker,
                history: mote_core::HistoryRecorder::new(),
                updater: Arc::new(updater::UpdateManager::new(current_version)),
            });

            if let Err(err) = tray::setup_tray(app) {
                eprintln!("[mote-desktop] 初始化菜单栏托盘失败: {}", err);
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let label = window.label();
                if label == "main" || label == "quick-capture" {
                    // 拦截关闭事件改为隐藏驻留菜单栏，确保全局快捷键与速记浮窗 50ms 随时可用
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_app_state,
            commands::list_notes,
            commands::list_stream,
            commands::list_timeline_months,
            commands::get_stream_cards_by_ids,
            commands::get_note_created_at,
            commands::touch_note,
            commands::merge_notes,
            commands::split_note,
            commands::update_pinned_streams,
            commands::delete_stream,
            commands::rename_stream,
            commands::get_note,
            commands::get_trashed_note,
            commands::reveal_note_in_finder,
            commands::export_note_to_docx,
            commands::create_note,
            commands::update_note_content,
            commands::organize_note,
            commands::ai_organize_note,
            commands::search_notes,
            commands::parse_natural_query,
            commands::ask_notes,
            commands::related_notes,
            commands::list_taxonomy,
            commands::get_stream_explorer,
            commands::audit_classification,
            commands::apply_classification_audit,
            commands::undo_classification_audit,
            commands::get_classification_rules,
            commands::save_classification_rules,
            commands::mark_stream_source,
            commands::trash_note,
            commands::restore_note,
            commands::purge_note,
            commands::restore_notes_batch,
            commands::purge_notes_batch,
            commands::empty_trash,
            commands::save_attachment,
            commands::get_config,
            commands::save_config,
            commands::get_ecosystem_status,
            commands::install_skill,
            commands::get_model_status,
            commands::download_model,
            commands::delete_model,
            commands::test_llm_connection,
            commands::fetch_llm_models,
            commands::hide_quick_capture,
            commands::get_asr_model_status,
            commands::download_asr_model,
            commands::delete_asr_model,
            commands::get_asr_presets_snapshot,
            commands::download_asr_preset,
            commands::delete_asr_preset,
            commands::smoke_test_asr_preset,
            commands::test_asr_api_connection,
            commands::check_audio_permissions,
            commands::start_card_recording,
            commands::pause_card_recording,
            commands::resume_card_recording,
            commands::stop_card_recording,
            commands::get_active_recording_state,
            commands::get_note_transcript,
            commands::delete_note_recording,
            commands::pick_audio_file,
            commands::import_note_recording,
            commands::retranscribe_note_recording,
            commands::cancel_retranscribe_note_recording,
            commands::list_meeting_templates,
            commands::save_meeting_template,
            commands::delete_meeting_template,
            commands::reset_builtin_template,
            commands::extract_sample_document_text,
            commands::distill_template_from_sample,
            commands::generate_meeting_summary,
            commands::list_writing_styles,
            commands::save_writing_style,
            commands::delete_writing_style,
            commands::reset_builtin_writing_style,
            commands::list_learned_preferences,
            commands::confirm_learned_preference,
            commands::delete_learned_preference,
            commands::clear_learned_preferences,
            commands::list_note_revisions,
            commands::get_note_revision_detail,
            commands::restore_note_revision,
            commands::close_note_history_session,
            commands::get_app_info,
            commands::get_update_state,
            commands::check_for_updates,
            commands::download_update,
            commands::install_update_and_restart,
            commands::open_release_page,
        ])
        .build(tauri::generate_context!())
        .expect("error while building mote desktop application");

    app.run(|app_handle, event| match event {
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            if !has_visible_windows {
                shortcuts::open_main_window(app_handle, None);
            }
        }
        RunEvent::ExitRequested { .. } | RunEvent::Exit => {
            graceful_shutdown(app_handle);
        }
        _ => {}
    });
}
