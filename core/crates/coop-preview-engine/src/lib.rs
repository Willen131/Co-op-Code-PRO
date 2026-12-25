//! @layer L3
//! @purpose Desktop browser preview engine: underlay compositor, CDP transport, tab pool, preflight and cookie import
//! @invariants Desktop-only: linked by `coop-desktop` alone and never by a `coop-server*` crate
//! @public-surface PreviewError, cdp_transport, dmabuf_scm, underlay, underlay_fallback, underlay_ime, tab_pool, preflight, operations, cookies

pub use coop_preview_protocol::cdp_transport;
pub mod cookies;
pub mod dmabuf_scm;
pub mod operations;
pub mod preflight;
pub mod tab_pool;
pub mod underlay;
pub mod underlay_fallback;
pub mod underlay_ime;

#[cfg(test)]
mod contract_tests;

/// Errors raised by the preview engine.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    #[error("underlay compositor failed: {reason}")]
    Compositor { reason: String },
    #[error("cdp method `{method}` failed: {reason}")]
    Cdp { method: String, reason: String },
    #[error("cookie import failed: {reason}")]
    Cookies { reason: String },
}

#[cfg(test)]
mod tests {
    use super::PreviewError;

    #[test]
    fn cdp_error_names_the_method() {
        let error = PreviewError::Cdp {
            method: "Page.navigate".to_owned(),
            reason: "closed".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "cdp method `Page.navigate` failed: closed"
        );
        assert!(format!("{error:?}").contains("Cdp"));
    }
}

#[cfg(test)]
mod engine_tests;
