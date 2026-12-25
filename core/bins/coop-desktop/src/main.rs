#![cfg_attr(not(test), windows_subsystem = "windows")]
//! @layer L4
//! @purpose Native Win32 GUI desktop host entrypoint: exe-relative discovery, stdin server bootstrap, WebView2 IPC & zero-wakeup tray loop
//! @invariants Windows GUI subsystem (0x0002); empty args -> RunHost; `main.rs` <= 500 LOC; zero unwrap/expect
//! @public-surface coop-desktop binary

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
use coop_desktop::legacy_leveldb::extract_legacy_ui_local_storage;
use coop_desktop::legacy_os_crypt::import_legacy_connection_catalog;
use coop_desktop::native_host::{
    DesktopWindowActions, LiveDesktopHostPort, NativePlatformWebViewHooks,
    ResidentHostLoopOptions, run_resident_host_loop,
};
use coop_desktop::remote_push::RemotePushController;
use coop_desktop::sidecar_host::build_live_hot_swap_controller;
use coop_desktop::supervisor::{BackendSupervisor, SupervisorConfig};
use coop_desktop::tray_window::{BootSnapshot, HostPlatform, InRamAssetStore, TrayWindowController};
use coop_desktop::window_bounds::resolve_initial_window_bounds;
use parking_lot::RwLock;
use tokio::sync::mpsc;

const USAGE: &str = "usage: coop-desktop [--version | -h | --help | --status | --check-preflight | --list-wsl | [--home-dir <dir>] [--server-bin <path>] [--port <u16>] [--assets-dir <dir>] [--webview-bin <path>] [--app-id <id>] [--tray-start] [--headless-window] [--exit-after-ms <u64>] [--open <url>] [<url_or_path>] | --push-wsl <distro> [--elf <path>] | --push-ssh <host> --control-path <path> [--elf <path>]]";
const DEFAULT_SERVER_PORT: u16 = 3773;

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Version,
    Status { app_id: Option<String> },
    CheckPreflight,
    ListWsl,
    PushWsl { distro: String, elf_path: Option<PathBuf>, port: u16, home_dir: PathBuf },
    PushSsh { host: String, elf_path: Option<PathBuf>, control_path: PathBuf, port: u16, home_dir: PathBuf },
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
        Ok(CliAction::Status { app_id: opts.app_id })
    } else if let Some(distro) = push_wsl {
        Ok(CliAction::PushWsl {
            distro,
            elf_path,
            port: opts.port.unwrap_or(DEFAULT_SERVER_PORT),
            home_dir: opts.home_dir.unwrap_or_else(default_home_dir),
        })
    } else if let Some(host) = push_ssh {
        let control_path = control_path.ok_or_else(|| String::from("--push-ssh requires --control-path <path>"))?;
        Ok(CliAction::PushSsh {
            host,
            elf_path,
            control_path,
            port: opts.port.unwrap_or(DEFAULT_SERVER_PORT),
            home_dir: opts.home_dir.unwrap_or_else(default_home_dir),
        })
    } else {
        Ok(CliAction::RunHost(opts))
    }
}

fn next_value<'a>(args: &'a [&str], idx: usize, flag: &str) -> Result<&'a str, String> {
    args.get(idx + 1)
        .copied()
        .ok_or_else(|| format!("missing value for {flag}"))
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
        Ok(CliAction::Status { app_id }) => {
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
            run_push_remote(Some(&distro), None, elf_path.as_deref(), None, port, home_dir)
        }
        Ok(CliAction::PushSsh { host, elf_path, control_path, port, home_dir }) => {
            attach_parent_console_for_cli();
            run_push_remote(None, Some(&host), elf_path.as_deref(), Some(&control_path), port, home_dir)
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
    if opts.home_dir.is_none()
        && let Err(err) = coop_desktop::legacy_home::prepare_startup_home(!opts.headless_window)
    {
        report_fatal_error("Co-op Code", "Could not migrate the legacy profile. Close other instances and check available disk space.", Some(&err.to_string()), &std::env::temp_dir().join("coop-desktop.log"), !opts.headless_window);
        return ExitCode::FAILURE;
    }
    let paths = ResolvedBundlePaths::resolve(
        opts.home_dir.clone(),
        opts.server_bin.clone(),
        opts.assets_dir.clone(),
    );
    let interactive = should_show_dialogs(opts.headless_window, opts.exit_after_ms);
    let log_path = init_logging(&paths.home_dir);
    install_panic_hook(log_path.clone(), interactive);
    sanitize_webview2_env();

    let home = paths.home_dir.clone();
    coop_desktop::single_instance::launch(&home, raw_args, |primary, rt| {
        run_host(opts, paths, log_path.clone(), interactive, primary, rt)
    })
    .unwrap_or_else(|err| {
        report_fatal_error(
            "Co-op Code Launch Failed",
            "Unable to acquire single-instance desktop host lock.",
            Some(&err.to_string()),
            &log_path,
            interactive,
        );
        ExitCode::FAILURE
    })
}

fn run_host(
    opts: HostLaunchOptions,
    paths: ResolvedBundlePaths,
    log_path: PathBuf,
    interactive: bool,
    mut primary: coop_desktop::single_instance::Primary,
    rt: &tokio::runtime::Runtime,
) -> ExitCode {
    let fail = |summary: &str, detail: String| {
        report_fatal_error("Co-op Code Startup Error", summary, Some(&detail), &log_path, interactive);
        ExitCode::FAILURE
    };
    #[cfg(windows)]
    if let Err(err) = coop_ffi_desktop_os::set_app_user_model_id() {
        return fail("Failed to initialize Windows application identity.", err.to_string());
    }
    let Some(server_bin) = paths.server_bin.clone() else {
        return fail(
            "Bundled coop-server executable was not found next to coop-desktop.exe.",
            format!("Searched directory: {}", paths.exe_dir.display()),
        );
    };
    let has_gateway_assets = paths.assets_dir.as_ref().is_some_and(|d| d.join("index.html").is_file());
    // The loopback gateway serves the bundle on first load and restore. The custom origin only needs its fallback.
    let assets = InRamAssetStore::with_minimal_shell();

    let preferred_port = match opts.port {
        Some(p) => p,
        None if paths.explicit_home => 0,
        None => DEFAULT_SERVER_PORT,
    };
    let mut sup_cfg = SupervisorConfig::localhost_default(server_bin, paths.home_dir.clone(), preferred_port);
    sup_cfg.allow_port_fallback = opts.port.is_none() || opts.port == Some(0);
    sup_cfg.static_assets_dir = paths.assets_dir.clone();
    sup_cfg.desktop_mobile_access = true;
    let mut supervisor = match BackendSupervisor::new(sup_cfg) {
        Ok(sup) => sup,
        Err(err) => return fail("Failed to initialize local server supervisor.", err.to_string()),
    };
    let started = match rt.block_on(supervisor.start_and_wait_ready(Duration::from_secs(30))) {
        Ok(info) => info,
        Err(err) => return fail("Failed to start local coop-server backend.", err.to_string()),
    };

    let ip = started.host.parse::<IpAddr>().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let addr = SocketAddr::new(ip, started.bound_port);
    let bootstrap_token = supervisor.session_bootstrap_token().to_owned();
    let bearer_token = rt
        .block_on(exchange_desktop_bearer_token(addr, &bootstrap_token, Duration::from_secs(5)))
        .unwrap_or_else(|err| {
            tracing::warn!(%err, "OAuth bearer exchange fell back to bootstrap token");
            bootstrap_token.clone()
        });
    let entry_origin = if has_gateway_assets {
        format!("http://{}:{}", started.host, started.bound_port)
    } else {
        HostPlatform::current().app_origin().to_owned()
    };
    let runtime_state = Arc::new(RwLock::new(DesktopRuntimeState::from_started(
        started.pid,
        &started.host,
        started.bound_port,
        started.environment_id,
        bootstrap_token,
        bearer_token,
        entry_origin.clone(),
    )));

    let mut boot_snapshot = BootSnapshot::for_platform(HostPlatform::current());
    boot_snapshot.platform_origin = entry_origin.clone();
    boot_snapshot.zoom_factor = coop_desktop::window_bounds::load_zoom(&paths.home_dir);
    boot_snapshot.client_settings_json=std::fs::read_to_string(paths.home_dir.join("userdata/client-settings.json")).ok();
    boot_snapshot.local_environment_bootstraps = runtime_state.read().bootstraps_json();
    let mut legacy_kv = extract_legacy_ui_local_storage(&paths.home_dir);
    let layout = coop_desktop::host_port::read_client_settings_file(&paths.home_dir.join("userdata/chat-layout.json"));
    for key in ["coop.chat.sites.v3","coop.chat.tabs.v1"] {
        if layout[key].is_array() {
            legacy_kv.insert(key.into(),layout[key].to_string());
        }
    }
    if !legacy_kv.is_empty() {
        tracing::info!(keys = legacy_kv.len(), "loaded legacy LevelDB UI allowlist keys");
        boot_snapshot.legacy_local_storage = legacy_kv;
    }
    let initial_bounds = resolve_initial_window_bounds(&paths.home_dir);
    tracing::info!(?initial_bounds, "resolved initial desktop window bounds");
    let tray_start = opts.tray_start && opts.open.is_none() && opts.positional.is_none();
    let initial_url = (!tray_start).then(|| format!("{entry_origin}/#/"));

    let native_hooks = match NativePlatformWebViewHooks::create_for_profile_with_bounds(
        !opts.headless_window,
        opts.webview_bin,
        initial_url.as_deref(),
        Some(&boot_snapshot),
        &paths.webview_profile_dir,
        &assets,
        initial_bounds,
    ) {
        Ok(h) => h,
        Err(err) => {
            let _ = supervisor.shutdown();
            return fail("Failed to initialize WebView2 desktop window.", err.to_string());
        }
    };
    let shared_hwnd = native_hooks.shared_hwnd();
    let effective_app_id = opts.app_id.clone().or_else(|| {
        paths.explicit_home.then(|| sandbox_app_id(&paths.home_dir))
    });
    let keyring = DesktopKeyringStore::open_native(effective_app_id.as_deref());
    match import_legacy_connection_catalog(&paths.home_dir, &keyring) {
        Ok(true) => tracing::info!("imported legacy connection-catalog into OS keyring"),
        Ok(false) => {}
        Err(err) => tracing::warn!(%err, "skipped legacy connection-catalog import"),
    }
    let (outbound_tx, outbound_rx) = mpsc::channel(1024);
    let (sidecar_crash_tx, sidecar_crash_rx) = mpsc::channel(32);
    let window_actions = Arc::new(DesktopWindowActions::new(Arc::clone(&shared_hwnd)));
    let host_port = Arc::new(LiveDesktopHostPort::new(RemotePushController::default()).with_context(
        coop_desktop::host_port::HostPortContext {
            home_dir: paths.home_dir.clone(),
            keyring: keyring.clone(),
            runtime_state: Arc::clone(&runtime_state),
            active_hwnd: Arc::clone(&shared_hwnd),
            outbound_tx,
            window_actions: Arc::clone(&window_actions) as Arc<dyn coop_desktop::native_host::WindowActionSink>,
        },
    ));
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
        pid = started.pid,
        port = started.bound_port,
        origin = %entry_origin,
        service = keyring.service_name(),
        assets = assets.len(),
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
    if tray_start && let Err(err) = tray.suspend_to_tray(String::from("#/"), Vec::new()) {
        let _ = supervisor.shutdown();
        return fail("Failed to initialize desktop host in tray mode.", err.to_string());
    }
    for target in opts.open.as_deref().into_iter().chain(opts.positional.as_ref().and_then(|p| p.to_str())) {
        if let Err(err) = host_port.queue_startup_target(target) {
            let _ = supervisor.shutdown();
            return fail("Failed to route the startup target.", err.to_string());
        }
    }

    let loop_opts = ResidentHostLoopOptions {
        exit_after: opts.exit_after_ms.map(Duration::from_millis),
        has_gateway_assets,
        enable_tray_icon: !opts.headless_window,
        runtime_state,
        ipc_router,
        host_port,
        window_actions,
        outbound_rx,
        sidecar_crash_rx: Some(sidecar_crash_rx),
    };
    match run_resident_host_loop(rt, &mut tray, supervisor, loop_opts, &mut primary) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => fail("Desktop host exited with a fatal runtime error.", err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
