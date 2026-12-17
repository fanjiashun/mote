use std::sync::Mutex;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{App, AppHandle, Manager, Wry};

use crate::{shortcuts, updater};

const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/tray-icon.png");

struct TrayHandles {
    check_updates_item: Mutex<MenuItem<Wry>>,
}

pub fn setup_tray(app: &App) -> tauri::Result<()> {
    // 移除硬编码 accelerator，避免自定义快捷键后菜单显示过期以及与全局快捷键/前端 ⌘K 双触发竞争
    let show_main = MenuItem::with_id(app, "show_main", "显示 Mote 主窗口", true, None::<&str>)?;
    let quick_capture = MenuItem::with_id(app, "quick_capture", "新建速记", true, None::<&str>)?;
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
            &quick_search,
            &sep1,
            &check_updates,
            &sep2,
            &quit,
        ],
    )?;

    app.manage(TrayHandles {
        check_updates_item: Mutex::new(check_updates),
    });

    let icon = Image::from_bytes(TRAY_ICON_PNG)?;

    TrayIconBuilder::with_id("mote-tray")
        .icon(icon)
        .icon_as_template(true)
        .tooltip("Mote — 零摩擦本地笔记")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app_handle, event| match event.id.as_ref() {
            "show_main" => shortcuts::open_main_window(app_handle, None),
            "quick_capture" => shortcuts::toggle_quick_capture(app_handle),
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

/// 根据更新检测结果动态更新托盘菜单中的「检查更新」条目文案
pub fn update_tray_update_label(app: &AppHandle, available_version: Option<&str>) {
    let Some(handles) = app.try_state::<TrayHandles>() else {
        return;
    };
    if let Ok(item) = handles.check_updates_item.lock() {
        let label = match available_version {
            Some(ver) if !ver.trim().is_empty() => format!("发现新版本 v{}…", ver.trim()),
            _ => "检查更新…".to_string(),
        };
        let _ = item.set_text(label);
    };
}
