//! Regression tests for native_host.
use super::*;

#[test]
fn native_hooks_mount_teardown_and_restore_under_200ms() -> Result<(), TrayWindowError> {
    let hooks = NativePlatformWebViewHooks::create_initial(false, None, Some("http://coop-code.localhost/#/"))?;
    #[cfg(windows)]
    assert!(hooks.active_hwnd_usize().is_some());
    let mut tray = TrayWindowController::new(HostPlatform::current(), 1, 1, InRamAssetStore::with_minimal_shell(), hooks);
    let _ = tray.suspend_to_tray(String::from("#/threads/1"), Vec::new())?;
    #[cfg(windows)]
    assert!(tray.hooks().active_hwnd_usize().is_none());
    request_tray_restore();
    assert_eq!(tray.hooks_mut().pump_events(), PlatformPumpSignal::RestoreFromTray);
    let restored = tray.restore_from_tray(ActivationTrigger::TrayClick)?;
    assert!(restored.within_200ms_budget);
    #[cfg(windows)]
    assert!(tray.hooks().active_hwnd_usize().is_some());
    tray.suspend_to_tray(String::from("#/"), Vec::new())?;
    request_host_quit();
    request_tray_restore();
    assert_eq!(tray.hooks_mut().pump_events(), PlatformPumpSignal::Quit);
    Ok(())
}
