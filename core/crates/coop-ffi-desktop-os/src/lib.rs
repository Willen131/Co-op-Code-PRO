//! @layer L1
//! @purpose Desktop-only OS capture, titlebar, recorder and WebAuthn contracts.
//! @invariants Never linked into coop-server, coop-server-runtime or coop-server-gateway.
//! @public-surface TitlebarAppearance, SnapShotCaptureContract, MediaRecorderContract, NativeWebAuthnBridgePort

#![deny(unsafe_code)]

mod capture;
#[allow(unsafe_code)]
mod native;
#[allow(unsafe_code)]
mod native_auth;
mod recorder;
mod titlebar;
mod webauthn;

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn set_app_user_model_id() -> Result<(), DesktopOsError> {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SetCurrentProcessExplicitAppUserModelID(id: *const u16) -> i32;
    }
    let id: Vec<_> = "io.coopcode.desktop\0".encode_utf16().collect();
    // SAFETY: the NUL-terminated identifier is borrowed only during this call.
    if unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) } < 0 {
        return Err(DesktopOsError::NativeFailure("SetCurrentProcessExplicitAppUserModelID"));
    }
    Ok(())
}

pub use capture::*;
pub use native::{DesktopCaptureEngine, ModifierPair, ModifierPairDetector, TitlebarSubclassGuard};
pub use native_auth::WebAuthnBridge;
pub use recorder::*;
pub use titlebar::*;
pub use webauthn::*;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DesktopOsError {
    #[error("capability unsupported on this platform: {capability}")]
    PlatformUnsupported { capability: String },
    #[error("invalid desktop argument: {0}")]
    InvalidArgument(&'static str),
    #[error("the captured window identity changed")]
    WindowChanged,
    #[error("accessibility tree exceeds the node or byte limit")]
    AccessibilityLimit,
    #[error("unrecognized desktop origin")]
    InvalidOrigin,
    #[error("permission denied")]
    PermissionDenied,
    #[error("operation cancelled")]
    Cancelled,
    #[error("operation timed out")]
    Timeout,
    #[error("recorder busy, frame not consumed")]
    Busy,
    #[error("native operation failed: {0}")]
    NativeFailure(&'static str),
}

#[cfg(test)]
mod tests;
