use crate::native_host::PUMP_WAKE;
use super::*;
use crate::tray_window::{HostPlatform, InRamAssetStore, WebViewControllerState};

#[test]
fn secondary_exits_zero_after_restoring_and_recording_arguments()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("coop-instance-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let hooks = NativePlatformWebViewHooks::create_initial(false, None, None)?;
    let mut tray = TrayWindowController::new(
        HostPlatform::current(),
        1,
        1,
        InRamAssetStore::with_minimal_shell(),
        hooks,
    );
    tray.suspend_to_tray("#/".to_owned(), Vec::new())?;
    let args = ["--open", "coop-code://thread/42", "relative folder"];
    let code = launch(&home, &[], |mut primary, runtime| {
        primary.mark_ready();
        let other_home = home.join(".");
        let secondary = std::thread::spawn(move || {
            let start = Instant::now();
            let outcome = launch(&other_home, &args, |_, _| ExitCode::FAILURE);
            (outcome, start.elapsed())
        });
        let woke = runtime.block_on(async {
            timeout(BUDGET, async {
                while !primary.has_pending_activations() {
                    PUMP_WAKE.notified().await;
                }
            })
            .await
        });
        assert!(woke.is_ok());
        primary.activate_pending(&mut tray);
        let Ok((Ok(exit), elapsed)) = secondary.join() else {
            return ExitCode::FAILURE;
        };
        assert!(elapsed < BUDGET, "secondary elapsed {elapsed:?}");
        assert_eq!(exit, ExitCode::SUCCESS);
        exit
    })?;
    assert_eq!(code, ExitCode::SUCCESS);
    assert!(matches!(
        tray.controller_state(),
        WebViewControllerState::Active { .. }
    ));
    let recorded = tray.mark_renderer_ready();
    assert_eq!(recorded.len(), 1);
    let payload: Activation = serde_json::from_str(&recorded[0])?;
    assert_eq!(payload.args, args);
    assert_eq!(payload.cwd, std::env::current_dir()?);
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn custom_home_dirs_elect_independently_without_collision() -> Result<(), Box<dyn std::error::Error>> {
    let home_a = std::env::temp_dir().join(format!("coop-iso-a-{}", std::process::id()));
    let home_b = std::env::temp_dir().join(format!("coop-iso-b-{}", std::process::id()));
    std::fs::create_dir_all(&home_a)?;
    std::fs::create_dir_all(&home_b)?;
    let (guard_a, addr_a) = platform::elect(&home_a.canonicalize()?)?;
    let (guard_b, addr_b) = platform::elect(&home_b.canonicalize()?)?;
    assert!(guard_a.is_some());
    assert!(guard_b.is_some());
    assert_ne!(addr_a, addr_b);
    drop(guard_a);
    drop(guard_b);
    let _ = std::fs::remove_dir_all(&home_a);
    let _ = std::fs::remove_dir_all(&home_b);
    Ok(())
}

#[test]
fn concurrent_5_secondaries_during_blocked_startup_exit_under_200ms_and_route_targets()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("coop-storm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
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

    let exit = launch(&home, &[], |mut primary, _rt| {
        // Primary remains in PHASE_STARTING (UI loop has not started yet).
        let barrier = Arc::new(std::sync::Barrier::new(6));
        let mut handles = Vec::with_capacity(5);
        for idx in 0..5usize {
            let b = Arc::clone(&barrier);
            let h = home.clone();
            handles.push(std::thread::spawn(move || {
                let owned_args: Vec<String> = match idx {
                    0 => vec!["--open".into(), "coop-code://thread/storm-0".into()],
                    1 => vec!["storm-workspace-1".into()],
                    2 => Vec::new(),
                    3 => vec!["--open".into(), "coop-code://thread/storm-3".into()],
                    _ => vec!["storm-workspace-4".into()],
                };
                let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
                b.wait();
                let t0 = Instant::now();
                let res = launch(&h, &arg_refs, |_, _| ExitCode::FAILURE);
                (res, t0.elapsed())
            }));
        }
        barrier.wait();
        for handle in handles {
            let Ok((Ok(code), elapsed)) = handle.join() else {
                return ExitCode::FAILURE;
            };
            assert_eq!(code, ExitCode::SUCCESS);
            assert!(
                elapsed < Duration::from_millis(200),
                "secondary blocked during startup for {elapsed:?}"
            );
        }
        assert_eq!(primary.startup_activation_count(), 5);
        // Transition to Ready and drain all 5 startup activations.
        primary.activate_pending_with_host(&mut tray, Some(&host_port));
        ExitCode::SUCCESS
    })?;

    assert_eq!(exit, ExitCode::SUCCESS);
    assert!(matches!(
        tray.controller_state(),
        WebViewControllerState::Active { .. }
    ));
    let recorded = tray.mark_renderer_ready();
    assert_eq!(recorded.len(), 5);
    assert_eq!(host_port.queued_startup_targets_len(), 4);
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn secondary_seamlessly_takes_over_when_primary_is_shutting_down()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("coop-takeover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let became_new_primary = Arc::new( std::sync::atomic::AtomicBool::new(false) );
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);

    let home_sec = home.clone();
    let elected_flag = Arc::clone(&became_new_primary);
    let secondary = std::thread::spawn(move || {
        let _ = ready_rx.recv();
        launch(&home_sec, &[], |_new_primary, _rt| {
            elected_flag.store(true, Ordering::Release);
            ExitCode::SUCCESS
        })
    });

    let first_exit = launch(&home, &[], |mut primary, _rt| {
        primary.begin_shutdown();
        let _ = ready_tx.send(());
        // sleep-ok: exercises OS mutex 50ms retry backoff while primary shuts down
        std::thread::sleep(Duration::from_millis(120));
        ExitCode::SUCCESS
    })?;
    assert_eq!(first_exit, ExitCode::SUCCESS);

    let second_exit = secondary.join().map_err(|_| "secondary thread panicked")??;
    assert_eq!(second_exit, ExitCode::SUCCESS);
    assert!(
        became_new_primary.load(Ordering::Acquire),
        "secondary must take over as new primary once shutting-down primary releases lock"
    );
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

struct TempHome(PathBuf);

impl TempHome {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            crate::supervisor::generate_random_hex(6)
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

#[test]
fn backoff_progression_doubles_and_caps_at_200ms() {
    let b1 = next_backoff(BACKOFF_INITIAL);
    let b2 = next_backoff(b1);
    let b3 = next_backoff(b2);
    let b4 = next_backoff(b3);
    assert_eq!(BACKOFF_INITIAL, Duration::from_millis(25));
    assert_eq!(b1, Duration::from_millis(50));
    assert_eq!(b2, Duration::from_millis(100));
    assert_eq!(b3, Duration::from_millis(200));
    assert_eq!(b4, Duration::from_millis(200));
}

#[test]
fn release_before_error_dialog_frees_pipe_and_os_mutex_while_dialog_blocks()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome::new("coop-release-dialog");
    let new_primary_won = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let won_flag = Arc::clone(&new_primary_won);

    let first_exit = launch(&home.0, &[], |mut primary, rt| {
        assert!(primary.is_lock_held());
        primary.release_before_error_dialog(rt);
        primary.release_before_error_dialog(rt);
        assert!(!primary.is_lock_held());

        // Simulate a blocking modal MessageBoxW kept open on the first primary thread:
        // a newly launched instance must immediately win the OS mutex AND bind the pipe.
        let retry_home = home.0.clone();
        let flag = Arc::clone(&won_flag);
        let replacement = std::thread::spawn(move || {
            launch(&retry_home, &[], |new_primary, _new_rt| {
                assert!(new_primary.is_lock_held());
                flag.store(true, Ordering::Release);
                let third_home = retry_home.clone();
                let third = std::thread::spawn(move || {
                    launch(
                        &third_home,
                        &["--open", "coop-code://thread/after-dialog"],
                        |_, _| ExitCode::FAILURE,
                    )
                });
                match third.join() {
                    Ok(Ok(code)) if code == ExitCode::SUCCESS && new_primary.has_pending_activations() => {
                        ExitCode::SUCCESS
                    }
                    _ => ExitCode::FAILURE,
                }
            })
        });
        assert!(matches!(replacement.join(), Ok(Ok(code)) if code == ExitCode::SUCCESS));
        ExitCode::FAILURE
    })?;

    assert_eq!(first_exit, ExitCode::FAILURE);
    assert!(new_primary_won.load(Ordering::Acquire));
    Ok(())
}

#[test]
fn wake_default_retries_with_bounded_backoff_while_primary_binds_pipe()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome::new("coop-wake-bind-race");
    std::fs::create_dir_all(&home.0)?;
    let canon = home.0.canonicalize()?;
    let (guard, address) = platform::elect(&canon)?;
    let guard = guard.ok_or("expected initial primary mutex ownership")?;

    let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
    let wake_home = canon.clone();
    let waker = std::thread::spawn(move || {
        let _ = started_tx.send(());
        wake_default_with_budget(&wake_home, Duration::from_secs(2))
    });

    let _ = started_rx.recv();
    // sleep-ok: exercises OS mutex >50ms bind-race retry before listener binds
    std::thread::sleep(Duration::from_millis(85));
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let (tx, _pending) = mpsc::channel(8);
    let listener = {
        let _entered = rt.enter();
        platform::Listener::bind(address)?
    };
    let shutdown = Arc::new(ShutdownCoordinator::default());
    let shared = Arc::new(PrimaryShared {
        phase: AtomicU8::new(PHASE_STARTING),
        startup_queue: Mutex::new(VecDeque::new()),
        activation_count: AtomicU64::new(0),
        shutdown: Arc::clone(&shutdown),
    });
    let handle = rt.spawn(listen(listener, tx, Arc::clone(&shared)));

    let outcome = waker.join().map_err(|_| "wake thread panicked")?;
    assert_eq!(outcome, Some(ExitCode::SUCCESS));
    assert_eq!(shared.startup_queue.lock().len(), 1);

    shared.phase.store(PHASE_SHUTTING_DOWN, Ordering::Release);
    shutdown.request_stop();
    let _ = rt.block_on(handle);
    drop(guard);
    rt.shutdown_timeout(Duration::from_secs(1));
    Ok(())
}

#[test]
fn wake_default_exits_early_as_none_when_mutex_releases_during_backoff()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome::new("coop-wake-release");
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let wake_home = home.0.clone();
    let waker = std::thread::spawn(move || {
        let _ = ready_rx.recv();
        let t0 = Instant::now();
        let res = wake_default_with_budget(&wake_home, Duration::from_secs(3));
        (res, t0.elapsed())
    });

    let exit = launch(&home.0, &[], |mut primary, _rt| {
        primary.begin_shutdown();
        let _ = ready_tx.send(());
        // sleep-ok: exercises OS mutex release mid-backoff before wake budget expires
        std::thread::sleep(Duration::from_millis(60));
        ExitCode::SUCCESS
    })?;
    assert_eq!(exit, ExitCode::SUCCESS);

    let (outcome, elapsed) = waker.join().map_err(|_| "wake thread panicked")?;
    assert_eq!(outcome, None, "must exit early as None once mutex becomes free");
    assert!(elapsed < Duration::from_secs(2), "waited too long before early exit: {elapsed:?}");
    Ok(())
}

#[test]
fn wake_default_returns_failure_when_primary_holds_lock_past_budget()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome::new("coop-wake-stuck");
    std::fs::create_dir_all(&home.0)?;
    let canon = home.0.canonicalize()?;
    let (guard, _address) = platform::elect(&canon)?;
    let guard = guard.ok_or("expected mutex ownership")?;

    let wake_home = canon.clone();
    let waker = std::thread::spawn(move || {
        let t0 = Instant::now();
        let res = wake_default_with_budget(&wake_home, Duration::from_millis(120));
        (res, t0.elapsed())
    });
    let (outcome, elapsed) = waker.join().map_err(|_| "wake thread panicked")?;
    assert_eq!(outcome, Some(ExitCode::FAILURE));
    assert!(elapsed >= Duration::from_millis(100), "returned before bounded backoff elapsed: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "exceeded bounded budget: {elapsed:?}");

    drop(guard);
    assert_eq!(wake_default_with_budget(&canon, Duration::from_millis(120)), None);
    Ok(())
}

#[test]
fn starting_reply_reports_primary_pid_and_older_replies_still_decode() -> serde_json::Result<()> {
    let reply: Reply = serde_json::from_str(&serde_json::to_string(&Reply::new("starting", 0))?)?;
    assert_eq!(reply.pid, std::process::id());
    assert_eq!(reply.status, "starting");
    let legacy: Reply = serde_json::from_str(r#"{"status":"starting","elapsed_ms":0}"#)?;
    assert_eq!(legacy.pid, 0);
    Ok(())
}

#[test]
fn startup_close_hides_prior_activation_but_preserves_its_target()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("coop-closed-startup-{}", std::process::id()));
    let hooks = NativePlatformWebViewHooks::create_initial(false, None, None)?;
    let mut tray = TrayWindowController::new(
        HostPlatform::current(), 1, 1, InRamAssetStore::with_minimal_shell(), hooks,
    );
    tray.suspend_to_tray("#/".to_owned(), Vec::new())?;
    let port = LiveDesktopHostPort::default();
    let code = launch(&home, &[], |mut primary, _| {
        let other = home.clone();
        let second = std::thread::spawn(move || {
            launch(&other, &["--open", "coop-code://thread/hidden"], |_, _| ExitCode::FAILURE)
        });
        let Ok(Ok(exit)) = second.join() else { return ExitCode::FAILURE };
        assert_eq!(exit, ExitCode::SUCCESS);
        assert_eq!(primary.startup_activation_count(), 1);
        primary.hide_through_activation(primary.startup_activation_count());
        assert!(primary.has_pending_activations());
        primary.activate_pending_with_host(&mut tray, Some(&port));
        assert!(!primary.has_pending_activations());
        ExitCode::SUCCESS
    })?;
    assert_eq!(code, ExitCode::SUCCESS);
    assert_eq!(port.queued_startup_targets_len(), 1);
    assert!(matches!(tray.controller_state(), WebViewControllerState::DestroyedInTray));
    tray.restore_from_tray(ActivationTrigger::TrayClick)?;
    assert_eq!(tray.mark_renderer_ready().len(), 1);
    std::fs::remove_dir_all(&home)?;
    Ok(())
}
