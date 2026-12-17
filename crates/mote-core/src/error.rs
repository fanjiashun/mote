use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, MoteError>;

#[derive(Debug, Error)]
pub enum MoteError {
    #[error("note not found: {0}")]
    NoteNotFound(String),

    #[error("note not found in trash: {0}")]
    TrashNotFound(String),

    #[error("invalid note id: {0}")]
    InvalidId(String),

    #[error("version conflict for note {id}: expected v{expected}, actual v{actual} (conflict copy saved to {conflict_path})")]
    VersionConflict {
        id: String,
        expected: u64,
        actual: u64,
        conflict_path: PathBuf,
    },

    #[error("topics are locked by user for note {0}; pass force=true only for explicit user action")]
    TopicsLocked(String),

    #[error("frontmatter parse error: {0}")]
    Frontmatter(String),

    #[error("config error: {0}")]
    Config(String),

    #[error("llm error: {0}")]
    Llm(String),

    #[error("watcher error: {0}")]
    Watcher(String),

    #[error("base64 decode error: {0}")]
    Base64(String),

    #[error("operation cancelled: {0}")]
    Cancelled(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sqlite error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("toml decode error: {0}")]
    TomlDe(#[from] toml::de::Error),

    #[error("toml encode error: {0}")]
    TomlSer(#[from] toml::ser::Error),
}
