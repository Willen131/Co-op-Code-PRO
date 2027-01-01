//! Desktop-only OS capture, titlebar, recorder, notifications and WebAuthn contracts.
//! Never linked into coop-server, coop-server-runtime or coop-server-gateway.

#![deny(unsafe_code)]

mod capture;
#[allow(unsafe_code)]
mod native;
#[allow(unsafe_code)]
mod native_auth;
mod recorder;
mod titlebar;
mod toast;
mod webauthn;

#[cfg(windows)]
const APP_ID: &str = "io.coopcode.desktop";

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn set_app_user_model_id() -> Result<(), DesktopOsError> {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SetCurrentProcessExplicitAppUserModelID(id: *const u16) -> i32;
    }
    let id: Vec<_> = APP_ID.encode_utf16().chain([0]).collect();
    // SAFETY: the NUL-terminated identifier is borrowed only during this call.
    if unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) } < 0 {
        return Err(DesktopOsError::NativeFailure("SetCurrentProcessExplicitAppUserModelID"));
    }
    Ok(())
}

pub use capture::*;
#[cfg(windows)]
pub use native::toast::ThreadToastSession;
pub use native::{DesktopCaptureEngine, ModifierPair, ModifierPairDetector, TitlebarSubclassGuard};
pub use native_auth::WebAuthnBridge;
pub use recorder::*;
pub use titlebar::*;
pub use toast::{ThreadToast, dismiss_thread_toast, show_thread_toast};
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
