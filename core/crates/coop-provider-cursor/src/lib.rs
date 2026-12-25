//! @layer L2
//! @purpose Cursor driver: native agent stream and session codec, `state.vscdb` OAuth credentials and usage lookup
//! @invariants Depends only on L0/L1 and `coop-provider-core`; never imports a sibling provider crate or another L2 crate
//! @public-surface CursorDriver, CursorCommand, CursorProviderError, CursorClient, CursorCredentials, CursorOAuth

pub mod cli;
pub mod credentials;
pub mod protocol;
pub mod vscdb_oauth;

pub use cli::{CURSOR_COMPACT_COMMAND, is_compact_command, translate_compact_command};
pub use credentials::{CursorClient, CursorCredentials, CursorJsonCredentialStore};
pub use protocol::{CursorCommand, CursorDriver};
pub use vscdb_oauth::{CursorOAuth, CursorTokens, JwtClaims, decode_jwt, resolve_state_vscdb_path};

#[cfg(test)]
mod integration;

/// Errors produced by the Cursor provider driver.
#[derive(Debug, thiserror::Error)]
pub enum CursorProviderError {
    #[error("cursor agent stream frame is malformed: {reason}")]
    MalformedFrame { reason: String },
    #[error("cursor credentials from `{origin}` are unusable: {reason}")]
    Credentials { origin: String, reason: String },
    #[error("cursor usage request failed with HTTP {status}")]
    Usage { status: u16 },
    #[error("cursor state database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("cursor state database task failed")]
    DatabaseTask(#[from] tokio::task::JoinError),
    #[error("cursor HTTP request failed")]
    Http,
    #[error("invalid cursor response: {0}")]
    InvalidResponse(&'static str),
    #[error("cursor sign-in changed during token refresh")]
    ConcurrentChange,
}

fn credentials_error(origin: &str, reason: &str) -> CursorProviderError {
    CursorProviderError::Credentials {
        origin: origin.into(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::CursorProviderError;

    #[test]
    fn credentials_error_names_the_origin() {
        let error = CursorProviderError::Credentials {
            origin: "state.vscdb".to_owned(),
            reason: "expired".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "cursor credentials from `state.vscdb` are unusable: expired"
        );
        assert!(format!("{error:?}").contains("Credentials"));
    }
}
