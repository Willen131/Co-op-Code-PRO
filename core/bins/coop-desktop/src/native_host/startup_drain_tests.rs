use super::*;
use crate::tray_window::WebViewControllerState;
use std::process::ExitCode;

struct TempHome(PathBuf);
impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn first_frame_activation_drain_routes_queued_startup_targets_without_os_wakeup()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome(std::env::temp_dir().join(format!(
        "coop-first-frame-{}-{}",
        std::process::id(),
        crate::supervisor::generate_random_hex(6)
    )));
    let hooks = NativePlatformWebViewHooks::create_initial(false, None, None)?;
    let mut tray = TrayWindowController::new(
        HostPlatform::current(),
        1,
        1,
        InRamAssetStore::with_minimal_shell(),
        hooks,
    );
    tray.suspend_to_tray("#/".to_owned(), Vec::new())?;
    let host_port = LiveDesktopHostPort::default();
    host_port.queue_startup_target("coop-code://thread/cli-boot")?;

    let code = crate::single_instance::launch(&home.0, &[], |mut primary, _rt| {
        let other = home.0.clone();
        let secondary = std::thread::spawn(move || {
            crate::single_instance::launch(
                &other,
                &["--open", "coop-code://thread/sec-boot", "sec-workspace"],
                |_, _| ExitCode::FAILURE,
            )
        });
        let Ok(Ok(sec_exit)) = secondary.join() else {
            return ExitCode::FAILURE;
        };
        assert_eq!(sec_exit, ExitCode::SUCCESS);
        assert!(primary.has_pending_activations());

        drain_host_frame_activations(&mut primary, &mut tray, &host_port);
        assert!(!primary.has_pending_activations());
        ExitCode::SUCCESS
    })?;
    assert_eq!(code, ExitCode::SUCCESS);
    assert!(matches!(
        tray.controller_state(),
        WebViewControllerState::Active { .. }
    ));
    assert_eq!(tray.mark_renderer_ready().len(), 1);
    assert_eq!(host_port.queued_startup_targets_len(), 3);
    Ok(())
}
