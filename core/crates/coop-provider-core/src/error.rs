//! @layer L2
//! @purpose Shared error taxonomy for provider drivers, event normalization, and replay execution
//! @invariants Zero unwrap/expect; maps every failure variant to an L0 `CoopErrorKind`
//! @public-surface ProviderCoreError, ProviderError

use coop_primitives::{CategorizedError, CoopErrorKind};

/// Errors shared across every provider driver and replay runner.
#[derive(Debug, thiserror::Error)]
pub enum ProviderCoreError {
    #[error("provider `{driver}` is unavailable")]
    Unavailable { driver: String },
    #[error("provider `{driver}` sent a malformed frame: {reason}")]
    MalformedFrame { driver: String, reason: String },
    #[error("provider `{driver}` is out of quota (HTTP {status})")]
    QuotaExhausted { driver: String, status: u16 },
    #[error("replay parse error at line {line_number}: {reason}")]
    ReplayParse { line_number: usize, reason: String },
    #[error("replay transcript did not contain any records")]
    ReplayEmpty,
    #[error("replay transcript is missing a transcript_start header")]
    ReplayMissingHeader,
    #[error("replay outbound frame mismatch at entry {index}: {reason}")]
    ReplayMismatch { index: usize, reason: String },
    #[error("replay runtime exited with status `{status}`: {reason}")]
    ReplayRuntimeExit { status: String, reason: String },
    #[error("invalid provider input: {reason}")]
    InvalidInput { reason: String },
    #[error("json codec error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Backward-compatible alias for `ProviderCoreError`.
pub type ProviderError = ProviderCoreError;

impl CategorizedError for ProviderCoreError {
    fn error_kind(&self) -> CoopErrorKind {
        match self {
            Self::Unavailable { .. } => CoopErrorKind::EnvironmentMissing,
            Self::MalformedFrame { .. }
            | Self::ReplayParse { .. }
            | Self::ReplayEmpty
            | Self::ReplayMissingHeader
            | Self::ReplayMismatch { .. }
            | Self::Json(_) => CoopErrorKind::ProtocolCorrupt,
            Self::QuotaExhausted { .. } => CoopErrorKind::Retryable,
            Self::ReplayRuntimeExit { .. } => CoopErrorKind::Internal,
            Self::InvalidInput { .. } => CoopErrorKind::Validation,
        }
    }
}
