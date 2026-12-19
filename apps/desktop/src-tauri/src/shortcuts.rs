use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

const TOGGLE_RECORDING_DEBOUNCE_MS: u64 = 500;
static PROCESS_START: OnceLock<Instant> = OnceLock::new();
static LAST_TOGGLE_RECORDING_MS: AtomicU64 = AtomicU64::new(0);

fn monotonic_millis() -> u64 {
    let start = PROCESS_START.get_or_init(Instant::now);
    start.elapsed().as_millis().min(u64::MAX as u128 - 1) as u64
}

fn allow_toggle_recording_at(now_ms: u64, last_slot: &AtomicU64) -> bool {
    // 存入 now_ms + 1，使 0 专用于表示「从未触发」
    let stamped = now_ms.saturating_add(1);
    let mut prev = last_slot.load(Ordering::Acquire);
    loop {
        if prev != 0 && stamped.saturating_sub(prev) < TOGGLE_RECORDING_DEBOUNCE_MS {
            return false;
        }
        match last_slot.compare_exchange_weak(
            prev,
            stamped,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(actual) => prev = actual,
        }
    }
}

/// 切换预热常驻的 `quick-capture` 速记浮窗显隐
pub fn toggle_quick_capture(app: &AppHandle) {
    let Some(win) = app.get_webview_window("quick-capture") else {
        return;
    };
    match win.is_visible() {
        Ok(true) => {
            let _ = win.hide();
        }
        _ => {
            let _ = win.center();
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            let _ = win.emit("focus-quick-capture", serde_json::json!({}));
        }
    }
}

/// 隐藏 `quick-capture` 速记浮窗（不销毁，保持常驻预热）
pub fn hide_quick_capture(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("quick-capture") {
        let _ = win.hide();
    }
}

/// 显示并聚焦主窗口，可选定位某篇笔记
pub fn open_main_window(app: &AppHandle, note_id: Option<&str>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        if let Some(id) = note_id {
            let _ = win.emit("select-note", serde_json::json!({ "note_id": id }));
        }
    }
}

/// 呼出主窗口并打开 `⌘K` 瞬查浮层
pub fn trigger_quick_search(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        let _ = win.emit("open-quick-search", serde_json::json!({}));
    }
}

/// 呼出主窗口并根据当前录音状态触发开始或停止录制（内置 500ms 原子防抖，防连点并发建空白笔记）
pub fn trigger_toggle_recording(app: &AppHandle) {
    if !allow_toggle_recording_at(monotonic_millis(), &LAST_TOGGLE_RECORDING_MS) {
        return;
    }

    let tray_state = app
        .try_state::<crate::state::AppState>()
        .map(|st| st.recording.tray_state())
        .unwrap_or(crate::tray::TrayRecordingState::Idle);

    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let _ = win.unminimize();
    let _ = win.show();
    let _ = win.set_focus();

    match tray_state {
        crate::tray::TrayRecordingState::Idle => {
            let _ = win.emit("tray-start-recording", serde_json::json!({}));
        }
        crate::tray::TrayRecordingState::Recording | crate::tray::TrayRecordingState::Paused => {
            let _ = win.emit("tray-stop-recording", serde_json::json!({}));
        }
        crate::tray::TrayRecordingState::Starting | crate::tray::TrayRecordingState::Stopping => {
            // 过渡态仅唤起主窗口，避免重复触发
        }
    }
}

/// 解析用户输入的快捷键字符串（兼容 Option / Cmd 等 macOS 习惯写法）
pub fn parse_shortcut(raw: &str) -> Result<Shortcut, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("快捷键不能为空".to_string());
    }
    let normalized = trimmed
        .split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "option" | "opt" | "⌥" => "Alt".to_string(),
            "cmd" | "command" | "meta" | "⌘" => "CommandOrControl".to_string(),
            "ctrl" | "control" | "⌃" => "Control".to_string(),
            "shift" | "⇧" => "Shift".to_string(),
            "space" | "spacebar" => "Space".to_string(),
            other => {
                let p = part.trim();
                if p.len() == 1 {
                    p.to_ascii_uppercase()
                } else {
                    other.to_string()
                }
            }
        })
        .collect::<Vec<_>>()
        .join("+");

    Shortcut::from_str(&normalized)
        .or_else(|_| Shortcut::from_str(trimmed))
        .map_err(|e| {
            format!(
                "无效的快捷键格式 \"{}\"（示例：Alt+Space、CommandOrControl+Shift+K）：{}",
                raw, e
            )
        })
}

#[derive(Debug, Clone, Default)]
pub struct ShortcutRegistration {
    pub quick_capture: Option<String>,
    pub quick_search: Option<String>,
}

fn unregister_registration(app: &AppHandle, reg: &ShortcutRegistration) {
    let manager = app.global_shortcut();
    for raw in [reg.quick_capture.as_deref(), reg.quick_search.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Ok(sc) = parse_shortcut(raw) {
            let _ = manager.unregister(sc);
        }
    }
}

/// 安全重绑全局快捷键：先校验新快捷键格式，再精准注销旧绑并注册新绑；
/// 若注册失败（如被系统或其他应用占用），自动清理本次半注册项并恢复旧绑。
pub fn rebind_shortcuts(
    app: &AppHandle,
    previous: &ShortcutRegistration,
    quick_capture: Option<&str>,
    quick_search: Option<&str>,
) -> Result<ShortcutRegistration, String> {
    let qc_raw = quick_capture
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let qs_raw = quick_search
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let qc_parsed = match qc_raw.as_deref() {
        Some(raw) => Some((raw.to_string(), parse_shortcut(raw)?)),
        None => None,
    };
    let qs_parsed = match qs_raw.as_deref() {
        Some(raw) => Some((raw.to_string(), parse_shortcut(raw)?)),
        None => None,
    };

    if let (Some((qc_s, qc_k)), Some((qs_s, qs_k))) = (&qc_parsed, &qs_parsed) {
        if qc_k == qs_k {
            return Err(format!(
                "全局速记 ({}) 与全局瞬查 ({}) 不能使用相同快捷键",
                qc_s, qs_s
            ));
        }
    }

    // 精准注销先前由本模块注册的快捷键，避免粗暴 unregister_all 误伤其他快捷键
    unregister_registration(app, previous);

    let register_result = register_pair(app, qc_parsed.as_ref(), qs_parsed.as_ref());
    match register_result {
        Ok(()) => Ok(ShortcutRegistration {
            quick_capture: qc_raw,
            quick_search: qs_raw,
        }),
        Err(err) => {
            let attempted = ShortcutRegistration {
                quick_capture: qc_raw,
                quick_search: qs_raw,
            };
            unregister_registration(app, &attempted);
            let prev_qc = previous
                .quick_capture
                .as_deref()
                .and_then(|s| parse_shortcut(s).ok().map(|k| (s.to_string(), k)));
            let prev_qs = previous
                .quick_search
                .as_deref()
                .and_then(|s| parse_shortcut(s).ok().map(|k| (s.to_string(), k)));
            let _ = register_pair(app, prev_qc.as_ref(), prev_qs.as_ref());
            Err(err)
        }
    }
}

fn register_pair(
    app: &AppHandle,
    qc: Option<&(String, Shortcut)>,
    qs: Option<&(String, Shortcut)>,
) -> Result<(), String> {
    let manager = app.global_shortcut();

    if let Some((raw, shortcut)) = qc {
        manager
            .on_shortcut(*shortcut, |app_handle, _sc, event| {
                if event.state == ShortcutState::Pressed {
                    toggle_quick_capture(app_handle);
                }
            })
            .map_err(|e| format!("注册全局速记快捷键 \"{}\" 失败（可能已被系统或其他应用占用）：{}", raw, e))?;
    }

    if let Some((raw, shortcut)) = qs {
        manager
            .on_shortcut(*shortcut, |app_handle, _sc, event| {
                if event.state == ShortcutState::Pressed {
                    trigger_quick_search(app_handle);
                }
            })
            .map_err(|e| format!("注册全局瞬查快捷键 \"{}\" 失败（可能已被系统或其他应用占用）：{}", raw, e))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_shortcuts_supports_standard_and_macos_aliases() {
        assert!(parse_shortcut("Alt+Space").is_ok());
        assert!(parse_shortcut("Option+Space").is_ok());
        assert!(parse_shortcut("CommandOrControl+Shift+K").is_ok());
        assert!(parse_shortcut("Cmd+Shift+M").is_ok());
        assert!(parse_shortcut("").is_err());
        assert!(parse_shortcut("NotARealKeyCombo+++").is_err());
    }

    #[test]
    fn toggle_recording_debounce_blocks_within_500ms_and_allows_after() {
        let slot = AtomicU64::new(0);
        // 首次触发（哪怕时间点为 0ms）也应放行
        assert!(allow_toggle_recording_at(0, &slot));
        // 500ms 窗口内连续触发被拦截
        assert!(!allow_toggle_recording_at(100, &slot));
        assert!(!allow_toggle_recording_at(499, &slot));
        // 满 500ms 放行，并开启新一轮 500ms 窗口
        assert!(allow_toggle_recording_at(500, &slot));
        assert!(!allow_toggle_recording_at(999, &slot));
        assert!(allow_toggle_recording_at(1000, &slot));
    }
}
