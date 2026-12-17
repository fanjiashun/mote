use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use semver::Version;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::ecosystem;
use crate::state::AppState;
use crate::tray;

pub const GITHUB_REPO: &str = "fanjiashun/mote";
pub const GITHUB_REPO_URL: &str = "https://github.com/fanjiashun/mote";
pub const GITHUB_RELEASES_URL: &str = "https://github.com/fanjiashun/mote/releases";
const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/fanjiashun/mote/releases/latest";

pub const UPDATE_STATE_EVENT: &str = "update-state-changed";
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(80);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    ReadyToInstall,
    Installing,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    InApp,
    ExternalRelease,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub pub_date: Option<String>,
    pub notes: Option<String>,
    pub download_url: Option<String>,
    pub release_url: String,
    pub asset_size: Option<u64>,
    pub mode: UpdateMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStateDto {
    pub status: UpdateStatus,
    pub current_version: String,
    pub available: Option<UpdateReleaseInfo>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub progress_percent: Option<u8>,
    pub last_checked_at: Option<String>,
    pub error: Option<String>,
    pub manual: bool,
}

impl UpdateStateDto {
    pub fn initial(current_version: String) -> Self {
        Self {
            status: UpdateStatus::Idle,
            current_version,
            available: None,
            downloaded_bytes: 0,
            total_bytes: None,
            progress_percent: None,
            last_checked_at: None,
            error: None,
            manual: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppInfoDto {
    pub name: String,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub platform_label: String,
    pub is_dev: bool,
    pub in_app_update_ready: bool,
    pub repository_url: String,
    pub releases_url: String,
    pub cli_version: Option<String>,
}

struct PendingInAppUpdate {
    update: Update,
    downloaded_bytes: Option<Vec<u8>>,
}

pub struct UpdateManager {
    state: Mutex<UpdateStateDto>,
    pending: Mutex<Option<PendingInAppUpdate>>,
    busy: AtomicBool,
}

struct BusyReset<'a>(&'a AtomicBool);
impl Drop for BusyReset<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl UpdateManager {
    pub fn new(current_version: String) -> Self {
        Self {
            state: Mutex::new(UpdateStateDto::initial(current_version)),
            pending: Mutex::new(None),
            busy: AtomicBool::new(false),
        }
    }

    pub fn snapshot(&self) -> UpdateStateDto {
        self.state
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| UpdateStateDto::initial(env!("CARGO_PKG_VERSION").to_string()))
    }

    fn set_and_emit(&self, app: &AppHandle, mutator: impl FnOnce(&mut UpdateStateDto)) -> UpdateStateDto {
        let next = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            mutator(&mut guard);
            guard.clone()
        };
        let _ = app.emit(UPDATE_STATE_EVENT, &next);

        // 同步刷新菜单栏托盘中的「检查更新」提示文案
        let badge_ver = match next.status {
            UpdateStatus::Available | UpdateStatus::ReadyToInstall => {
                next.available.as_ref().map(|r| r.version.as_str())
            }
            _ => None,
        };
        tray::update_tray_update_label(app, badge_ver);

        next
    }
}

/// 读取当前应用是否配置了有效的 Tauri Minisign 公钥（支持 `tauri.conf.json` 与编译期环境变量）。
pub fn configured_updater_pubkey(app: &AppHandle) -> Option<String> {
    if let Some(env_key) = option_env!("MOTE_UPDATER_PUBKEY") {
        let trimmed = env_key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    let conf = app.config();
    conf.plugins
        .0
        .get("updater")
        .and_then(|v| v.get("pubkey"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn platform_display_label() -> String {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "macOS (Apple Silicon)".to_string(),
        ("macos", "x86_64") => "macOS (Intel)".to_string(),
        ("windows", arch) => format!("Windows ({})", arch),
        ("linux", arch) => format!("Linux ({})", arch),
        (os, arch) => format!("{} ({})", os, arch),
    }
}

fn detect_cli_version() -> Option<String> {
    let cli = ecosystem::detect_cli_path()?;
    let output = Command::new(cli).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first_line = text.lines().next()?.trim();
    if first_line.is_empty() {
        return None;
    }
    // `mote 0.1.0` -> `0.1.0`
    Some(
        first_line
            .split_whitespace()
            .last()
            .unwrap_or(first_line)
            .trim_start_matches('v')
            .to_string(),
    )
}

pub fn build_app_info(app: &AppHandle) -> AppInfoDto {
    let pkg = app.package_info();
    let has_pubkey = configured_updater_pubkey(app).is_some();
    AppInfoDto {
        name: pkg.name.clone(),
        version: pkg.version.to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        platform_label: platform_display_label(),
        is_dev: cfg!(debug_assertions),
        in_app_update_ready: has_pubkey && !cfg!(debug_assertions),
        repository_url: GITHUB_REPO_URL.to_string(),
        releases_url: GITHUB_RELEASES_URL.to_string(),
        cli_version: detect_cli_version(),
    }
}

pub fn parse_semver(raw: &str) -> Option<Version> {
    let cleaned = raw.trim().trim_start_matches('v').trim_start_matches('V');
    Version::parse(cleaned).ok()
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

#[derive(Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GithubLatestRelease {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

fn select_macos_asset<'a>(
    assets: &'a [GithubReleaseAsset],
    arch: &str,
) -> Option<&'a GithubReleaseAsset> {
    let preferred_tokens: &[&str] = match arch {
        "aarch64" => &["aarch64", "arm64", "universal"],
        "x86_64" => &["x64", "x86_64", "intel", "universal"],
        _ => &["universal"],
    };

    // 优先匹配对应架构的 .dmg 安装包
    for token in preferred_tokens {
        if let Some(asset) = assets.iter().find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".dmg") && lower.contains(token)
        }) {
            return Some(asset);
        }
    }

    // 其次匹配任意 .dmg
    if let Some(asset) = assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".dmg"))
    {
        return Some(asset);
    }

    // 再次匹配对应架构的 .app.tar.gz
    for token in preferred_tokens {
        if let Some(asset) = assets.iter().find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".app.tar.gz") && lower.contains(token)
        }) {
            return Some(asset);
        }
    }

    None
}

fn check_github_release_fallback(
    current_version: &str,
) -> Result<Option<UpdateReleaseInfo>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(HTTP_TIMEOUT)
        .build();

    let resp = agent
        .get(GITHUB_LATEST_RELEASE_API)
        .set("Accept", "application/vnd.github+json")
        .set(
            "User-Agent",
            &format!("Mote/{} (+{})", current_version, GITHUB_REPO_URL),
        )
        .call();

    match resp {
        Ok(ok_resp) => {
            let release: GithubLatestRelease = ok_resp
                .into_json()
                .map_err(|e| format!("解析发布信息失败: {}", e))?;
            if release.draft || release.prerelease {
                return Ok(None);
            }
            let normalized_ver = release
                .tag_name
                .trim()
                .trim_start_matches('v')
                .trim_start_matches('V')
                .to_string();
            if !is_newer_version(current_version, &normalized_ver) {
                return Ok(None);
            }
            let asset = select_macos_asset(&release.assets, std::env::consts::ARCH);
            let release_url = release
                .html_url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| {
                    format!("{}/tag/{}", GITHUB_RELEASES_URL, release.tag_name.trim())
                });
            Ok(Some(UpdateReleaseInfo {
                version: normalized_ver,
                pub_date: release.published_at,
                notes: release.body.filter(|b| !b.trim().is_empty()),
                download_url: asset.map(|a| a.browser_download_url.clone()),
                release_url,
                asset_size: asset.and_then(|a| a.size),
                mode: UpdateMode::ExternalRelease,
            }))
        }
        Err(ureq::Error::Status(404, _)) => {
            // 仓库尚未发布任何 Release，视为当前已是最新版本
            Ok(None)
        }
        Err(ureq::Error::Status(403, _)) => Err(
            "GitHub API 访问频率暂时受限，请稍后再试或直接打开发布页查看".to_string(),
        ),
        Err(ureq::Error::Status(code, _)) => Err(format!("检查更新服务器返回状态码 HTTP {}", code)),
        Err(ureq::Error::Transport(err)) => Err(format!("无法连接更新服务器，请检查网络：{}", err)),
    }
}

fn build_release_tag_url(version: &str) -> String {
    let clean = version.trim().trim_start_matches('v').trim_start_matches('V');
    format!("{}/tag/v{}", GITHUB_RELEASES_URL, clean)
}

/// 校验并放行外链 URL，仅允许打开 Mote 仓库及 GitHub Releases 相关页面，防范任意协议或域名跳转。
pub fn validate_external_release_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(GITHUB_RELEASES_URL.to_string());
    }
    let parsed =
        tauri::Url::parse(trimmed).map_err(|_| "无效的发布页链接格式".to_string())?;
    if parsed.scheme() != "https" {
        return Err("仅允许打开 HTTPS 协议的官方发布链接".to_string());
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path();
    let allowed = match host.as_str() {
        "github.com" => {
            let repo_prefix = format!("/{}", GITHUB_REPO);
            path == repo_prefix || path.starts_with(&format!("{}/", repo_prefix))
        }
        "objects.githubusercontent.com" | "release-assets.githubusercontent.com" => true,
        _ => false,
    };
    if !allowed {
        return Err("出于安全策略，仅允许打开 Mote 官方 GitHub 仓库与发布链接".to_string());
    }
    Ok(parsed.to_string())
}

pub fn open_external_release_url(raw: Option<&str>) -> Result<(), String> {
    let safe_url = validate_external_release_url(raw.unwrap_or(GITHUB_RELEASES_URL))?;

    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(&safe_url).status();
    #[cfg(target_os = "windows")]
    let status = Command::new("cmd")
        .args(["/C", "start", "", &safe_url])
        .status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = Command::new("xdg-open").arg(&safe_url).status();

    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("调用系统浏览器打开链接失败（退出码 {:?}）", s.code())),
        Err(e) => Err(format!("无法启动系统浏览器: {}", e)),
    }
}

pub async fn check_for_updates(
    app: &AppHandle,
    manager: &Arc<UpdateManager>,
    manual: bool,
) -> Result<UpdateStateDto, String> {
    if manager.busy.swap(true, Ordering::SeqCst) {
        return Ok(manager.snapshot());
    }
    let _guard = BusyReset(&manager.busy);

    let current_version = app.package_info().version.to_string();
    manager.set_and_emit(app, |s| {
        s.status = UpdateStatus::Checking;
        s.current_version = current_version.clone();
        s.error = None;
        s.manual = manual;
    });

    let now_iso = Local::now().to_rfc3339();
    let pubkey = configured_updater_pubkey(app);

    // 优先使用 Tauri 官方 Minisign 自动更新引擎（仅当配置了公钥且非 dev 模式）
    if let Some(key) = pubkey.filter(|_| !cfg!(debug_assertions)) {
        let updater_res = app
            .updater_builder()
            .pubkey(key)
            .timeout(HTTP_TIMEOUT)
            .build();

        match updater_res {
            Ok(updater) => match updater.check().await {
                Ok(Some(update)) => {
                    let release_info = UpdateReleaseInfo {
                        version: update.version.clone(),
                        pub_date: update.date.map(|d| d.to_string()),
                        notes: update.body.clone().filter(|b| !b.trim().is_empty()),
                        download_url: Some(update.download_url.to_string()),
                        release_url: build_release_tag_url(&update.version),
                        asset_size: None,
                        mode: UpdateMode::InApp,
                    };

                    {
                        let mut pending = manager
                            .pending
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        *pending = Some(PendingInAppUpdate {
                            update,
                            downloaded_bytes: None,
                        });
                    }

                    return Ok(manager.set_and_emit(app, |s| {
                        s.status = UpdateStatus::Available;
                        s.available = Some(release_info);
                        s.downloaded_bytes = 0;
                        s.total_bytes = None;
                        s.progress_percent = None;
                        s.last_checked_at = Some(now_iso.clone());
                        s.error = None;
                        s.manual = manual;
                    }));
                }
                Ok(None) => {
                    {
                        let mut pending = manager
                            .pending
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        *pending = None;
                    }
                    return Ok(manager.set_and_emit(app, |s| {
                        s.status = UpdateStatus::UpToDate;
                        s.available = None;
                        s.downloaded_bytes = 0;
                        s.total_bytes = None;
                        s.progress_percent = None;
                        s.last_checked_at = Some(now_iso.clone());
                        s.error = None;
                        s.manual = manual;
                    }));
                }
                Err(tauri_err) => {
                    // 若 latest.json 尚未上传（404）或不可用，优雅回退至 GitHub Releases API 检测，
                    // 保证用户依然能收到新版本通知与下载链接。
                    eprintln!(
                        "[mote-desktop] Tauri updater 检查失败，尝试回退 GitHub Releases API: {}",
                        tauri_err
                    );
                }
            },
            Err(build_err) => {
                eprintln!(
                    "[mote-desktop] 初始化 Tauri updater 失败，回退 GitHub Releases API: {}",
                    build_err
                );
            }
        }
    }

    // 降级 / 开发模式 / 尚未配置签名公钥时：通过 GitHub Releases API 检查最新版本
    let cur_ver_clone = current_version.clone();
    let fallback_res = tauri::async_runtime::spawn_blocking(move || {
        check_github_release_fallback(&cur_ver_clone)
    })
    .await
    .map_err(|e| format!("检查更新任务异常: {}", e))?;

    {
        let mut pending = manager
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *pending = None;
    }

    match fallback_res {
        Ok(Some(info)) => Ok(manager.set_and_emit(app, |s| {
            s.status = UpdateStatus::Available;
            s.available = Some(info);
            s.downloaded_bytes = 0;
            s.total_bytes = None;
            s.progress_percent = None;
            s.last_checked_at = Some(now_iso.clone());
            s.error = None;
            s.manual = manual;
        })),
        Ok(None) => Ok(manager.set_and_emit(app, |s| {
            s.status = UpdateStatus::UpToDate;
            s.available = None;
            s.downloaded_bytes = 0;
            s.total_bytes = None;
            s.progress_percent = None;
            s.last_checked_at = Some(now_iso.clone());
            s.error = None;
            s.manual = manual;
        })),
        Err(err_msg) => Ok(manager.set_and_emit(app, |s| {
            s.status = UpdateStatus::Error;
            s.last_checked_at = Some(now_iso.clone());
            s.error = Some(err_msg.clone());
            s.manual = manual;
        })),
    }
}

pub async fn download_update(
    app: &AppHandle,
    manager: &Arc<UpdateManager>,
) -> Result<UpdateStateDto, String> {
    if manager.busy.swap(true, Ordering::SeqCst) {
        return Ok(manager.snapshot());
    }
    let _guard = BusyReset(&manager.busy);

    let pending_update = {
        let mut pending = manager
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match pending.as_mut() {
            Some(slot) => {
                if slot.downloaded_bytes.is_some() {
                    return Ok(manager.snapshot());
                }
                slot.update.clone()
            }
            None => {
                return Err("当前版本需通过浏览器前往 GitHub Releases 下载安装包".to_string());
            }
        }
    };

    manager.set_and_emit(app, |s| {
        s.status = UpdateStatus::Downloading;
        s.downloaded_bytes = 0;
        s.total_bytes = None;
        s.progress_percent = Some(0);
        s.error = None;
    });

    let app_ev = app.clone();
    let mgr_ev = Arc::clone(manager);
    let mut downloaded_acc: u64 = 0;
    let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;

    let download_res = pending_update
        .download(
            |chunk_len, content_len| {
                downloaded_acc = downloaded_acc.saturating_add(chunk_len as u64);
                if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    let pct = content_len
                        .filter(|&total| total > 0)
                        .map(|total| ((downloaded_acc.saturating_mul(100)) / total).min(100) as u8);
                    mgr_ev.set_and_emit(&app_ev, |s| {
                        s.status = UpdateStatus::Downloading;
                        s.downloaded_bytes = downloaded_acc;
                        s.total_bytes = content_len;
                        s.progress_percent = pct;
                    });
                    last_emit = Instant::now();
                }
            },
            || {},
        )
        .await;

    match download_res {
        Ok(bytes) => {
            let final_size = bytes.len() as u64;
            {
                let mut pending = manager
                    .pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if let Some(slot) = pending.as_mut() {
                    slot.downloaded_bytes = Some(bytes);
                }
            }
            Ok(manager.set_and_emit(app, |s| {
                s.status = UpdateStatus::ReadyToInstall;
                s.downloaded_bytes = final_size;
                s.total_bytes = Some(final_size);
                s.progress_percent = Some(100);
                s.error = None;
            }))
        }
        Err(err) => {
            let msg = format!("下载或校验更新包失败: {}", err);
            Ok(manager.set_and_emit(app, |s| {
                s.status = UpdateStatus::Error;
                s.error = Some(msg.clone());
            }))
        }
    }
}

pub async fn install_update_and_restart(
    app: &AppHandle,
    state: &AppState,
) -> Result<(), String> {
    // 安全闸门：绝不允许在会议录音进行中重启覆盖安装，防止音频丢帧
    if state.recording.is_busy() {
        return Err("当前正在进行录音，请先结束并保存录音后再重启安装更新".to_string());
    }

    let manager = Arc::clone(&state.updater);
    if manager.busy.swap(true, Ordering::SeqCst) {
        return Err("更新任务正在执行中，请稍候".to_string());
    }
    let _guard = BusyReset(&manager.busy);

    let (update, bytes) = {
        let mut pending = manager
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match pending.take() {
            Some(PendingInAppUpdate {
                update,
                downloaded_bytes: Some(bytes),
            }) => (update, bytes),
            Some(other) => {
                *pending = Some(other);
                return Err("更新包尚未下载完成，请先点击下载更新".to_string());
            }
            None => {
                return Err("没有可安装的已下载更新包".to_string());
            }
        }
    };

    manager.set_and_emit(app, |s| {
        s.status = UpdateStatus::Installing;
        s.error = None;
    });

    // 先执行幂等优雅停机（取消重算、收尾录音、停止后台回填 worker），再落盘替换并重启
    let app_for_install = app.clone();
    let install_res = tauri::async_runtime::spawn_blocking(move || {
        crate::graceful_shutdown(&app_for_install);
        update.install(bytes).map_err(|e| format!("安装更新失败: {}", e))
    })
    .await
    .map_err(|e| format!("安装任务异常: {}", e))?;

    if let Err(err_msg) = install_res {
        manager.set_and_emit(app, |s| {
            s.status = UpdateStatus::Error;
            s.error = Some(err_msg.clone());
        });
        return Err(err_msg);
    }

    app.restart();
}

/// 打开主窗口并定位到设置页的「关于与更新」标签页
pub fn open_about_update_settings(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        let _ = win.emit(
            "open-settings-tab",
            serde_json::json!({ "tab": "about", "check": true }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_numeric_segments() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.2", "0.1.10"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "invalid"));
    }

    #[test]
    fn select_macos_asset_prefers_matching_arch_dmg() {
        let assets = vec![
            GithubReleaseAsset {
                name: "Mote_0.2.0_x64.dmg".into(),
                browser_download_url: "https://github.com/fanjiashun/mote/releases/download/v0.2.0/Mote_0.2.0_x64.dmg".into(),
                size: Some(12_000_000),
            },
            GithubReleaseAsset {
                name: "Mote_0.2.0_aarch64.dmg".into(),
                browser_download_url: "https://github.com/fanjiashun/mote/releases/download/v0.2.0/Mote_0.2.0_aarch64.dmg".into(),
                size: Some(11_000_000),
            },
        ];

        let arm = select_macos_asset(&assets, "aarch64").unwrap();
        assert!(arm.name.contains("aarch64"));

        let intel = select_macos_asset(&assets, "x86_64").unwrap();
        assert!(intel.name.contains("x64"));
    }

    #[test]
    fn validate_external_release_url_restricts_to_mote_github_only() {
        assert!(validate_external_release_url(
            "https://github.com/fanjiashun/mote/releases/tag/v0.2.0"
        )
        .is_ok());
        assert!(validate_external_release_url("https://github.com/fanjiashun/mote").is_ok());
        assert!(validate_external_release_url("").is_ok());

        assert!(validate_external_release_url("http://github.com/fanjiashun/mote").is_err());
        assert!(validate_external_release_url("https://github.com/other/repo").is_err());
        assert!(validate_external_release_url("https://evil.example.com/mote").is_err());
        assert!(validate_external_release_url("file:///etc/passwd").is_err());
    }
}
