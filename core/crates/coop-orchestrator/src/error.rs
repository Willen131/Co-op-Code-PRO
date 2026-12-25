//! @layer L2
//! @purpose Categorized orchestration errors with receipt-recording semantics
//! @invariants Zero I/O; mode-ceiling refusals are never recorded as rejected receipts
//! @public-surface OrchestratorError

use coop_primitives::{CategorizedError, CoopErrorKind, RuntimeMode};

#[derive(Debug, thiserror::Error)]
pub enum OrchestratorError {
    #[error("command rejected by decider: {command_id}")]
    RejectedCommand { command_id: String },

    #[error("command {command_id} rejected: {reason}")]
    RejectedWithReason { command_id: String, reason: String },

    #[error("unknown orchestration command: {command_type}")]
    UnknownCommand { command_type: String },

    #[error("command id conflict for {command_id}: expected thread {expected_thread_id}, got {actual_thread_id}")]
    CommandIdConflict {
        command_id: String,
        expected_thread_id: String,
        actual_thread_id: String,
    },

    #[error("command {command_id} was previously rejected: {error}")]
    PreviouslyRejected { command_id: String, error: String },

    #[error("thread {thread_id} runtime mode {current_mode} exceeds ceiling {ceiling}")]
    AboveModeLimit {
        thread_id: String,
        current_mode: RuntimeMode,
        ceiling: RuntimeMode,
    },

    #[error("requested runtime mode {requested} exceeds ceiling {ceiling}")]
    RuntimeModeAboveCeiling {
        requested: RuntimeMode,
        ceiling: RuntimeMode,
    },

    #[error("read-only thread {thread_id} forbids command {command_type}")]
    ReadOnlyThreadViolation {
        thread_id: String,
        command_type: String,
    },

    #[error("thread not found: {thread_id}")]
    ThreadNotFound { thread_id: String },

    #[error("thread already exists: {thread_id}")]
    ThreadAlreadyExists { thread_id: String },

    #[error("thread already deleted: {thread_id}")]
    ThreadDeleted { thread_id: String },

    #[error("invalid orchestrator state: {message}")]
    InvalidState { message: String },

    #[error("invalid thread history cursor: {reason}")]
    InvalidCursor { reason: String },

    #[error("outbox lease fence mismatch for {effect_id}: expected {expected_owner}, got {actual_owner:?}")]
    OutboxFenceViolation {
        effect_id: String,
        expected_owner: String,
        actual_owner: Option<String>,
    },

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

impl OrchestratorError {
    /// Mode-ceiling refusals must not be persisted as rejected receipts so users
    /// can adjust mode and retry the same `command_id`.
    pub const fn should_record_rejected_receipt(&self) -> bool {
        !matches!(
            self,
            Self::AboveModeLimit { .. } | Self::RuntimeModeAboveCeiling { .. }
        )
    }
}

impl CategorizedError for OrchestratorError {
    fn error_kind(&self) -> CoopErrorKind {
        match self {
            Self::CommandIdConflict { .. } | Self::ThreadAlreadyExists { .. } => {
                CoopErrorKind::Conflict
            }
            Self::ThreadNotFound { .. } => CoopErrorKind::NotFound,
            Self::AboveModeLimit { .. }
            | Self::RuntimeModeAboveCeiling { .. }
            | Self::ReadOnlyThreadViolation { .. } => CoopErrorKind::SandboxViolation,
            Self::OutboxFenceViolation { .. } => CoopErrorKind::Conflict,
            Self::Serialization(_) => CoopErrorKind::ProtocolCorrupt,
            Self::RejectedCommand { .. }
            | Self::RejectedWithReason { .. }
            | Self::UnknownCommand { .. }
            | Self::PreviouslyRejected { .. }
            | Self::ThreadDeleted { .. }
            | Self::InvalidState { .. }
            | Self::InvalidCursor { .. } => CoopErrorKind::Validation,
        }
    }
}
