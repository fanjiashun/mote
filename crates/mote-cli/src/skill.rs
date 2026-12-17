use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use mote_core::storage::write_atomic;

pub const EMBEDDED_SKILL_MD: &str = include_str!("../../../skill/SKILL.md");

pub fn default_skill_target() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".agents")
        .join("skills")
        .join("mote")
        .join("SKILL.md")
}

pub fn install_skill(target_dir: Option<&Path>) -> Result<PathBuf> {
    let target_file = match target_dir {
        Some(dir) => {
            if dir.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
                dir.to_path_buf()
            } else {
                dir.join("SKILL.md")
            }
        }
        None => default_skill_target(),
    };

    if let Some(parent) = target_file.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(&target_file, EMBEDDED_SKILL_MD.as_bytes())?;
    Ok(target_file)
}
