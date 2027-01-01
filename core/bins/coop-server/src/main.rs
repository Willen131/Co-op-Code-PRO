//! Headless CLI and daemon entrypoint of the Co-op Code server
//! Headless only. External MCP shares gateway state and stays on 127.0.0.1.

mod cli;
#[cfg(windows)]
mod desktop_lease;
mod connections;
#[cfg(test)]
mod cli_tests;
mod commands;
mod shutdown;
mod startup;
mod home_compat;
mod gateway;
use gateway::build_gateway_state;
#[cfg(test)]
mod mcp_tools_tests;

use std::ffi::OsString;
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
use coop_sqlite::{HomeEnvSnapshot, SqliteKernel};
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
        if !self.pty_pool.shutdown_all() {
            tracing::warn!("PTY shutdown incomplete after bounded drain");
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
        // A detached desktop may disappear while tracing. Retrying stderr
        // failures with eprintln! would panic on the same broken pipe.
        .log_internal_errors(false)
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
    let token = std::env::var_os("COOP_EXTERNAL_MCP_TOKEN");
    if token.is_some() {
        // SAFETY: main is still single-threaded, before tracing or Tokio starts.
        // Provider and terminal children must never inherit the bearer token.
        unsafe { std::env::remove_var("COOP_EXTERNAL_MCP_TOKEN") };
    }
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
    dispatch(command, token)
}

fn prepare_home_if_empty(home: &mut PathBuf) {
    if home.as_os_str().is_empty() {
        *home = home_compat::prepare_serve_home_from(&HomeEnvSnapshot::from_process_env());
    }
}

fn dispatch(mut command: CliCommand, token: Option<OsString>) -> ExitCode {
    match &mut command {
        CliCommand::Pair(opts) => prepare_home_if_empty(&mut opts.home_dir),
        CliCommand::Doctor(opts) => prepare_home_if_empty(&mut opts.home_dir),
        CliCommand::Service(opts) => prepare_home_if_empty(&mut opts.home_dir),
        _ => {}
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
        CliCommand::Serve(opts) => serve(opts, None, token),
        CliCommand::ServeWithExternalMcp(opts, port) => serve(opts, Some(port), token),
    }
}

fn serve(opts: ServeOptions, port: Option<u16>, token: Option<OsString>) -> ExitCode {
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
    match runtime.block_on(run_serve(opts, port, token)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => exit_for_error(err),
    }
}

fn exit_for_error(err: ServerCliError) -> ExitCode {
    eprintln!("coop-server: {err}");
    match err {
        ServerCliError::StateDirOwned => ExitCode::from(EXIT_CODE_STATE_DIR_OWNED as u8),
        _ => ExitCode::FAILURE,
    }
}

mod binding;
use binding::{apply_bootstrap, bind_listener};

async fn run_serve(
    mut opts: ServeOptions,
    external_port: Option<u16>,
    token: Option<OsString>,
) -> Result<(), ServerCliError> {
    let bootstrap = match opts.bootstrap_fd {
        Some(fd) => {
            let env = read_bootstrap_descriptor(fd)?;
            apply_bootstrap(&mut opts, &env);
            Some(env)
        }
        None => None,
    };
    let startup = startup::Startup::new(bootstrap.as_ref().is_some_and(|env| env.startup_progress));
    startup.stage("bootstrap");
    let ip = binding::checked_bind_ip(&opts)?;
    // The desktop bootstrap can supply an isolated home after argument parsing.
    prepare_home_if_empty(&mut opts.home_dir);
    let db_path = db_path_for(&opts.home_dir);
    ensure_parent_dir(&db_path)?;
    // Only Unix retains the guarded parent-owned transaction. Windows servers
    // must keep the database exclusive across desktop process generations.
    let parent_owns_home = !cfg!(windows) && bootstrap.as_ref().is_some_and(|env| {
        env.mode.eq_ignore_ascii_case("desktop")
            && env.coop_home.as_ref() == Some(&opts.home_dir)
            && coop_sqlite::owner_lock::is_state_dir_owned(&opts.home_dir.join("userdata"))
    });
    startup.stage("home.lock");
    let _owner = if parent_owns_home {
        None
    } else {
        Some(commands::acquire_owner(&opts.home_dir)?)
    };
    #[cfg(windows)]
    let lease = desktop_lease::Lease::prepare(bootstrap.as_ref(), &opts)?;
    startup.stage("sqlite.open");
    let sqlite = Arc::new(
        SqliteKernel::open_with_progress(&db_path, startup.sqlite()).map_err(map_sqlite_open_error)?,
    );
    startup.stage("recovery.prepare");
    let boot_recovery = sqlite
        .with_recovery_progress(startup.sqlite(), || {
            coop_server_runtime::EventSink::prepare_boot_recovery(&sqlite)
        })
        .map_err(|err| ServerCliError::Runtime { reason: err.to_string() })?;
    startup.stage("gateway.bind");
    let (listener, bound_port) = bind_listener(ip, opts.port, opts.allow_port_fallback).await?;
    let external = match binding::ExternalMcpBinding::bind(
        external_port, token, opts.mode == ServerCliMode::Desktop,
    ).await {
        Ok(binding) => binding,
        Err(err) => {
            let _ = sqlite.shutdown();
            return Err(err);
        }
    };
    startup.stage("secrets.open");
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

    startup.stage("gateway.build");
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

    startup.stage("providers.discover");
    let settings = state
        .ws_rpc
        .dispatcher
        .settings()
        .map(|store| store.snapshot())
        .unwrap_or_default();
    startup.stage("providers.start");
    if let Err(err) = shell.start_discovered_providers(&settings, secrets.as_ref(), state.mcp_router.as_ref()) {
        resources.drain();
        return Err(ServerCliError::Runtime { reason: err.to_string() });
    }
    let mut server_share = None;
    if opts.share {
        startup.stage("tailscale.share");
        match state.tailscale.enable_tracked_serve(bound_port).await {
            Ok((status, created)) => {
                if opts.mode == ServerCliMode::Server {
                    server_share = created;
                }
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
    let static_assets_dir = resolve_static_assets_dir(
        opts.static_assets_dir.as_deref(),
        std::env::current_exe().ok().as_deref(),
    );
    if let Some(ref assets_dir) = static_assets_dir {
        tracing::info!(dir = %assets_dir.display(), "serving web static assets");
    }
    startup.stage("gateway.serve");
    let router = GatewayRouter::build_with_static_assets(Arc::clone(&state), static_assets_dir);
    let (active, active_rx) = watch::channel(0);
    let (clients, _clients_rx) = watch::channel(0);
    let listener = connections::Observed(listener, active, clients);
    #[cfg(windows)]
    let managed = lease.is_some();
    #[cfg(not(windows))]
    let managed = false;
    let quit: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = {
        #[cfg(windows)]
        if let Some(lease) = lease {
            Box::pin(lease.supervise(
                Arc::clone(&shell),
                resources.pty_pool.clone(),
                _clients_rx,
                boot_recovery.clone(),
            ))
        } else {
            Box::pin(std::future::pending())
        }
        #[cfg(not(windows))]
        Box::pin(std::future::pending())
    };
    let (stop_tx, stop_rx) = watch::channel(false);
    let external_access = match external {
        Some(binding) => binding.install(
            environment_id.clone(), Arc::clone(&state), Arc::clone(&shell)
        ).await,
        None => None,
    };
    // Include gateway and MCP initialization in the startup write burst.
    // Drain it before serving clients and publishing ServerReady.
    if let Err(err) = resources.sqlite.finish_startup() {
        if external_access.is_some() {
            let _ = coop_server_gateway::external_mcp::control::shutdown(&state).await;
        }
        shell.shutdown_provider().await;
        resources.drain();
        if let Some(route) = server_share {
            let _ = state.tailscale.close_created_serve(route).await;
        }
        return Err(ServerCliError::Runtime { reason: err.to_string() });
    }
    let serve_task = shutdown::start(listener, router, stop_tx.clone(), async move {
        tokio::select! {
            () = shutdown_signal() => {},
            () = quit => {},
        }
    })
    .await;

    startup.stage("runtime.publish");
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

    // A detached desktop can disappear permanently, never use its stdout for liveness.
    let hb_task = (!managed).then(|| spawn_heartbeat_task(bound_port, Arc::clone(&state), active_rx, stop_rx));
    let recovery_task = boot_recovery.spawn_deferred_sweep(stop_tx.subscribe());
    let mobile_state = Arc::clone(&state);
    let mobile_restore = tokio::spawn(async move {
        if let Err(err) =
            coop_server_gateway::http_desktop_handlers::restore_mobile_access(&mobile_state).await
        {
            tracing::warn!(%err, "could not restore mobile access");
        }
    });
    let serve_result = shutdown::wait(serve_task, stop_tx.subscribe()).await;
    // Also stop external MCP if the main server exits before a shutdown signal.
    let _ = stop_tx.send(true);
    mobile_restore.abort();
    let _ = mobile_restore.await;
    // The CLI may take several seconds. Keep local shutdown independent of it.
    let share_cleanup = server_share.map(|route| {
        let tailscale = Arc::clone(&state.tailscale);
        tokio::spawn(async move { tailscale.close_created_serve(route).await })
    });
    if external_access.is_some()
        && let Err(err) = coop_server_gateway::external_mcp::control::shutdown(&state).await
    {
        tracing::warn!(%err, "could not shut down external MCP");
    }
    drop(external_access);

    shell.shutdown_provider().await;
    if let Err(err) = coop_server_gateway::http_desktop_handlers::shutdown_mobile_access(&state).await {
        tracing::warn!(%err, "could not close mobile access");
    }
    if let Some(task) = hb_task { let _ = task.await; }
    let _ = recovery_task.await;
    if !managed {
        emit_control_frame(&ControlFrame::Shutdown {
            pid: std::process::id(),
            reason: String::from("graceful"),
        });
    }
    resources.drain();
    if let Some(task) = share_cleanup {
        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::warn!(%err, "could not close server tailnet share"),
            Err(err) => tracing::warn!(%err, "server tailnet cleanup task failed"),
        }
    }
    if managed {
        // Still under the exclusive home transaction. No successor can publish yet.
        let _ = std::fs::remove_file(home_compat::server_runtime_json_path(&opts.home_dir));
    }
    serve_result.map_err(|err| ServerCliError::Io {
        op: "serve http gateway",
        source: err,
    })
}

mod control;
use control::{shutdown_signal, spawn_heartbeat_task};
