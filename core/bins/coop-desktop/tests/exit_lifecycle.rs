//! Desktop teardown starts on the synchronous UI thread.
use std::{error::Error, path::PathBuf, process::ExitCode, sync::Arc, time::{Duration, Instant}};

use coop_desktop::{
    boot_paths::DesktopRuntimeState,
    supervisor::{BackendSupervisor, SupervisorConfig, generate_random_hex},
    shutdown::ShutdownCoordinator,
    sidecar_host::LiveCefSidecarBackend,
    single_instance,
    supervisor_loop::{HostSupervisorEvent, SupervisorHandle, spawn_supervisor_monitor},
};
use coop_extension_mgr::BrowserEngineBackend;
use parking_lot::RwLock;
use tokio::runtime::{Builder, Runtime};

struct Home(PathBuf);

impl Home {
    fn new() -> std::io::Result<Self> {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("desktop-exit-{}", generate_random_hex(8)));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn monitor(&self, rt: &Runtime) -> Result<(tokio::sync::mpsc::Receiver<HostSupervisorEvent>, SupervisorHandle), Box<dyn Error>> {
        let cfg = SupervisorConfig::localhost_default(self.0.join("absent"), self.0.clone(), 0);
        let state = DesktopRuntimeState::from_started(
            0, "127.0.0.1", 0, "local".into(), String::new(), String::new(), String::new(),
        );
        let monitor = spawn_supervisor_monitor(
            rt, BackendSupervisor::new(cfg)?, Arc::new(RwLock::new(state)),
            false, Some(Duration::from_secs(60)), None,
        );
        Ok(monitor)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn shutdown_outside_reactor() -> Result<(), Box<dyn Error>> {
    let home = Home::new()?;
    let rt = Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let (events, handle) = home.monitor(&rt)?;
    assert!(home.0.join("userdata/desktop-host-scope").is_file());
    assert!(tokio::runtime::Handle::try_current().is_err());
    handle.shutdown_blocking(&rt)?;
    assert!(events.is_closed());
    Ok(())
}

#[test]
fn stop_preempts_restart_backoff() -> Result<(), Box<dyn Error>> {
    let home = Home::new()?;
    let rt = Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let (mut events, handle) = home.monitor(&rt)?;
    let event = rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), events.recv()).await })?;
    assert!(matches!(event, Some(HostSupervisorEvent::BackendRestartScheduled(delay)) if delay >= Duration::from_millis(500)));
    let start = Instant::now();
    handle.shutdown_blocking(&rt)?;
    assert!(start.elapsed() < Duration::from_millis(500));
    assert!(events.is_closed());
    assert!(!home.0.join("userdata/server-owner.sqlite").exists());
    Ok(())
}

#[test]
fn stop_is_idempotent_and_primary_outlives_listener() -> Result<(), Box<dyn Error>> {
    let stop = ShutdownCoordinator::default();
    assert!(stop.request_stop());
    assert!(!stop.request_stop());
    let home = Home::new()?;
    let exit = single_instance::launch(&home.0, &[], |mut primary, rt| {
        let notified = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), stop.stopped()).await
        });
        assert!(notified.is_ok());
        primary.begin_shutdown();
        primary.begin_shutdown();
        drop(primary);
        let other = home.0.clone();
        let secondary = std::thread::spawn(move || {
            single_instance::launch(&other, &[], |_, _| ExitCode::SUCCESS)
        });
        assert!(matches!(secondary.join(), Ok(Err(_))));
        ExitCode::SUCCESS
    })?;
    assert_eq!(exit, ExitCode::SUCCESS);
    let next = single_instance::launch(&home.0, &[], |_, _| ExitCode::SUCCESS)?;
    assert_eq!(next, ExitCode::SUCCESS);
    Ok(())
}

#[test]
fn sidecar_exit_is_reaped_and_old_notices_are_invalidated() -> Result<(), Box<dyn Error>> {
    let home = Home::new()?;
    let name = if cfg!(windows) { "coop-cef-sidecar.exe" } else { "coop-cef-sidecar" };
    // libtest rejects the CEF flag and exits, so the fixture needs no external engine.
    std::fs::hard_link(std::env::current_exe()?, home.0.join(name))?;
    let rt = Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let unsigned_backend = LiveCefSidecarBackend::new(
        home.0.join("extensions"), Some(home.0.clone()), None, Some(rt.handle().clone()),
        Arc::new(Vec::new),
    );
    assert!(unsigned_backend.start().is_err());
    let backend = LiveCefSidecarBackend::new(
        home.0.join("extensions"), None, Some(tx), Some(rt.handle().clone()),
        Arc::new(Vec::new),
    )
    .with_test_binary(home.0.join(name));
    backend.start()?;
    let notice = rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), rx.recv()).await })?
        .ok_or("missing sidecar exit")?;
    assert!(notice.exit_code.is_some());
    assert!(backend.is_current(notice.generation));
    backend.start()?;
    assert!(!backend.is_current(notice.generation));
    backend.teardown()?;
    assert!(backend.active_pid().is_none());
    assert!(backend.start().is_err());
    Ok(())
}
