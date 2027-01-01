use super::*;
use coop_desktop::single_instance::LaunchError;
use std::io;

#[test]
fn empty_args_and_positional_args_launch_gui_host() -> Result<(), String> {
    assert!(matches!(parse_args(&[])?, CliAction::RunHost(ref o) if o.port.is_none() && o.home_dir.is_none()));
    assert!(matches!(parse_args(&["coop-code://thread/1"])?, CliAction::RunHost(ref o) if o.positional == Some(PathBuf::from("coop-code://thread/1"))));
    assert!(matches!(parse_args(&["--open", "coop-code://open/1"])?, CliAction::RunHost(ref o) if o.open.as_deref() == Some("coop-code://open/1")));
    assert!(parse_args(&["--open", "coop-code://open/1", "dir"]).is_ok());
    Ok(())
}

#[test]
fn version_help_and_status_flags_exit_successfully() {
    assert_eq!(run_cli(&["--version"]), ExitCode::SUCCESS);
    assert_eq!(run_cli(&["--help"]), ExitCode::SUCCESS);
    assert_eq!(run_cli(&["--status"]), ExitCode::SUCCESS);
}

#[test]
fn parses_host_flags_and_rejects_invalid_port() -> Result<(), String> {
    let parsed = parse_args(&["--home-dir", "data", "--port", "4001", "--tray-start"])?;
    assert!(matches!(
        parsed,
        CliAction::RunHost(ref opts) if opts.port == Some(4001) && opts.tray_start
    ));
    assert!(parse_args(&["--port", "not-a-number"]).is_err());
    assert!(parse_args(&["--home-dir", ""]).is_err());
    assert!(parse_args(&["--unknown-flag"]).is_err());
    assert!(parse_args(&["--open"]).is_err());
    Ok(())
}

#[test]
fn status_report_exposes_baseline_parity_constants() {
    let report = build_status_report(Some("dev"));
    assert_eq!(report.titlebar_height_dip, 38);
    assert_eq!(report.macos_topbar_height_dip, 52);
    assert_eq!(report.heartbeat_interval_secs, 15);
    assert_eq!(report.heartbeat_max_misses, 3);
    assert_eq!(report.restore_budget_ms, 200);
    assert_eq!(report.keyring_service, "coop-code.dev");
    assert_eq!(report.ssh_cancel_sentinel, "ssh-password-prompt-cancelled");
}

#[test]
fn single_instance_launch_errors_distinguish_lock_vs_wake_failures() {
    let lock_err = LaunchError::LockFailed(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
    let bind_err = LaunchError::ListenerBindFailed(io::Error::new(io::ErrorKind::AddrInUse, "busy"));
    let wake_err = LaunchError::ActivationFailed(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
    assert!(lock_err.dialog_summary().contains("OS lock"));
    assert!(bind_err.dialog_summary().contains("activation pipe"));
    assert!(wake_err.dialog_summary().contains("already running"));
    assert_ne!(lock_err.dialog_summary(), wake_err.dialog_summary());
}

pub(super) struct TempHome(pub(super) PathBuf);

impl TempHome {
    pub(super) fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            coop_desktop::supervisor::generate_random_hex(6)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct QuitOnOutboundSink {
    seen: Arc<std::sync::atomic::AtomicUsize>,
    quit_at: usize,
}

impl coop_desktop::native_host::WindowActionSink for QuitOnOutboundSink {
    fn reveal_window(&self) {}
    fn close_to_tray(&self) {}
    fn set_fullscreen(&self, _fullscreen: bool) {}
    fn set_theme(&self, _dark: bool) {}
    fn notify_outbound(&self) {
        if self.seen.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1 >= self.quit_at {
            coop_desktop::native_host::request_host_quit();
        }
    }
}

#[test]
fn fatal_startup_error_releases_single_instance_lock_before_dialog_phase()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome::new("coop-main-fatal-lock");
    let opts = HostLaunchOptions {
        home_dir: Some(home.0.clone()),
        server_bin: Some(home.0.join("missing-coop-server")),
        headless_window: true,
        ..HostLaunchOptions::default()
    };
    let exit = launch_desktop_host(opts, &[]);
    assert_eq!(exit, ExitCode::FAILURE);

    let reacquired = coop_desktop::single_instance::launch(&home.0, &[], |primary, _rt| {
        assert!(primary.is_lock_held());
        ExitCode::SUCCESS
    })?;
    assert_eq!(reacquired, ExitCode::SUCCESS);
    Ok(())
}

#[test]
fn rescue_retry_releases_the_primary_and_elects_a_fresh_one()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome::new("coop-rescue-election");
    let mut attempts = 0;
    let mut dialogs = 0;
    let code = launch_with_retry(
        &home.0,
        &["--open", "coop-code://thread/retry"],
        |primary, _| {
            assert!(primary.is_lock_held());
            attempts += 1;
            if attempts < 3 {
                Err(HostFailure::Backend("startup", "failed".into()))
            } else {
                Ok(())
            }
        },
        |failure| {
            assert!(matches!(failure, HostFailure::Backend("startup", _)));
            dialogs += 1;
            let mut elected = false;
            let probe = coop_desktop::single_instance::launch(&home.0, &[], |primary, _| {
                elected = primary.is_lock_held();
                ExitCode::SUCCESS
            });
            assert!(probe.is_ok() && elected);
            true
        },
    )?;
    assert_eq!((attempts, dialogs, code), (3, 2, ExitCode::SUCCESS));
    Ok(())
}

#[test]
fn rescue_retry_forwards_if_another_primary_takes_over()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome::new("coop-rescue-takeover");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let mut stop = None;
    let mut takeover = None;
    let mut attempts = 0;
    let code = launch_with_retry(
        &home.0,
        &["--open", "coop-code://thread/takeover"],
        |_, _| {
            attempts += 1;
            Err(HostFailure::Backend("startup", "failed".into()))
        },
        |_| {
            let other = home.0.clone();
            let ready_tx = ready_tx.clone();
            assert!(takeover.is_none());
            let (stop_tx, stop_rx) = std::sync::mpsc::channel();
            stop = Some(stop_tx);
            takeover = Some(std::thread::spawn(move || {
                coop_desktop::single_instance::launch(&other, &[], |primary, _| {
                    if ready_tx.send(()).is_ok()
                        && stop_rx.recv_timeout(Duration::from_secs(10)).is_ok()
                        && primary.has_pending_activations()
                    {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                })
            }));
            ready_rx.recv_timeout(Duration::from_secs(5)).is_ok()
        },
    )?;
    stop.ok_or("no stop sender")?.send(())?;
    let forwarded = takeover.ok_or("no takeover")?.join().map_err(|_| "takeover panic")??;
    assert_eq!((attempts, code, forwarded), (1, ExitCode::SUCCESS, ExitCode::SUCCESS));
    Ok(())
}

#[test]
fn resident_host_loop_drains_startup_queue_on_first_frame_without_wakeup()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_contracts::generated::ipc_channels::{
        DESKTOP_APP_ACTIVATION_READY_CHANNEL, WEB_LINK_READY_CHANNEL,
    };
    use coop_desktop::ipc_router::DesktopHostPort as _;
    use coop_desktop::tray_window::WebViewControllerState;

    let home = TempHome::new("coop-main-first-frame");
    std::fs::create_dir_all(&home.0)?;
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen_ref = Arc::clone(&seen);

    let code = coop_desktop::single_instance::launch(&home.0, &[], |mut primary, rt| {
        let other = home.0.clone();
        let secondary = std::thread::spawn(move || {
            coop_desktop::single_instance::launch(
                &other,
                &["--open", "coop-code://thread/first-frame", "first-frame-workspace"],
                |_, _| ExitCode::FAILURE,
            )
        });
        let Ok(Ok(sec_exit)) = secondary.join() else {
            return ExitCode::FAILURE;
        };
        assert_eq!(sec_exit, ExitCode::SUCCESS);
        assert!(primary.has_pending_activations());

        let Ok(hooks) = NativePlatformWebViewHooks::create_initial(false, None, None) else {
            return ExitCode::FAILURE;
        };
        let shared_hwnd = hooks.shared_hwnd();
        let mut tray = TrayWindowController::new(
            HostPlatform::current(), 1, 1, InRamAssetStore::with_minimal_shell(), hooks,
        );
        if tray.suspend_to_tray("#/".to_owned(), Vec::new()).is_err() {
            return ExitCode::FAILURE;
        }
        let runtime_state = Arc::new(RwLock::new(DesktopRuntimeState::from_started(
            0, "127.0.0.1", 0, "local".into(), String::new(), String::new(), String::new(),
        )));
        let (outbound_tx, outbound_rx) = mpsc::channel(32);
        let window_actions = Arc::new(DesktopWindowActions::new(Arc::clone(&shared_hwnd)));
        let sink = Arc::new(QuitOnOutboundSink { seen: Arc::clone(&seen_ref), quit_at: 3 });
        let host_port = Arc::new(LiveDesktopHostPort::new(RemotePushController::default()).with_context(
            coop_desktop::host_port::HostPortContext {
                home_dir: home.0.clone(),
                keyring: DesktopKeyringStore::open_native(Some("test-first-frame")),
                runtime_state: Arc::clone(&runtime_state),
                active_hwnd: shared_hwnd,
                outbound_tx,
                window_actions: sink,
            },
        ));
        let _ = host_port.queue_startup_target("coop-code://thread/cli-first-frame");
        let _ = host_port.invoke_host(WEB_LINK_READY_CHANNEL, &serde_json::json!(true));
        let _ = host_port.invoke_host(DESKTOP_APP_ACTIVATION_READY_CHANNEL, &serde_json::json!(true));

        let sup_cfg = SupervisorConfig::localhost_default(home.0.join("absent"), home.0.clone(), 0);
        let Ok(supervisor) = BackendSupervisor::new(sup_cfg) else { return ExitCode::FAILURE };
        let ipc_router = Arc::new(DesktopIpcRouter::new(
            Arc::clone(&host_port) as Arc<dyn coop_desktop::ipc_router::DesktopHostPort>,
        ));
        let Ok(ui) = HostUi::new(false) else { return ExitCode::FAILURE };
        let loop_opts = ResidentHostLoopOptions {
            exit_after: None,
            has_gateway_assets: false,
            ui,
            runtime_state,
            ipc_router,
            host_port: Arc::clone(&host_port),
            window_actions,
            outbound_rx,
            sidecar_crash_rx: None,
        };
        let res = run_resident_host_loop(rt, &mut tray, supervisor, loop_opts, &mut primary);
        assert!(res.is_ok(), "host loop failed: {res:?}");
        assert!(!primary.has_pending_activations());
        assert!(matches!(tray.controller_state(), WebViewControllerState::Active { .. }));
        assert_eq!(tray.mark_renderer_ready().len(), 1);
        assert_eq!(host_port.queued_startup_targets_len(), 0);
        ExitCode::SUCCESS
    })?;

    assert_eq!(code, ExitCode::SUCCESS);
    assert!(seen.load(std::sync::atomic::Ordering::Acquire) >= 3);
    Ok(())
}

#[test]
fn status_and_host_share_the_cli_keyring_boundary() -> Result<(), String> {
    let home = TempHome::new("coop-status-keyring");
    let path = home.0.to_str().ok_or("invalid temp path")?;
    let CliAction::Status { app_id, home_dir } = parse_args(&["--status", "--home-dir", path])? else {
        return Err("expected status".into());
    };
    let id = effective_app_id(app_id, home_dir.as_deref());
    let report = build_status_report(id.as_deref());
    assert_eq!(report.keyring_service, format!("coop-code.{}", sandbox_app_id(&home.0)));
    assert_eq!(effective_app_id(None, None), None);
    assert_eq!(effective_app_id(Some("dev".into()), Some(&home.0)).as_deref(), Some("dev"));
    Ok(())
}
