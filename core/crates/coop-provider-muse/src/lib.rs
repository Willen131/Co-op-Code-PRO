//! @layer L2
//! @purpose Muse Code driver: MSP v1 codec and the `muse serve` session state machine
//! @invariants Depends only on L0/L1 and `coop-provider-core`; never imports a sibling provider crate or another L2 crate
//! @public-surface MuseDriver, MuseLaunchSpec, MuseSessionMachine, MuseSessionState, MuseProviderError

mod commands;
mod driver;
pub mod launch;
pub mod msp_codec;
mod notifications;
pub mod session;

pub use commands::{MUSE_MAX_IMAGE_BYTES, build_muse_turn_input, is_muse_native_image_mime};
pub use driver::MuseDriver;
pub use launch::MuseLaunchSpec;
pub use session::{MuseSessionMachine, MuseSessionState, SessionOutput};

fn malformed(reason: impl Into<String>) -> MuseProviderError {
    MuseProviderError::MalformedFrame {
        reason: reason.into(),
    }
}

/// Errors produced by the Muse Code provider driver.
#[derive(Debug, thiserror::Error)]
pub enum MuseProviderError {
    #[error("invalid Muse operation: {0}")]
    InvalidState(&'static str),
    #[error("Muse JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Muse {method} failed: {message}")]
    Remote { method: String, message: String },
    #[error("muse MSP frame is malformed: {reason}")]
    MalformedFrame { reason: String },
    #[error("muse event carries host epoch {host_epoch}, expected {expected_epoch}")]
    StaleEpoch {
        host_epoch: u64,
        expected_epoch: u64,
    },
    #[error("muse item delta carries revision {revision}, expected {expected_revision}")]
    StaleRevision {
        revision: u64,
        expected_revision: u64,
    },
}

#[cfg(test)]
mod protocol_tests;

#[cfg(test)]
mod tests {
    use super::MuseProviderError;

    #[test]
    fn stale_epoch_error_reports_both_epochs() {
        let error = MuseProviderError::StaleEpoch {
            host_epoch: 7,
            expected_epoch: 9,
        };
        assert_eq!(
            error.to_string(),
            "muse event carries host epoch 7, expected 9"
        );
        assert!(format!("{error:?}").contains("StaleEpoch"));
    }
}
