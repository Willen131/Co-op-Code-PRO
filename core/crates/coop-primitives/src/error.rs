//! @layer L0
//! @purpose Shared error taxonomy, categorization trait, and L0 primitive validation errors
//! @invariants Zero I/O and zero workspace dependencies; error kinds stay transport-agnostic
//! @public-surface CoopErrorKind, CategorizedError, PrimitivesError

use std::fmt;

use serde::{Deserialize, Serialize};

/// Coarse operational classification used by orchestrator retries, auth, and sandbox guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoopErrorKind {
    Retryable,
    AuthExpired,
    SandboxViolation,
    ProtocolCorrupt,
    EnvironmentMissing,
    Validation,
    Conflict,
    NotFound,
    Internal,
}

impl CoopErrorKind {
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Retryable)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Retryable => "retryable",
            Self::AuthExpired => "auth_expired",
            Self::SandboxViolation => "sandbox_violation",
            Self::ProtocolCorrupt => "protocol_corrupt",
            Self::EnvironmentMissing => "environment_missing",
            Self::Validation => "validation",
            Self::Conflict => "conflict",
            Self::NotFound => "not_found",
            Self::Internal => "internal",
        }
    }
}

impl fmt::Display for CoopErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Trait implemented by domain errors so higher layers can branch without downcasting.
pub trait CategorizedError: std::error::Error {
    fn error_kind(&self) -> CoopErrorKind;

    fn is_retryable(&self) -> bool {
        self.error_kind().is_retryable()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrimitivesError {
    #[error("identifier cannot be blank for {kind}")]
    BlankId { kind: &'static str },
    #[error("invalid identifier: {value}")]
    InvalidId { value: String },
    #[error("rpc client id must be non-negative: {value}")]
    NegativeRpcClientId { value: i64 },
    #[error("path cannot be empty")]
    EmptyPath,
    #[error("path contains NUL byte")]
    PathContainsNul,
    #[error("path escapes workspace root: {path}")]
    PathTraversal { path: String },
    #[error("workspace relative path must not be absolute or drive-prefixed: {path}")]
    AbsoluteWorkspacePath { path: String },
    #[error("path segment has trailing Windows dot or space: {segment}")]
    InvalidWindowsTrailingSegment { segment: String },
    #[error("path segment uses reserved Windows device name: {segment}")]
    ReservedWindowsDeviceName { segment: String },
}

impl CategorizedError for PrimitivesError {
    fn error_kind(&self) -> CoopErrorKind {
        match self {
            Self::PathTraversal { .. } | Self::AbsoluteWorkspacePath { .. } => {
                CoopErrorKind::SandboxViolation
            }
            Self::BlankId { .. }
            | Self::InvalidId { .. }
            | Self::NegativeRpcClientId { .. }
            | Self::EmptyPath
            | Self::PathContainsNul
            | Self::InvalidWindowsTrailingSegment { .. }
            | Self::ReservedWindowsDeviceName { .. } => CoopErrorKind::Validation,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CategorizedError, CoopErrorKind, PrimitivesError};

    #[test]
    fn error_kind_classification_and_wire_serialization() -> Result<(), serde_json::Error> {
        let all_kinds = [
            (CoopErrorKind::Retryable, "\"retryable\"", true),
            (CoopErrorKind::AuthExpired, "\"auth_expired\"", false),
            (CoopErrorKind::SandboxViolation, "\"sandbox_violation\"", false),
            (CoopErrorKind::ProtocolCorrupt, "\"protocol_corrupt\"", false),
            (CoopErrorKind::EnvironmentMissing, "\"environment_missing\"", false),
            (CoopErrorKind::Validation, "\"validation\"", false),
            (CoopErrorKind::Conflict, "\"conflict\"", false),
            (CoopErrorKind::NotFound, "\"not_found\"", false),
            (CoopErrorKind::Internal, "\"internal\"", false),
        ];
        for (kind, expected_json, expected_retryable) in all_kinds {
            assert_eq!(kind.is_retryable(), expected_retryable);
            let encoded = serde_json::to_string(&kind)?;
            assert_eq!(encoded, expected_json);
            let decoded: CoopErrorKind = serde_json::from_str(&encoded)?;
            assert_eq!(decoded, kind);
        }
        Ok(())
    }

    #[test]
    fn primitives_error_maps_to_expected_error_kind() {
        let blank = PrimitivesError::BlankId { kind: "ThreadId" };
        assert_eq!(blank.error_kind(), CoopErrorKind::Validation);
        assert!(!blank.is_retryable());
        assert_eq!(blank.to_string(), "identifier cannot be blank for ThreadId");

        let traversal = PrimitivesError::PathTraversal { path: String::from("../secret") };
        assert_eq!(traversal.error_kind(), CoopErrorKind::SandboxViolation);

        let abs = PrimitivesError::AbsoluteWorkspacePath { path: String::from("/etc/passwd") };
        assert_eq!(abs.error_kind(), CoopErrorKind::SandboxViolation);
    }
}
