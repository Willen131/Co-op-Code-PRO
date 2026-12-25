//! @layer L1
//! @purpose Bounded pseudo-terminal sessions with shell resolution, history and flow control
//! @invariants Depends only on L0; never coupled to another L1 crate or to coop-orchestrator
//! @public-surface PtySessionPool, PtyHandle, PtyOutputWindow, OutputFlowWindow, BoundedTerminalHistory, ClosedTerminals, PtyError

mod closed;
pub mod history;
mod live_output;
pub mod session;
pub mod shell_resolver;
pub mod window;

pub use history::{
    BoundedTerminalHistory, DEFAULT_HISTORY_BYTE_LIMIT, DEFAULT_HISTORY_LINE_LIMIT,
    MAX_HISTORY_CHUNK_BYTES, VtHistorySanitizer, sanitize_vt_history_chunk,
};
pub use session::{
    ClosedTerminals, DEFAULT_CLOSED_RING_CAPACITY, DEFAULT_MAX_RETAINED_INACTIVE_SESSIONS,
    DEFAULT_OPEN_COLS, DEFAULT_OPEN_ROWS, MAX_TERMINAL_COLS, MAX_TERMINAL_ID_LEN,
    MAX_TERMINAL_ROWS, MAX_WRITE_BYTES, PtyHandle, PtySessionConfig, PtySessionPool,
    TerminalSessionKey,
};
pub use shell_resolver::{
    POWERSHELL_UTF8_SETUP, ShellCandidate, ShellPlatform, TERMINAL_ENV_BLOCKLIST,
    is_excluded_terminal_env_key, resolve_shell_candidates, resolve_shell_candidates_for_platform,
    sanitize_terminal_env,
};
pub use window::{
    BATCH_COALESCE_WINDOW, EVENT_OVERHEAD_BYTES, MAX_PENDING_BYTES, MAX_PENDING_CHUNKS,
    MAX_QUEUE_BYTES, OutputBatchQueue, OutputFlowWindow, OutputFlowWindow as PtyOutputWindow,
    QueuePushResult, QueuedOutputEvent,
};

#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("pty spawn failed: {reason}")]
    SpawnFailed { reason: String },
    #[error("terminal {thread_id}/{terminal_id} was explicitly closed")]
    ClosedTombstone { thread_id: String, terminal_id: String },
    #[error("terminal session not found: {thread_id}/{terminal_id}")]
    SessionNotFound { thread_id: String, terminal_id: String },
    #[error("terminal session already closed: {thread_id}/{terminal_id}")]
    SessionClosed { thread_id: String, terminal_id: String },
    #[error("invalid terminal id: {reason}")]
    InvalidTerminalId { reason: String },
    #[error("invalid terminal dimensions: {cols}x{rows}")]
    InvalidDimensions { cols: u16, rows: u16 },
    #[error("invalid terminal write length: {len}")]
    InvalidWrite { len: usize },
    #[error("pty resize failed: {reason}")]
    ResizeFailed { reason: String },
    #[error("pty io error: {reason}")]
    Io { reason: String },
}

#[cfg(test)]
mod tests;
