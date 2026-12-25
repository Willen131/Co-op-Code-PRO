//! @layer L2
//! @purpose Codex driver: `codex app-server` JSON-RPC routing, turn lifecycle and reverse approvals
//! @invariants Depends only on L0/L1 and `coop-provider-core`; never imports a sibling provider crate or another L2 crate
//! @public-surface CodexProviderError, CodexDriver, codex_capabilities, jsonrpc, turns, approvals

pub mod approvals;
pub mod driver;
pub mod jsonrpc;
pub mod turns;

pub use crate::approvals::{
    ApprovalDecision, ApprovalPolicyContext, ApprovalRequestMethod, ReverseApprovalOutcome,
    approval_decision_to_legacy_review, handle_reverse_request, permissions_response_from_decision,
    permits_auto_approval, to_mcp_elicitation_response, to_user_input_response,
};
pub use crate::driver::{CODEX_DISPLAY_NAME, CODEX_DRIVER_KIND, CodexDriver, codex_capabilities};
pub use crate::jsonrpc::{
    CODEX_CLIENT_INFO_NAME, CODEX_INITIALIZE_TIMEOUT, CODEX_OPT_OUT_NOTIFICATIONS, InboundFrame,
    InitializeAction, InitializeGate, InitializeState, JsonRpcError, JsonRpcId, JsonRpcRouter,
    MAX_CONSECUTIVE_STRAY_LINES, MAX_INCOMING_MESSAGE_BYTES, codex_app_server_args,
};
pub use crate::turns::{
    AdditionalContextEntry, CollaborationMode, CyberAccessProgram, PendingTurnRecord,
    PendingTurnTracker, ThreadResumeParamsInput, ThreadStartParamsInput, TurnStartParamsInput,
    build_codex_mcp_server_config, build_thread_fork_params, build_thread_read_params,
    build_thread_resume_params, build_thread_resume_params_from_input,
    build_thread_resume_params_with_mcp, build_thread_start_params, build_turn_interrupt_params,
    build_turn_start_params, build_turn_steer_params, codex_runtime_mode_defaults,
};

/// Errors produced by the Codex provider driver.
#[derive(Debug, thiserror::Error)]
pub enum CodexProviderError {
    #[error("codex app-server frame is malformed: {reason}")]
    MalformedFrame { reason: String },
    #[error("codex app-server sent unknown JSON-RPC method `{method}`")]
    UnknownMethod { method: String },
    #[error("codex rejected turn `{turn}`: {reason}")]
    TurnRejected { turn: String, reason: String },
    #[error("codex incoming frame exceeded {limit} bytes (got {actual})")]
    FrameTooLarge { limit: usize, actual: usize },
    #[error("codex exceeded {limit} consecutive non-JSON stdout lines")]
    StrayLineLimitExceeded { limit: usize },
    #[error("codex initialize timed out after {secs}s")]
    InitializeTimeout { secs: u64 },
    #[error("codex JSON-RPC error {code}: {message}")]
    RpcError {
        code: i64,
        message: String,
        data: Option<serde_json::Value>,
    },
    #[error("codex json codec error: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests;
