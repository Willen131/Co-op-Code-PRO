use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum VcsError {
    #[error("checkpoint capture failed: {reason}")]
    CheckpointFailed { reason: String },
    #[error("not a git repository: {path}")]
    NotAGitRepository { path: PathBuf },
    #[error("git ref not found: {ref_name}")]
    RefNotFound { ref_name: String },
    #[error("git command `{command}` failed (exit {code:?}): {stderr}")]
    GitCommandFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
    #[error("git command `{command}` timed out after {timeout_ms}ms")]
    GitTimeout { command: String, timeout_ms: u64 },
    #[error("invalid path `{path}`: {reason}")]
    InvalidPath { path: String, reason: String },
    #[error("dirty sync failed: {reason}")]
    DirtySyncFailed { reason: String },
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid utf-8 in git output: {context}")]
    InvalidUtf8 { context: String },
    #[error("invalid or inconsistent git diff --raw --numstat -z output")]
    InvalidCheckpointDiff,
    #[error("output exceeded max limit of {max_bytes} bytes for `{command}`")]
    OutputLimitExceeded { command: String, max_bytes: usize },
}

impl VcsError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
