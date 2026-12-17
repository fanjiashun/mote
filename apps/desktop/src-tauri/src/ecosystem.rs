use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use mote_core::config::{config_file_path, models_cache_dir};
use mote_core::storage::write_atomic;
use serde::Serialize;

pub const EMBEDDED_SKILL_MD: &str = include_str!("../../../../skill/SKILL.md");

#[derive(Debug, Clone, Serialize)]
pub struct EcosystemStatus {
    pub cli_path: Option<String>,
    pub cli_installed: bool,
    pub mcp_json: String,
    pub mcp_config_json: String,
    pub skill_installed: bool,
    pub skill_paths: Vec<String>,
    pub skill_path: Option<String>,
    pub vault_path: String,
    pub models_dir: String,
    pub config_path: String,
    pub watcher_active: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallSkillResult {
    pub installed_paths: Vec<String>,
    pub installed_path: String,
    pub message: String,
}

pub fn default_skill_targets() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    vec![home
        .join(".agents")
        .join("skills")
        .join("mote")
        .join("SKILL.md")]
}

pub fn detect_cli_path() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("mote");
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }

    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let fallbacks = [
        home.join(".cargo").join("bin").join("mote"),
        PathBuf::from("/opt/homebrew/bin/mote"),
        PathBuf::from("/usr/local/bin/mote"),
    ];
    for candidate in fallbacks {
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }

    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("mote");
            if is_executable(&sibling) {
                return Some(sibling);
            }
        }
    }

    None
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            return meta.permissions().mode() & 0o111 != 0;
        }
    }
    true
}

pub fn build_mcp_json(cli_path: Option<&Path>, vault_path: &Path) -> String {
    let command = cli_path
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "mote".to_string());
    let payload = serde_json::json!({
        "mcpServers": {
            "mote": {
                "command": command,
                "args": ["mcp", "serve"],
                "env": {
                    "MOTE_VAULT": vault_path.to_string_lossy().to_string()
                }
            }
        }
    });
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
}

pub fn get_ecosystem_status(vault_path: &Path, watcher_active: bool) -> EcosystemStatus {
    let cli = detect_cli_path();
    let mcp_json = build_mcp_json(cli.as_deref(), vault_path);

    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let candidate_skills = [
        home.join(".agents")
            .join("skills")
            .join("mote")
            .join("SKILL.md"),
        home.join(".claude")
            .join("skills")
            .join("mote")
            .join("SKILL.md"),
    ];

    let mut installed_skill_paths: Vec<String> = candidate_skills
        .iter()
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let skill_installed = !installed_skill_paths.is_empty();
    if installed_skill_paths.is_empty() {
        installed_skill_paths.push(candidate_skills[0].to_string_lossy().to_string());
    }

    let primary_skill = installed_skill_paths.first().cloned();
    EcosystemStatus {
        cli_installed: cli.is_some(),
        cli_path: cli.map(|p| p.to_string_lossy().to_string()),
        mcp_config_json: mcp_json.clone(),
        mcp_json,
        skill_installed,
        skill_paths: installed_skill_paths,
        skill_path: primary_skill,
        vault_path: vault_path.to_string_lossy().to_string(),
        models_dir: models_cache_dir().to_string_lossy().to_string(),
        config_path: config_file_path().to_string_lossy().to_string(),
        watcher_active,
    }
}

/// 校验并规范化 Skill 安装目标路径，防止任意目录创建或系统/敏感文件覆写。
/// 仅允许写入：
/// - `~/.agents/skills/...`
/// - `~/.claude/skills/...`
/// - `~/.cursor/skills/...`
/// - `~/.codex/skills/...`
/// - `~/.gemini/...`
/// - 或位于用户主目录下且路径包含独立 `skills` 目录段的安全子路径
pub fn validate_skill_target_path(raw_target: &str) -> Result<PathBuf, String> {
    if raw_target.contains('\0') {
        return Err("Skill 安装路径包含非法空字符".to_string());
    }
    let expanded = mote_core::config::expand_tilde(Path::new(raw_target));
    if !expanded.is_absolute() {
        return Err("Skill 安装路径必须为绝对路径或以 ~ 开头".to_string());
    }

    // 显式拒绝任何 `..` 路径穿越段
    for comp in expanded.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(format!(
                "拒绝包含路径穿越 (..) 的 Skill 安装路径: {}",
                raw_target
            ));
        }
    }

    let file_path = if expanded.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
        expanded
    } else {
        expanded.join("SKILL.md")
    };

    let Some(home) = dirs::home_dir() else {
        return Err("无法解析用户主目录，已阻止写入".to_string());
    };

    // 若已存在的祖先目录为符号链接，先 canonicalize 防止通过符号链接逃逸出安全根目录
    let resolved_check = resolve_with_existing_ancestor(&file_path);
    let home_resolved = fs::canonicalize(&home).unwrap_or_else(|_| home.clone());

    let allowed_roots = [
        home.join(".agents").join("skills"),
        home.join(".claude").join("skills"),
        home.join(".cursor").join("skills"),
        home.join(".codex").join("skills"),
        home.join(".gemini"),
        home_resolved.join(".agents").join("skills"),
        home_resolved.join(".claude").join("skills"),
        home_resolved.join(".cursor").join("skills"),
        home_resolved.join(".codex").join("skills"),
        home_resolved.join(".gemini"),
    ];

    let in_known_root = allowed_roots
        .iter()
        .any(|root| resolved_check.starts_with(root) || file_path.starts_with(root));

    let in_home_skills_dir = (resolved_check.starts_with(&home_resolved)
        || file_path.starts_with(&home))
        && resolved_check
            .strip_prefix(&home_resolved)
            .ok()
            .or_else(|| file_path.strip_prefix(&home).ok())
            .map(|rel| {
                rel.components().any(|c| {
                    matches!(c, Component::Normal(s) if s.to_string_lossy().eq_ignore_ascii_case("skills"))
                })
            })
            .unwrap_or(false);

    if !in_known_root && !in_home_skills_dir {
        return Err(format!(
            "为保障系统安全，Skill 仅允许安装到 Agent Skills 目录（如 ~/.agents/skills/、~/.claude/skills/、~/.cursor/skills/、~/.codex/skills/、~/.gemini/ 或主目录下的 skills/ 子目录）：{}",
            file_path.display()
        ));
    }

    Ok(file_path)
}

fn resolve_with_existing_ancestor(path: &Path) -> PathBuf {
    let mut suffix = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        if let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
        } else {
            break;
        }
        match cur.parent() {
            Some(p) => cur = p,
            None => break,
        }
    }
    let mut base = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    base
}

pub fn install_skill(target: Option<&str>) -> Result<InstallSkillResult, String> {
    let targets: Vec<PathBuf> = match target.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => vec![validate_skill_target_path(custom)?],
        None => default_skill_targets(),
    };

    let mut installed_paths = Vec::with_capacity(targets.len());
    for file_path in targets {
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建 Skill 目录失败 ({}): {}", parent.display(), e))?;
        }
        write_atomic(&file_path, EMBEDDED_SKILL_MD.as_bytes())
            .map_err(|e| format!("写入 SKILL.md 失败 ({}): {}", file_path.display(), e))?;
        installed_paths.push(file_path.to_string_lossy().to_string());
    }

    let primary = installed_paths.first().cloned().unwrap_or_default();
    let message = format!("已安装 mote SKILL.md 至 {}", primary);

    Ok(InstallSkillResult {
        installed_paths,
        installed_path: primary,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_mcp_json_contains_mote_server_and_vault_env() {
        let json = build_mcp_json(
            Some(Path::new("/usr/local/bin/mote")),
            Path::new("/tmp/mote-vault"),
        );
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["mcpServers"]["mote"]["command"], "/usr/local/bin/mote");
        assert_eq!(parsed["mcpServers"]["mote"]["args"][0], "mcp");
        assert_eq!(parsed["mcpServers"]["mote"]["args"][1], "serve");
        assert_eq!(
            parsed["mcpServers"]["mote"]["env"]["MOTE_VAULT"],
            "/tmp/mote-vault"
        );
    }

    #[test]
    fn validate_skill_target_blocks_arbitrary_paths_and_traversal() {
        assert!(validate_skill_target_path("/etc/passwd").is_err());
        assert!(validate_skill_target_path("~/.ssh").is_err());
        assert!(validate_skill_target_path("~/.agents/skills/../../.ssh").is_err());
        assert!(validate_skill_target_path("relative/skills/mote").is_err());

        let ok1 = validate_skill_target_path("~/.agents/skills/mote").unwrap();
        assert!(ok1.ends_with("SKILL.md"));
        let ok2 = validate_skill_target_path("~/.claude/skills/mote/SKILL.md").unwrap();
        assert!(ok2.ends_with("SKILL.md"));
        let ok3 = validate_skill_target_path("~/.gemini/skills/mote").unwrap();
        assert!(ok3.ends_with("SKILL.md"));
    }

    #[test]
    fn install_skill_writes_embedded_skill_to_allowed_custom_skills_dir() {
        let home = dirs::home_dir().unwrap();
        let dir = home
            .join(".agents")
            .join("skills")
            .join(format!("mote-skill-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let res = install_skill(Some(&dir.to_string_lossy())).unwrap();
        assert_eq!(res.installed_paths.len(), 1);
        let written = fs::read_to_string(&res.installed_path).unwrap();
        assert!(written.contains("name: mote"));
        let _ = fs::remove_dir_all(&dir);
    }
}
