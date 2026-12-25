//! @layer L2
//! @purpose Error taxonomy for the ACP driver family
//! @invariants Zero unwrap/expect; maps every failure variant to L0 `CoopErrorKind`
//! @public-surface AcpProviderError

use coop_primitives::{CategorizedError, CoopErrorKind};
use coop_provider_core::ProviderCoreError;

/// Errors produced by the ACP family provider drivers.
#[derive(Debug, thiserror::Error)]
pub enum AcpProviderError {
    #[error("acp frame is malformed: {reason}")]
    MalformedFrame { reason: String },
    #[error("acp agent `{agent}` speaks unsupported protocol version {version}")]
    UnsupportedVersion { agent: String, version: u32 },
    #[error("acp subagent `{agent}` outlived its parent")]
    OutlivingSubagent { agent: String },
    #[error("acp protocol error in `{method}`: {reason}")]
    ProtocolError { method: String, reason: String },
    #[error("acp permission denied for read-only tool kind `{tool_kind}`")]
    ReadOnlyDenied { tool_kind: String },
    #[error("acp session `{session_id}` already has an active prompt")]
    ActivePromptConflict { session_id: String },
    #[error("acp config option `{config_id}` is missing for `{driver}`")]
    MissingConfigOption { driver: String, config_id: String },
    #[error("acp request `{method}` rejected: {reason}")]
    RequestRejected { method: String, reason: String },
}

impl AcpProviderError {
    pub fn into_core_error(self, driver: &str) -> ProviderCoreError {
        match self {
            Self::MalformedFrame { reason } => ProviderCoreError::MalformedFrame {
                driver: driver.to_owned(),
                reason,
            },
            Self::UnsupportedVersion { agent, version } => ProviderCoreError::MalformedFrame {
                driver: driver.to_owned(),
                reason: format!("agent `{agent}` speaks unsupported protocol version {version}"),
            },
            Self::OutlivingSubagent { agent } => ProviderCoreError::InvalidInput {
                reason: format!("acp subagent `{agent}` outlived its parent"),
            },
            Self::ProtocolError { method, reason } | Self::RequestRejected { method, reason } => {
                ProviderCoreError::MalformedFrame {
                    driver: driver.to_owned(),
                    reason: format!("{method}: {reason}"),
                }
            }
            Self::ReadOnlyDenied { tool_kind } => ProviderCoreError::InvalidInput {
                reason: format!("permission denied for read-only tool kind `{tool_kind}`"),
            },
            Self::ActivePromptConflict { session_id } => ProviderCoreError::InvalidInput {
                reason: format!("session `{session_id}` already has an active prompt"),
            },
            Self::MissingConfigOption { driver: d, config_id } => ProviderCoreError::InvalidInput {
                reason: format!("config option `{config_id}` is missing for `{d}`"),
            },
        }
    }
}

impl CategorizedError for AcpProviderError {
    fn error_kind(&self) -> CoopErrorKind {
        match self {
            Self::MalformedFrame { .. }
            | Self::UnsupportedVersion { .. }
            | Self::ProtocolError { .. } => CoopErrorKind::ProtocolCorrupt,
            Self::ReadOnlyDenied { .. }
            | Self::MissingConfigOption { .. }
            | Self::ActivePromptConflict { .. }
            | Self::RequestRejected { .. } => CoopErrorKind::Validation,
            Self::OutlivingSubagent { .. } => CoopErrorKind::Internal,
        }
    }
}
