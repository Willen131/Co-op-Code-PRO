//! Release the single-instance listener and runtime before entering offline recovery.
use std::process::ExitCode;

pub(super) enum HostFailure {
    Backend(&'static str, String),
    Desktop(&'static str, String),
}

pub(super) fn launch_with_retry(
    home: &std::path::Path,
    args: &[&str],
    mut attempt: impl FnMut(
        &mut coop_desktop::single_instance::Primary,
        &tokio::runtime::Runtime,
    ) -> Result<(), HostFailure>,
    mut retry: impl FnMut(HostFailure) -> bool,
) -> Result<ExitCode, coop_desktop::single_instance::LaunchError> {
    loop {
        let mut failure = None;
        let code =
            coop_desktop::single_instance::launch(home, args, |mut primary, rt| {
                match attempt(&mut primary, rt) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(err) => {
                        primary.release_before_error_dialog(rt);
                        failure = Some(err);
                        ExitCode::FAILURE
                    }
                }
            })?;
        // A forwarded launch has no local attempt. Never reuse a retired primary,
        // listener, Tokio runtime or WebView apartment after a recovery window.
        if !failure.is_some_and(&mut retry) {
            return Ok(code);
        }
    }
}
