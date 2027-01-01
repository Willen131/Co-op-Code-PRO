//! Backend bootstrap and blocking profile I/O. All native window and controller ownership stays on the STA.
use super::*;
use coop_desktop::shutdown::ShutdownCoordinator;
use coop_desktop::tray_window::WindowBounds;

pub(super) struct Prepared {
    pub supervisor: BackendSupervisor,
    pub runtime_state: Arc<RwLock<DesktopRuntimeState>>,
    pub entry_origin: String,
    pub boot_snapshot: BootSnapshot,
    pub keyring: DesktopKeyringStore,
    pub initial_bounds: WindowBounds,
    pub has_gateway_assets: bool,
}

pub(super) fn worker_failed(error: tokio::task::JoinError) -> HostFailure {
    HostFailure::Desktop("Desktop startup worker failed.", error.to_string())
}

async fn cancel_ready(supervisor: &mut BackendSupervisor) -> Result<(), HostFailure> {
    #[cfg(windows)]
    let result = supervisor.cancel_startup().await;
    #[cfg(not(windows))]
    let result = supervisor.shutdown();
    result.map_err(|e| HostFailure::Desktop("Failed to stop local server.", e.to_string()))
}

pub(super) fn cancel(
    rt: &tokio::runtime::Runtime,
    mut supervisor: BackendSupervisor,
) -> Result<(), HostFailure> {
    rt.block_on(cancel_ready(&mut supervisor))
}

pub(super) async fn prepare(
    opts: HostLaunchOptions,
    paths: ResolvedBundlePaths,
    stop: Arc<ShutdownCoordinator>,
    progress: startup_pump::Progress,
) -> Result<Option<Prepared>, HostFailure> {
    let Some(server_bin) = paths.server_bin.clone() else {
        return Err(HostFailure::Backend(
            "Bundled coop-server executable was not found next to coop-desktop.exe.",
            format!("Searched directory: {}", paths.exe_dir.display()),
        ));
    };
    let has_gateway_assets = paths
        .assets_dir
        .as_ref()
        .is_some_and(|d| d.join("index.html").is_file());

    let preferred_port = match opts.port {
        Some(p) => p,
        None if paths.explicit_home => 0,
        None => DEFAULT_SERVER_PORT,
    };
    let mut sup_cfg =
        SupervisorConfig::localhost_default(server_bin, paths.home_dir.clone(), preferred_port);
    sup_cfg.allow_port_fallback = opts.port.is_none() || opts.port == Some(0);
    sup_cfg.explicit_home = paths.explicit_home;
    sup_cfg.static_assets_dir = paths.assets_dir.clone();
    sup_cfg.desktop_mobile_access = true;
    let mut supervisor = match tokio::task::spawn_blocking(move || BackendSupervisor::new(sup_cfg))
        .await
        .map_err(worker_failed)?
    {
        Ok(sup) => sup,
        Err(err) => {
            return Err(HostFailure::Backend(
                "Failed to initialize local server supervisor.",
                err.to_string(),
            ));
        }
    };
    let started = match supervisor
        .start_with_progress(
            STARTUP_IDLE_TIMEOUT,
            &stop,
            Some(&|stage, heavy| progress.record(stage, heavy)),
        )
        .await
    {
        Ok(info) => info,
        Err(err) => {
            return Err(HostFailure::Backend(
                "Failed to start local coop-server backend.",
                err.to_string(),
            ));
        }
    };

    let ip = started
        .host
        .parse::<IpAddr>()
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let addr = SocketAddr::new(ip, started.bound_port);
    let bootstrap_token = supervisor.session_bootstrap_token().to_owned();
    progress.record("auth.exchange", false);
    let bearer_token = tokio::select! {
        biased;
        _ = stop.stopped() => {
            cancel_ready(&mut supervisor).await?;
            return Ok(None);
        }
        token = exchange_desktop_bearer_token(addr, &bootstrap_token, Duration::from_secs(5)) => token,
    }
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

    let (mut boot_snapshot, keyring, initial_bounds) = tokio::task::spawn_blocking(move || {
        let mut boot_snapshot = BootSnapshot::for_platform(HostPlatform::current());
        boot_snapshot.zoom_factor = coop_desktop::window_bounds::load_zoom(&paths.home_dir);
        boot_snapshot.client_settings_json =
            std::fs::read_to_string(paths.home_dir.join("userdata/client-settings.json")).ok();
        let mut legacy_kv = extract_legacy_ui_local_storage(&paths.home_dir);
        let layout = coop_desktop::host_port::read_client_settings_file(
            &paths.home_dir.join("userdata/chat-layout.json"),
        );
        for key in ["coop.chat.sites.v3", "coop.chat.tabs.v1"] {
            if layout[key].is_array() {
                legacy_kv.insert(key.into(), layout[key].to_string());
            }
        }
        if !legacy_kv.is_empty() {
            tracing::info!(
                keys = legacy_kv.len(),
                "loaded legacy LevelDB UI allowlist keys"
            );
            boot_snapshot.legacy_local_storage = legacy_kv;
        }
        let initial_bounds = resolve_initial_window_bounds(&paths.home_dir);
        tracing::info!(?initial_bounds, "resolved initial desktop window bounds");
        let effective_app_id = effective_app_id(opts.app_id.clone(), opts.home_dir.as_deref());
        let keyring = DesktopKeyringStore::open_native(effective_app_id.as_deref());
        match import_legacy_connection_catalog(&paths.home_dir, &keyring) {
            Ok(true) => tracing::info!("imported legacy connection-catalog into OS keyring"),
            Ok(false) => {}
            Err(err) => tracing::warn!(%err, "skipped legacy connection-catalog import"),
        }
        (boot_snapshot, keyring, initial_bounds)
    })
    .await
    .map_err(worker_failed)?;
    if stop.is_stopping() {
        cancel_ready(&mut supervisor).await?;
        return Ok(None);
    }
    boot_snapshot.platform_origin = entry_origin.clone();
    boot_snapshot.local_environment_bootstraps = runtime_state.read().bootstraps_json();
    Ok(Some(Prepared {
        supervisor,
        runtime_state,
        entry_origin,
        boot_snapshot,
        keyring,
        initial_bounds,
        has_gateway_assets,
    }))
}
