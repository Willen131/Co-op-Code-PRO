//! @layer L2
//! @purpose Claude Code raw stream-json driver, guarded CLI session and native history.
//! @invariants One driver per stream. User messages and MCP credentials travel on stdin.
//! @public-surface ClaudeDriver, ClaudeSession, ClaudeProviderError, control, history, win_args

mod blocks;
pub mod control;
mod driver;
pub mod history;
pub mod model;
pub mod multimodal;
mod session;
mod tasks;
pub use tasks::ClaudeTaskControl;
pub mod stream_json;
pub mod win_args;

pub use control::{
    CLAUDE_READ_ONLY_ALLOWED_TOOLS, CLAUDE_STEER_PRIORITY_NEXT, can_use_tool_response,
    steer_user_frame, steer_user_frame_with_attachments, user_frame, user_frame_for_request,
    user_frame_with_priority,
};
pub use driver::ClaudeDriver;
pub use history::{ClaudeHistory, ClaudeHistoryStore, claude_resume_session_at};
pub use multimodal::{
    CLAUDE_MAX_PDF_BYTES, CLAUDE_MAX_REQUEST_BYTES, build_user_content,
    build_user_content_for_request, build_user_content_with_limit, is_claude_supported_image_mime,
    is_claude_supported_pdf_mime,
};
pub use session::{ClaudeSession, launch_args};
pub use win_args::{
    MAX_WIN32_CMDLINE_UTF16_UNITS, TempArgFileGuard, prepare_windows_args,
    windows_command_line_utf16_units,
};

pub const DRIVER_KIND: &str = "claudeAgent";

#[derive(Debug, thiserror::Error)]
pub enum ClaudeProviderError {
    #[error("claude stream frame is malformed: {reason}")]
    MalformedFrame { reason: String },
    #[error("claude control request `{request}` failed: {reason}")]
    Control { request: String, reason: String },
    #[error("claude history file `{path}` is unreadable: {reason}")]
    History { path: String, reason: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Process(#[from] coop_process_guard::ProcessGuardError),
    #[error(transparent)]
    Provider(#[from] coop_provider_core::ProviderCoreError),
}

#[cfg(test)]
mod tests;
