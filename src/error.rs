//! Error types for kaal.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum KaalError {
    #[error("not inside a git repository (or git is not installed): {0}")]
    NotARepo(String),

    #[error("git command failed: {cmd}\n{stderr}")]
    Git { cmd: String, stderr: String },

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("watcher error: {0}")]
    Notify(#[from] notify::Error),

    #[error("snapshot not found: {0}")]
    SnapshotNotFound(String),

    #[error("{0}")]
    Msg(String),
}

pub type Result<T> = std::result::Result<T, KaalError>;
