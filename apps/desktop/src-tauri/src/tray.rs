use std::sync::Mutex;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{App, AppHandle, Manager, Wry};

use crate::{shortcuts, updater};

const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/tray-icon.png");
const TRAY_ID: &str = "mote-tray";
const DEFAULT_TOOLTIP: &str = "Mote — 零摩擦本地笔记";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayRecordingState {
    Idle,
    Starting,
    Recording,
    Paused,
    Stopping,
}

impl TrayRecordingState {
    pub fn menu_spec(self) -> (&'static str, bool, &'static str) {
        match self {
            Self::Idle => ("开始录制", true, DEFAULT_TOOLTIP),
            Self::Starting => ("正在启动录制…", false, "Mote — 正在启动录制…"),
            Self::Recording => ("停止录制", true, "Mote — 正在录制…"),
            Self::Paused => ("停止录制（已暂停）", true, "Mote — 录音已暂停"),
            Self::Stopping => ("正在保存录制…", false, "Mote — 正在保存录制…"),
        }
    }
}

struct TrayHandles {
    record_item: Mutex<MenuItem<Wry>>,
    check_updates_item: Mutex<MenuItem<Wry>>,
}

pub fn setup_tray(app: &App) -> tauri::Result<()> {
    // 移除硬编码 accelerator，避免自定义快捷键后菜单显示过期以及与全局快捷键/前端 ⌘K 双触发竞争
    let show_main = MenuItem::with_id(app, "show_main", "显示 Mote 主窗口", true, None::<&str>)?;
    let quick_capture = MenuItem::with_id(app, "quick_capture", "新建速记", true, None::<&str>)?;
    let toggle_recording =
        MenuItem::with_id(app, "toggle_recording", "开始录制", true, None::<&str>)?;
    let quick_search = MenuItem::with_id(app, "quick_search", "瞬查笔记", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let check_updates =
        MenuItem::with_id(app, "check_updates", "检查更新…", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "退出 Mote", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &show_main,
            &quick_capture,
            &toggle_recording,
            &quick_search,
            &sep1,
            &check_updates,
            &sep2,
            &quit,
        ],
    )?;

    app.manage(TrayHandles {
        record_item: Mutex::new(toggle_recording),
        check_updates_item: Mutex::new(check_updates),
    });

    let icon = Image::from_bytes(TRAY_ICON_PNG)?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon_templated(icon)
        .tooltip(DEFAULT_TOOLTIP)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app_handle, event| match event.id.as_ref() {
            "show_main" => shortcuts::open_main_window(app_handle, None),
            "quick_capture" => shortcuts::toggle_quick_capture(app_handle),
            "toggle_recording" => shortcuts::trigger_toggle_recording(app_handle),
            "quick_search" => shortcuts::trigger_quick_search(app_handle),
            "check_updates" => updater::open_about_update_settings(app_handle),
            "quit" => {
                let handle = app_handle.clone();
                // 在后台线程优雅停止录音与清理任务后再退出，避免卡死托盘主事件循环
                std::thread::spawn(move || {
                    crate::graceful_shutdown(&handle);
                    handle.exit(0);
                });
            }
            _ => {}
        })
        .build(app)?;

    Ok(())
}

/// 非阻塞派发至主线程，直接读取 `RecordingManager::tray_state()` 的最新权威状态并同步更新托盘菜单与 tooltip：
/// 1. 绝不在后台线程阻塞等待 AppKit 主线程（杜绝与原生弹窗/模态面板互锁）；
/// 2. 彻底根治并发状态切换导致的托盘状态乱序覆盖。
pub fn update_tray_recording_state(app: &AppHandle) {
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let state = app_handle
            .try_state::<crate::state::AppState>()
            .map(|st| st.recording.tray_state())
            .unwrap_or(TrayRecordingState::Idle);
        let (label, enabled, tooltip) = state.menu_spec();
        if let Some(handles) = app_handle.try_state::<TrayHandles>() {
            if let Ok(item) = handles.record_item.lock() {
                let _ = item.set_text(label);
                let _ = item.set_enabled(enabled);
            }
        }
        if let Some(tray) = app_handle.tray_by_id(TRAY_ID) {
            let _ = tray.set_tooltip(Some(tooltip));
        }
    });
}

/// 非阻塞派发至主线程动态更新托盘菜单中的「检查更新」条目文案
pub fn update_tray_update_label(app: &AppHandle, available_version: Option<&str>) {
    let label = match available_version {
        Some(ver) if !ver.trim().is_empty() => format!("发现新版本 v{}…", ver.trim()),
        _ => "检查更新…".to_string(),
    };
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(handles) = app_handle.try_state::<TrayHandles>() else {
            return;
        };
        if let Ok(item) = handles.check_updates_item.lock() {
            let _ = item.set_text(label);
        };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_recording_state_menu_specs_are_consistent() {
        assert_eq!(
            TrayRecordingState::Idle.menu_spec(),
            ("开始录制", true, DEFAULT_TOOLTIP)
        );
        assert!(!TrayRecordingState::Starting.menu_spec().1);
        assert_eq!(TrayRecordingState::Recording.menu_spec().0, "停止录制");
        assert!(TrayRecordingState::Recording.menu_spec().1);
        assert!(TrayRecordingState::Paused.menu_spec().1);
        assert!(!TrayRecordingState::Stopping.menu_spec().1);
    }
}
