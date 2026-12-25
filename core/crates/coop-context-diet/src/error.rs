//! @layer L2
//! @purpose Structured error types for context diet, gateway, briefing pack, receipt gate and delegation
//! @invariants Zero panics; preserves machine-readable error codes for MCP and orchestration callers
//! @public-surface ContextDietError

use coop_primitives::PrimitivesError;
use coop_vcs::VcsError;

#[derive(Debug, thiserror::Error)]
pub enum ContextDietError {
    #[error("unresolved folded reference: {reference}")]
    UnresolvedRef { reference: String },

    #[error("access denied ({code}): {message}")]
    AccessDenied { code: String, message: String },

    #[error("invalid request: {message}")]
    InvalidRequest { message: String },

    #[error("runtime mode escalation denied: {message}")]
    RuntimeModeEscalationDenied { message: String },

    #[error("interaction mode escalation denied: {message}")]
    InteractionModeEscalationDenied { message: String },

    #[error("parent thread is not active: {message}")]
    ParentNotActive { message: String },

    #[error("workspace path containment violation: {message}")]
    WorkspaceEscape { message: String },

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("vcs error: {0}")]
    Vcs(#[from] VcsError),

    #[error("primitives error: {0}")]
    Primitives(#[from] PrimitivesError),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

impl ContextDietError {
    pub fn code(&self) -> &str {
        match self {
            Self::UnresolvedRef { .. } => "unresolved_ref",
            Self::AccessDenied { code, .. } => code.as_str(),
            Self::InvalidRequest { .. } => "invalid_request",
            Self::RuntimeModeEscalationDenied { .. } => "runtime_mode_escalation_denied",
            Self::InteractionModeEscalationDenied { .. } => "interaction_mode_escalation_denied",
            Self::ParentNotActive { .. } => "parent_not_active",
            Self::WorkspaceEscape { .. } => "invalid_request",
            Self::Io(_) => "io_error",
            Self::Vcs(_) => "vcs_error",
            Self::Primitives(_) => "invalid_request",
            Self::Json(_) => "invalid_request",
        }
    }
}
