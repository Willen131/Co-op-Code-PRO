#![cfg_attr(not(test), windows_subsystem = "windows")]
//! Native Win32 GUI desktop host entrypoint: exe-relative discovery, stdin server bootstrap, WebView2 IPC & zero-wakeup tray loop
//! Windows GUI subsystem (0x0002); empty args -> RunHost

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use coop_desktop::boot_paths::{
    DesktopRuntimeState, ResolvedBundlePaths, default_home_dir, exchange_desktop_bearer_token,
    sandbox_app_id,
};
use coop_desktop::cli_tools::{build_status_report, run_list_wsl, run_preflight, run_push_remote};
use coop_desktop::diagnostics::{
    attach_parent_console_for_cli, flush_logs, init_logging, install_panic_hook,
    report_fatal_error, sanitize_webview2_env, should_show_dialogs,
};
use coop_desktop::ipc_router::DesktopIpcRouter;
use coop_desktop::keyring_store::DesktopKeyringStore;
use coop_desktop::legacy_home::{HomeEnvSnapshot, prepare_startup_home};
use coop_desktop::legacy_leveldb::extract_legacy_ui_local_storage;
use coop_desktop::legacy_os_crypt::import_legacy_connection_catalog;
use coop_desktop::native_host::{
    DesktopWindowActions, HostUi, LiveDesktopHostPort, NativePlatformWebViewHooks,
    ResidentHostLoopOptions, run_resident_host_loop,
};
use coop_desktop::remote_push::RemotePushController;
use coop_desktop::sidecar_host::build_live_hot_swap_controller;
use coop_desktop::supervisor::{BackendSupervisor, STARTUP_IDLE_TIMEOUT, SupervisorConfig};
use coop_desktop::tray_window::{
    BootSnapshot, HostPlatform, InRamAssetStore, TrayWindowController, WebViewLifecycleHooks,
};
use coop_desktop::window_bounds::resolve_initial_window_bounds;
use parking_lot::RwLock;
use tokio::sync::mpsc;

#[cfg(windows)]
mod rescue;

const USAGE: &str = "usage: coop-desktop [--version | -h | --help | --status | --check-preflight | --list-wsl | [--home-dir <dir>] [--server-bin <path>] [--port <u16>] [--assets-dir <dir>] [--webview-bin <path>] [--app-id <id>] [--tray-start] [--headless-window] [--exit-after-ms <u64>] [--open <url>] [<url_or_path>] | --push-wsl <distro> [--elf <path>] | --push-ssh <host> --control-path <path> [--elf <path>]]";
const DEFAULT_SERVER_PORT: u16 = 3773;

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Version,
    Status { app_id: Option<String>, home_dir: Option<PathBuf> },
    CheckPreflight,
    ListWsl,
    PushWsl { distro: String, elf_path: Option<PathBuf>, port: u16, home_dir: Option<PathBuf> },
    PushSsh { host: String, elf_path: Option<PathBuf>, control_path: PathBuf, port: u16, home_dir: Option<PathBuf> },
    RunHost(HostLaunchOptions),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct HostLaunchOptions {
    home_dir: Option<PathBuf>,
    server_bin: Option<PathBuf>,
    assets_dir: Option<PathBuf>,
    webview_bin: Option<PathBuf>,
    app_id: Option<String>,
    port: Option<u16>,
    tray_start: bool,
    headless_window: bool,
    exit_after_ms: Option<u64>,
    open: Option<String>,
    positional: Option<PathBuf>,
}

fn main() -> ExitCode {
    if let Some(code) = coop_desktop::host_port::ssh_askpass() {
        return code;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flags: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = run_cli(&flags);
    flush_logs();
    code
}

fn parse_args(args: &[&str]) -> Result<CliAction, String> {
    if args.is_empty() {
        return Ok(CliAction::RunHost(HostLaunchOptions::default()));
    }
    match args {
        ["-h" | "--help"] => return Ok(CliAction::Help),
        ["--version"] => return Ok(CliAction::Version),
        ["--check-preflight"] => return Ok(CliAction::CheckPreflight),
        ["--list-wsl"] => return Ok(CliAction::ListWsl),
        _ => {}
    }
    let mut status_only = false;
    let mut push_wsl: Option<String> = None;
    let mut push_ssh: Option<String> = None;
    let mut elf_path: Option<PathBuf> = None;
    let mut control_path: Option<PathBuf> = None;
    let mut opts = HostLaunchOptions::default();
    let mut idx = 0;
    while idx < args.len() {
        match args[idx] {
            "--status" => { status_only = true; idx += 1; }
            "--tray-start" => { opts.tray_start = true; idx += 1; }
            "--headless-window" => { opts.headless_window = true; idx += 1; }
            "--push-wsl" => { push_wsl = Some(next_value(args, idx, "--push-wsl")?.to_owned()); idx += 2; }
            "--push-ssh" => { push_ssh = Some(next_value(args, idx, "--push-ssh")?.to_owned()); idx += 2; }
            "--elf" => { elf_path = Some(PathBuf::from(next_value(args, idx, "--elf")?)); idx += 2; }
            "--control-path" => { control_path = Some(PathBuf::from(next_value(args, idx, "--control-path")?)); idx += 2; }
            "--webview-bin" => { opts.webview_bin = Some(PathBuf::from(next_value(args, idx, "--webview-bin")?)); idx += 2; }
            "--exit-after-ms" => {
                let raw = next_value(args, idx, "--exit-after-ms")?;
                opts.exit_after_ms = Some(raw.parse::<u64>().map_err(|_| format!("invalid --exit-after-ms `{raw}`"))?);
                idx += 2;
            }
            "--home-dir" => { opts.home_dir = Some(PathBuf::from(next_value(args, idx, "--home-dir")?)); idx += 2; }
            "--server-bin" => { opts.server_bin = Some(PathBuf::from(next_value(args, idx, "--server-bin")?)); idx += 2; }
            "--assets-dir" => { opts.assets_dir = Some(PathBuf::from(next_value(args, idx, "--assets-dir")?)); idx += 2; }
            "--app-id" => { opts.app_id = Some(next_value(args, idx, "--app-id")?.to_owned()); idx += 2; }
            "--port" => {
                let raw = next_value(args, idx, "--port")?;
                opts.port = Some(raw.parse::<u16>().map_err(|_| format!("invalid --port `{raw}`"))?);
                idx += 2;
            }
            "--open" => { opts.open = Some(next_value(args, idx, "--open")?.to_owned()); idx += 2; }
            path if !path.starts_with('-') => {
                if opts.positional.replace(PathBuf::from(path)).is_some() {
                    return Err(String::from("only one <url_or_path> positional argument is supported"));
                }
                idx += 1;
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if status_only {
        Ok(CliAction::Status { app_id: opts.app_id, home_dir: opts.home_dir })
    } else if let Some(distro) = push_wsl {
        Ok(CliAction::PushWsl {
            distro,
            elf_path,
            port: opts.port.unwrap_or(DEFAULT_SERVER_PORT),
            home_dir: opts.home_dir,
        })
    } else if let Some(host) = push_ssh {
        let control_path = control_path.ok_or_else(|| String::from("--push-ssh requires --control-path <path>"))?;
        Ok(CliAction::PushSsh {
            host,
            elf_path,
            control_path,
            port: opts.port.unwrap_or(DEFAULT_SERVER_PORT),
            home_dir: opts.home_dir,
        })
    } else {
        Ok(CliAction::RunHost(opts))
    }
}

fn next_value<'a>(args: &'a [&str], idx: usize, flag: &str) -> Result<&'a str, String> {
    args.get(idx + 1)
        .copied()
        .filter(|v| flag != "--home-dir" || !v.trim().is_empty())
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn effective_app_id(app_id: Option<String>, cli_home: Option<&std::path::Path>) -> Option<String> {
    app_id.or_else(|| cli_home.map(sandbox_app_id))
}

fn run_cli(args: &[&str]) -> ExitCode {
    match parse_args(args) {
        Ok(CliAction::Help) => {
            attach_parent_console_for_cli();
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(CliAction::Version) => {
            attach_parent_console_for_cli();
            println!("coop-desktop {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(CliAction::Status { app_id, home_dir }) => {
            let app_id = effective_app_id(app_id, home_dir.as_deref());
            attach_parent_console_for_cli();
            let report = build_status_report(app_id.as_deref());
            match serde_json::to_string_pretty(&report) {
                Ok(json) => {
                    println!("{json}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("coop-desktop: failed to encode status: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Ok(CliAction::CheckPreflight) => {
            attach_parent_console_for_cli();
            run_preflight()
        }
        Ok(CliAction::ListWsl) => {
            attach_parent_console_for_cli();
            run_list_wsl()
        }
        Ok(CliAction::PushWsl { distro, elf_path, port, home_dir }) => {
            attach_parent_console_for_cli();
            run_push_remote(Some(&distro), None, elf_path.as_deref(), None, port, home_dir.unwrap_or_else(default_home_dir))
        }
        Ok(CliAction::PushSsh { host, elf_path, control_path, port, home_dir }) => {
            attach_parent_console_for_cli();
            run_push_remote(None, Some(&host), elf_path.as_deref(), Some(&control_path), port, home_dir.unwrap_or_else(default_home_dir))
        }
        Ok(CliAction::RunHost(opts)) => launch_desktop_host(opts, args),
        Err(reason) => {
            attach_parent_console_for_cli();
            eprintln!("coop-desktop: {reason}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn launch_desktop_host(opts: HostLaunchOptions, raw_args: &[&str]) -> ExitCode {
    let env = HomeEnvSnapshot::from_process_env();
    let home_dir = match &opts.home_dir {
        Some(path) => path.clone(),
        None => prepare_startup_home(&env),
    };
    let interactive = should_show_dialogs(opts.headless_window, opts.exit_after_ms);
    let log_path = init_logging(&home_dir);
    install_panic_hook(log_path.clone(), interactive);
    sanitize_webview2_env();

    let launch_result = launch_with_retry(
        &home_dir,
        raw_args,
        |primary, rt| {
            // Re-discover a repaired bundle, but never switch the selected data directory.
            let paths = ResolvedBundlePaths::resolve(
                home_dir.clone(),
                opts.home_dir.is_some(),
                opts.server_bin.clone(),
                opts.assets_dir.clone(),
                &env,
            );
            run_host(opts.clone(), paths, primary, rt)
        },
        |failure| {
            let (summary, detail) = match failure {
                #[cfg(windows)]
                HostFailure::Backend(summary, detail) if interactive => {
                    let safe = rescue::redacted(summary, &detail);
                    tracing::error!(diagnostics = %safe, "desktop backend startup failed");
                    flush_logs();
                    match rescue::show(&home_dir, summary, &safe) {
                        Ok(retry) => return retry,
                        Err(err) => tracing::warn!(%err, "offline recovery window unavailable"),
                    }
                    (summary, safe)
                }
                HostFailure::Desktop(s, d) | HostFailure::Backend(s, d) => (s, d),
            };
            report_fatal_error("Co-op Code Startup Error", summary, Some(&detail), &log_path, interactive);
            false
        },
    );
    launch_result.unwrap_or_else(|err| {
        report_fatal_error(
            "Co-op Code Launch Failed",
            err.dialog_summary(),
            Some(&err.to_string()),
            &log_path,
            interactive,
        );
        ExitCode::FAILURE
    })
}

mod launch_retry;
mod startup_backend;
mod startup_pump;
mod startup_window;
use launch_retry::{HostFailure, launch_with_retry};

fn run_host(
    opts: HostLaunchOptions,
    paths: ResolvedBundlePaths,
    primary: &mut coop_desktop::single_instance::Primary,
    rt: &tokio::runtime::Runtime,
) -> Result<(), HostFailure> {
    let interactive = should_show_dialogs(opts.headless_window, opts.exit_after_ms);
    let tray_start = opts.tray_start && opts.open.is_none() && opts.positional.is_none();
    let ui = HostUi::new(interactive).map_err(|e| HostFailure::Desktop("Failed to initialize desktop UI.", e.to_string()))?;
    let mut pump = startup_pump::StartupPump::new(&ui, &paths.home_dir, interactive, tray_start);
    // The host outlives the WebView apartment when the window closes to tray.
    #[cfg(windows)]
    let notification_session = coop_ffi_desktop_os::set_app_user_model_id()
        .and_then(|()| coop_ffi_desktop_os::ThreadToastSession::start())
        .inspect_err(|err| tracing::warn!(%err, "Windows notifications unavailable, using web fallback"))
        .ok();
    #[cfg(windows)]
    let native_notifications = notification_session.is_some();
    #[cfg(not(windows))]
    let native_notifications = false;
    let stop = primary.shutdown_coordinator();
    let task = startup_backend::prepare(opts.clone(), paths.clone(), stop, pump.progress());
    let assets = InRamAssetStore::with_minimal_shell();
    #[cfg(windows)]
    let mut prepared_surface = None;
    #[cfg(not(windows))]
    let prepared_surface: Option<NativePlatformWebViewHooks> = None;
    let ready = pump.run(rt, primary, task, || {
        #[cfg(windows)]
        if interactive && !tray_start && opts.webview_bin.is_none() && paths.webview_profile_dir.is_dir() {
            prepared_surface = NativePlatformWebViewHooks::prewarm_for_profile(&paths.webview_profile_dir, &assets)
                .inspect_err(|err| tracing::warn!(%err, "WebView2 prewarm failed, retrying after startup"))
                .ok();
        }
    })?;
    let Some(startup_backend::Prepared {
        supervisor, runtime_state, entry_origin, boot_snapshot, keyring, initial_bounds, has_gateway_assets,
    }) = ready else {
        return Ok(());
    };
    #[cfg(not(windows))]
    let mut supervisor = supervisor;
    pump.begin_webview(primary);
    if pump.quitting() {
        return startup_backend::cancel(rt, supervisor);
    }
    let tray_start = pump.tray_start();
    let initial_url = (!tray_start).then(|| format!("{entry_origin}/#/"));

    let mounted = match prepared_surface {
        Some(hooks) => hooks.mount_initial(initial_url.as_deref(), Some(&boot_snapshot), initial_bounds),
        None => NativePlatformWebViewHooks::create_for_profile_with_bounds(
            !opts.headless_window,
            opts.webview_bin,
            initial_url.as_deref(),
            Some(&boot_snapshot),
            &paths.webview_profile_dir,
            &assets,
            initial_bounds,
        ),
    };
    // WebView2 pumps nested STA messages. Only touch controllers after it returns.
    pump.end_webview(primary);
    if pump.quitting() {
        drop(mounted);
        return startup_backend::cancel(rt, supervisor);
    }
    let native_hooks = match mounted {
        Ok(h) => h,
        Err(err) => {
            // An adopted Windows daemon may already be running the user's work.
            #[cfg(not(windows))]
            let _ = supervisor.shutdown();
            return Err(HostFailure::Desktop("Failed to initialize WebView2 desktop window.", err.to_string()));
        }
    };
    let suspend = pump.tray_start();
    #[cfg(windows)]
    if interactive && !tray_start && !suspend {
        native_hooks.reveal_initial(initial_bounds.is_maximized);
    }
    if tray_start && !suspend {
        coop_desktop::native_host::request_tray_restore();
    }
    drop(pump);
    let shared_hwnd = native_hooks.shared_hwnd();
    let (outbound_tx, outbound_rx) = mpsc::channel(1024);
    let (sidecar_crash_tx, sidecar_crash_rx) = mpsc::channel(32);
    let window_actions = Arc::new(DesktopWindowActions::new(Arc::clone(&shared_hwnd)));
    let host_port = LiveDesktopHostPort::new(RemotePushController::default()).with_context(
        coop_desktop::host_port::HostPortContext {
            home_dir: paths.home_dir.clone(),
            keyring: keyring.clone(),
            runtime_state: Arc::clone(&runtime_state),
            active_hwnd: Arc::clone(&shared_hwnd),
            outbound_tx,
            window_actions: Arc::clone(&window_actions) as Arc<dyn coop_desktop::native_host::WindowActionSink>,
        },
    );
    let host_port = Arc::new(host_port.with_native_notifications(native_notifications));
    host_port.bind_hwnd(native_hooks.active_hwnd_usize());
    let gpu_port = Arc::clone(&host_port);
    let ext_dir = paths.home_dir.join("extensions");
    let hot_swap = build_live_hot_swap_controller(
        ext_dir.clone(),
        paths.cef_extension_dir.clone(),
        Some(sidecar_crash_tx),
        Some(rt.handle().clone()),
        Arc::new(move || gpu_port.sidecar_gpu_args()),
    );
    coop_desktop::sidecar_host::bind_surface_sink(&hot_swap, {
        let port = Arc::clone(&host_port);
        Arc::new(move |frame| {
            let _ = coop_desktop::ipc_router::DesktopHostPort::invoke_extension(
                port.as_ref(), "Coop.osrSurfaceFrame", frame,
            );
        })
    });
    let ipc_router = DesktopIpcRouter::new(Arc::clone(&host_port) as Arc<dyn coop_desktop::ipc_router::DesktopHostPort>)
        .with_extensions_dir(ext_dir)
        .with_hot_swap(Arc::clone(&hot_swap));
    #[cfg(windows)]
    let ipc_router = ipc_router.with_webauthn(native_hooks.webauthn());
    ipc_router.set_runtime_origin(Some(entry_origin.clone()));
    let ipc_router = Arc::new(ipc_router);

    tracing::info!(
        pid = runtime_state.read().pid,
        port = runtime_state.read().bound_port,
        origin = %entry_origin,
        service = keyring.service_name(),
        assets = assets.len(),
        native_notifications,
        "initialized coop-desktop host; entering zero-wakeup loop"
    );
    let mut tray = TrayWindowController::new(HostPlatform::current(), 1, 1, assets, native_hooks);
    tray.update_bounds(initial_bounds, false);
    if let Some(zoom) = boot_snapshot.zoom_factor {
        tray.set_zoom_factor(zoom);
    }
    let init_bg = if host_port.is_dark_theme() {
        coop_desktop::tray_window::DARK_WINDOW_BG_HEX
    } else {
        coop_desktop::tray_window::LIGHT_WINDOW_BG_HEX
    };
    let _ = tray.set_background_hex(init_bg);
    *tray.boot_snapshot_mut() = boot_snapshot;
    if has_gateway_assets {
        tray.set_entry_base_url(Some(entry_origin));
    }
    if (tray_start || suspend) && let Err(err) = tray.suspend_to_tray(String::from("#/"), Vec::new()) {
        let _ = tray.hooks_mut().destroy_controller(0);
        #[cfg(not(windows))]
        let _ = supervisor.shutdown();
        return Err(HostFailure::Desktop("Failed to initialize desktop host in tray mode.", err.to_string()));
    }
    if tray_start || suspend {
        host_port.bind_hwnd(None);
    }
    for target in opts.open.as_deref().into_iter().chain(opts.positional.as_ref().and_then(|p| p.to_str())) {
        if let Err(err) = host_port.queue_startup_target(target) {
            let _ = tray.hooks_mut().destroy_controller(0);
            #[cfg(not(windows))]
            let _ = supervisor.shutdown();
            return Err(HostFailure::Desktop("Failed to route the startup target.", err.to_string()));
        }
    }

    let loop_opts = ResidentHostLoopOptions {
        exit_after: opts.exit_after_ms.map(Duration::from_millis),
        has_gateway_assets,
        ui,
        runtime_state,
        ipc_router,
        host_port,
        window_actions,
        outbound_rx,
        sidecar_crash_rx: Some(sidecar_crash_rx),
    };
    run_resident_host_loop(rt, &mut tray, supervisor, loop_opts, primary)
        .map_err(|err| HostFailure::Desktop("Desktop host exited with a fatal runtime error.", err))
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
