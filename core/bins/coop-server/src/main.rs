//! @layer L4
//! @purpose Headless CLI and daemon entrypoint of the Co-op Code server
//! @invariants Links server-safe crates only; never links a desktop-only crate or a GUI library; defaults to loopback 127.0.0.1
//! @public-surface coop-server binary

mod cli;
#[cfg(test)]
mod cli_tests;
mod commands;
mod home_compat;
mod gateway;
use gateway::build_gateway_state;
#[cfg(test)]
mod mcp_tools_tests;

use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use coop_mcp::{McpOAuthEngine, McpServerRouter, McpSessionRegistry};
use coop_process_guard::GuardedChild;
use coop_pty::PtySessionPool;
use coop_server_gateway::{
    AuthService, DefaultVoiceStreamBackend, DeviceHubProxy, GatewayRouter, GatewayState,
    LiveWsRpcConfig, LiveWsRpcDispatcher, MobileFilesConfig, MobileFilesService, OriginGuardConfig,
    ServerMode, TailscaleController, VoiceWsState, WsRpcHub, scoped_cookie_name,
};
use coop_server_runtime::{SERVER_SIGNING_KEY_BYTES, SERVER_SIGNING_KEY_NAME, ServerSecretStore};
use coop_sqlite::SqliteKernel;
use parking_lot::{Mutex, RwLock};
use tokio::net::TcpListener;
use tokio::sync::watch;

use cli::{
    BootstrapEnvelope, CliCommand, ControlFrame, EXIT_CODE_STATE_DIR_OWNED,
    HEARTBEAT_INTERVAL_SECS, ServeOptions, ServerCliMode, USAGE, db_path_for, format_http_origin,
    parse_args, parse_bind_ip, secrets_dir_for,
};
use commands::{
    ServerCliError, ensure_parent_dir, install_panic_hook, map_sqlite_open_error,
    read_bootstrap_descriptor, run_doctor, run_pair, run_service, unix_now_secs_u64,
};
pub(crate) use commands::resolve_static_assets_dir;

struct RuntimeResources {
    sqlite: Arc<SqliteKernel>,
    pty_pool: PtySessionPool,
    guarded_children: Mutex<Vec<GuardedChild>>,
}

impl RuntimeResources {
    fn drain(&self) {
        let mut children = self.guarded_children.lock();
        for mut child in children.drain(..) {
            if let Err(err) = child.kill_tree() {
                tracing::warn!(pid = child.pid(), error = %err, "failed to terminate guarded child");
            }
        }
        let active_ptys = self.pty_pool.active_count();
        if active_ptys > 0 {
            tracing::info!(active_ptys, "releasing active PTY session handles");
        }
        if let Err(err) = self.sqlite.shutdown() {
            tracing::error!(error = %err, "failed to shut down SqliteKernel cleanly");
        }
    }
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .try_init();
}

fn emit_control_frame(frame: &ControlFrame) {
    match frame.encode_ndjson() {
        Ok(line) => {
            let stdout = io::stdout();
            let mut lock = stdout.lock();
            if let Err(err) = lock.write_all(line.as_bytes()).and_then(|()| lock.flush()) {
                tracing::debug!(error = %err, "control stdout write ignored");
            }
        }
        Err(err) => tracing::warn!(error = %err, "failed to encode control frame"),
    }
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), ServerCliError> {
    let line = serde_json::to_string_pretty(value)?;
    println!("{line}");
    Ok(())
}

fn main() -> ExitCode {
    init_tracing();
    install_panic_hook();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flags: Vec<&str> = args.iter().map(String::as_str).collect();
    let command = match parse_args(&flags) {
        Ok(cmd) => cmd,
        Err(msg) => {
            eprintln!("coop-server: {msg}");
            return ExitCode::FAILURE;
        }
    };
    dispatch(command)
}

fn dispatch(mut command: CliCommand) -> ExitCode {
    let home = match &mut command {
        CliCommand::Pair(opts) => Some(&mut opts.home_dir),
        CliCommand::Doctor(opts) => Some(&mut opts.home_dir),
        CliCommand::Service(opts) => Some(&mut opts.home_dir),
        _ => None,
    };
    if let Some(home) = home && home.as_os_str().is_empty() {
        *home = match home_compat::prepare_serve_home() {
            Ok(path) => path,
            Err(reason) => return exit_for_error(ServerCliError::Bootstrap { reason }),
        };
    }
    match command {
        CliCommand::Help => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        CliCommand::Version => {
            println!("coop-server {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliCommand::Pair(opts) => match run_pair(&opts).and_then(|out| print_json(&out)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => exit_for_error(err),
        },
        CliCommand::Doctor(opts) => match run_doctor(&opts).and_then(|out| {
            let ok = out.integrity_ok && !out.lock_held_by_other;
            print_json(&out)?;
            Ok(ok)
        }) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(err) => exit_for_error(err),
        },
        CliCommand::Service(opts) => match run_service(&opts).and_then(|out| print_json(&out)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => exit_for_error(err),
        },
        CliCommand::Serve(opts) => {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("coop-server: failed to initialize async runtime: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match runtime.block_on(run_serve(opts)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => exit_for_error(err),
            }
        }
    }
}

fn exit_for_error(err: ServerCliError) -> ExitCode {
    eprintln!("coop-server: {err}");
    match err {
        ServerCliError::StateDirOwned => ExitCode::from(EXIT_CODE_STATE_DIR_OWNED as u8),
        _ => ExitCode::FAILURE,
    }
}

fn apply_bootstrap(opts: &mut ServeOptions, env: &BootstrapEnvelope) {
    if !env.host.trim().is_empty() {
        opts.host = env.host.clone();
    }
    opts.port = env.port;
    if env.allow_port_fallback {
        opts.allow_port_fallback = true;
    }
    if let Some(ref dir) = env.static_assets_dir
        && !dir.trim().is_empty()
    {
        opts.static_assets_dir = Some(PathBuf::from(dir.trim()));
    }
    if let Some(ref home) = env.coop_home
        && !home.as_os_str().is_empty()
    {
        opts.home_dir = home.clone();
    }
    if env.mode.eq_ignore_ascii_case("desktop") {
        opts.mode = ServerCliMode::Desktop;
    } else if env.mode.eq_ignore_ascii_case("server") {
        opts.mode = ServerCliMode::Server;
    }
    if env.tailscale_serve_enabled {
        opts.share = true;
    }
}

pub(crate) async fn bind_listener(
    ip: IpAddr,
    port: u16,
    allow_port_fallback: bool,
) -> Result<(TcpListener, u16), ServerCliError> {
    let bind_addr = SocketAddr::new(ip, port);
    let listener = match TcpListener::bind(bind_addr).await {
        Ok(listener) => listener,
        Err(err)
            if err.kind() == io::ErrorKind::AddrInUse && allow_port_fallback && port != 0 =>
        {
            tracing::warn!(
                host = %ip,
                requested_port = port,
                "requested port is in use; falling back to ephemeral port 0"
            );
            TcpListener::bind(SocketAddr::new(ip, 0))
                .await
                .map_err(|fallback_err| ServerCliError::Io {
                    op: "bind fallback tcp listener",
                    source: fallback_err,
                })?
        }
        Err(err) => {
            return Err(ServerCliError::Io {
                op: "bind tcp listener",
                source: err,
            });
        }
    };
    let bound_port = listener
        .local_addr()
        .map_err(|err| ServerCliError::Io {
            op: "read bound address",
            source: err,
        })?
        .port();
    Ok((listener, bound_port))
}

async fn run_serve(mut opts: ServeOptions) -> Result<(), ServerCliError> {
    let bootstrap = match opts.bootstrap_fd {
        Some(fd) => {
            let env = read_bootstrap_descriptor(fd)?;
            apply_bootstrap(&mut opts, &env);
            Some(env)
        }
        None => None,
    };
    let ip = parse_bind_ip(&opts.host)
        .map_err(|reason| ServerCliError::Bootstrap { reason })?;
    // The desktop bootstrap can supply an isolated home after argument parsing.
    if opts.home_dir.as_os_str().is_empty() {
        opts.home_dir = home_compat::prepare_serve_home()
            .map_err(|reason| ServerCliError::Bootstrap { reason })?;
    }
    let db_path = db_path_for(&opts.home_dir);
    ensure_parent_dir(&db_path)?;
    let sqlite = Arc::new(SqliteKernel::open(&db_path).map_err(map_sqlite_open_error)?);
    coop_server_runtime::EventSink::recover_orphaned_runs(&sqlite)
        .map_err(|err| ServerCliError::Runtime { reason: err.to_string() })?;
    let (listener, bound_port) = bind_listener(ip, opts.port, opts.allow_port_fallback).await?;
    let secrets = match ServerSecretStore::new(secrets_dir_for(&opts.home_dir)) {
        Ok(store) => Arc::new(store),
        Err(err) => {
            let _ = sqlite.shutdown();
            return Err(ServerCliError::Runtime {
                reason: err.to_string(),
            });
        }
    };
    let resources = Arc::new(RuntimeResources {
        sqlite: Arc::clone(&sqlite),
        pty_pool: PtySessionPool::default(),
        guarded_children: Mutex::new(Vec::new()),
    });

    let (environment_id, state, shell) = match build_gateway_state(
        &opts,
        bootstrap.as_ref(),
        bound_port,
        sqlite,
        Arc::clone(&secrets),
        resources.pty_pool.clone(),
    ) {
        Ok(built) => built,
        Err(err) => {
            resources.drain();
            return Err(err);
        }
    };

    let settings = state
        .ws_rpc
        .dispatcher
        .settings()
        .map(|store| store.snapshot())
        .unwrap_or_default();
    let (mut programs, _meta) =
        coop_server_runtime::provider_execution::programs::discover_with_meta(
            &settings,
            Some(secrets.as_ref()),
            Some(&opts.home_dir),
        );
    let local_codex = programs.get("codex").map(|p| p.path.clone());
    let local_claude = programs.get("claudeAgent").map(|p| p.path.clone());
    let (codex, codex_home) = if let Some(binary) = std::env::var_os("COOP_CODE_CODEX_BIN") {
        (Some(PathBuf::from(binary)), None)
    } else if let Some((binary, home)) =
        coop_server_gateway::provider_hydration::managed_codex_runtime(&opts.home_dir, &settings)
    {
        (Some(binary), Some(home))
    } else {
        (local_codex, None)
    };
    let claude = std::env::var_os("COOP_CODE_CLAUDE_BIN")
        .map(PathBuf::from)
        .or(local_claude);
    if let (Some(bin), Some(prog)) = (&codex, programs.get_mut("codex")) {
        prog.path = bin.clone();
    }
    if let (Some(bin), Some(prog)) = (&claude, programs.get_mut("claudeAgent")) {
        prog.path = bin.clone();
    }
    if let Err(err) = shell.start_configured(codex, claude, codex_home, state.mcp_router.as_ref(), programs)
    {
        resources.drain();
        return Err(ServerCliError::Runtime { reason: err.to_string() });
    }
    if opts.share {
        match state.tailscale.enable_port_443_serve(bound_port).await {
            Ok(status) => {
                if let Some(dns) = status.dns_name {
                    let origin = format!("https://{dns}");
                    tracing::info!(%origin, "tailnet share enabled");
                    state.origin_guard.write().active_tailnet_hosts.push(dns);
                }
            }
            Err(err) => tracing::warn!(error = %err, "tailscale share unavailable"),
        }
    }

    let origin = format_http_origin(&opts.host, bound_port);
    tracing::info!(
        %origin,
        mode = opts.mode.as_str(),
        no_seed = opts.no_seed,
        home_dir = %opts.home_dir.display(),
        "coop-server listening"
    );
    let _ = home_compat::ensure_desktop_host_scope(&opts.home_dir);
    home_compat::write_server_runtime_json(
        &opts.home_dir,
        &opts.host,
        bound_port,
        &environment_id,
        opts.mode.as_str(),
    );
    emit_control_frame(&ControlFrame::ServerReady {
        port: bound_port,
        host: opts.host.clone(),
        environment_id,
        mode: opts.mode.as_str().to_owned(),
    });

    let (stop_tx, stop_rx) = watch::channel(false);
    let hb_task = spawn_heartbeat_task(bound_port, Arc::clone(&state), stop_rx);
    let static_assets_dir = resolve_static_assets_dir(
        opts.static_assets_dir.as_deref(),
        std::env::current_exe().ok().as_deref(),
    );
    if let Some(ref assets_dir) = static_assets_dir {
        tracing::info!(dir = %assets_dir.display(), "serving web static assets");
    }
    if let Err(err) = coop_server_gateway::http_desktop_handlers::restore_mobile_access(&state).await {
        tracing::warn!(%err, "could not restore mobile access");
    }
    let router = GatewayRouter::build_with_static_assets(Arc::clone(&state), static_assets_dir);
    let serve_result = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;

    shell.shutdown_provider().await;
    if let Err(err) = coop_server_gateway::http_desktop_handlers::shutdown_mobile_access(&state).await {
        tracing::warn!(%err, "could not close mobile access");
    }
    let _ = stop_tx.send(true);
    let _ = hb_task.await;
    emit_control_frame(&ControlFrame::Shutdown {
        pid: std::process::id(),
        reason: String::from("graceful"),
    });
    resources.drain();
    serve_result.map_err(|err| ServerCliError::Io {
        op: "serve http gateway",
        source: err,
    })
}

fn spawn_heartbeat_task(
    port: u16,
    state: Arc<GatewayState>,
    mut stop_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let emit_idle_fast = std::env::var("COOP_HEARTBEAT_IDLE")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let active_wait = Duration::from_secs(HEARTBEAT_INTERVAL_SECS);
    let idle_wait = Duration::from_secs(60.max(HEARTBEAT_INTERVAL_SECS * 4));
    tokio::spawn(async move {
        let mut seq = 0u64;
        loop {
            let active = state.ws_rpc.active_connections();
            let wait = if active > 0 || emit_idle_fast { active_wait } else { idle_wait };
            tokio::select! {
                () = tokio::time::sleep(wait) => {
                    let active_sessions = state.ws_rpc.active_connections();
                    if active_sessions > 0 || emit_idle_fast {
                        seq = seq.saturating_add(1);
                        emit_control_frame(&ControlFrame::Heartbeat {
                            pid: std::process::id(),
                            port,
                            seq,
                            active_sessions,
                            ts_unix_secs: unix_now_secs_u64(),
                        });
                    }
                }
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
            }
        }
    })
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
