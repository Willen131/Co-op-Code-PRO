//! Focused unit tests for `coop-server` CLI parsing, bootstrap NDJSON, doctor, pair, and service generation.

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cli::{
    BootstrapEnvelope, BootstrapFd, CliCommand, ControlFrame, DEFAULT_HOST, DEFAULT_PORT,
    EXIT_CODE_STATE_DIR_OWNED, HEARTBEAT_INTERVAL_SECS, ServerCliMode, ServiceAction,
    ServiceOptions, db_path_for, parse_args, render_systemd_user_unit, render_windows_schtasks_xml,
    service_action_commands,
};
use crate::commands::{
    encode_utf16le_with_bom, read_bootstrap_from_reader, run_doctor, run_pair, run_service,
};
use crate::{
    apply_bootstrap, bind_listener, build_gateway_state, cli::DoctorOptions, cli::PairOptions,
    resolve_static_assets_dir,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_home(label: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "coop-server-test-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn serve_defaults_strictly_to_loopback() -> Result<(), Box<dyn std::error::Error>> {
    let cmd = parse_args(&[]).map_err(std::io::Error::other)?;
    let CliCommand::Serve(opts) = cmd else {
        return Err("expected Serve command".into());
    };
    assert_eq!(opts.host, DEFAULT_HOST);
    assert!(opts.home_dir.as_os_str().is_empty(), "resolve the default home only after bootstrap");
    assert_eq!(opts.host, "127.0.0.1");
    assert_eq!(opts.port, DEFAULT_PORT);
    assert_eq!(opts.mode, ServerCliMode::Server);
    assert!(!opts.share);
    assert!(!opts.no_seed);
    assert_eq!(opts.bootstrap_fd, None);
    assert_eq!(HEARTBEAT_INTERVAL_SECS, 15);
    Ok(())
}

#[test]
fn serve_parses_all_supported_flags() -> Result<(), Box<dyn std::error::Error>> {
    let cmd = parse_args(&[
        "serve",
        "--home-dir",
        "/tmp/coop-test",
        "--host",
        "::1",
        "--port",
        "4455",
        "--share",
        "--no-seed",
        "--mode",
        "desktop",
        "--bootstrap-fd",
        "3",
    ])
    .map_err(std::io::Error::other)?;
    let CliCommand::Serve(opts) = cmd else {
        return Err("expected Serve command".into());
    };
    assert_eq!(opts.home_dir, PathBuf::from("/tmp/coop-test"));
    assert_eq!(opts.host, "::1");
    assert_eq!(opts.port, 4455);
    assert!(opts.share);
    assert!(opts.no_seed);
    assert_eq!(opts.mode, ServerCliMode::Desktop);
    assert_eq!(opts.bootstrap_fd, Some(BootstrapFd::Fd3));
    Ok(())
}

#[test]
fn serve_rejects_invalid_bootstrap_fd_host_and_mode() {
    assert!(parse_args(&["--bootstrap-fd", "4"]).is_err());
    assert!(parse_args(&["--host", "not-an-ip"]).is_err());
    assert!(parse_args(&["--mode", "gui"]).is_err());
    assert!(parse_args(&["--port", "99999"]).is_err());
    assert!(parse_args(&["unknown-cmd"]).is_err());
}

#[test]
fn bootstrap_envelope_and_control_frames_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(EXIT_CODE_STATE_DIR_OWNED, 78);
    let raw = r#"{"mode":"desktop","noBrowser":true,"port":4888,"coopHome":"/var/coop","host":"127.0.0.1","desktopBootstrapToken":"tok","desktopBootstrapSecret":"sec","desktopMobileAccess":false,"tailscaleServeEnabled":true}"#;
    let env = BootstrapEnvelope::parse_ndjson_line(raw).map_err(std::io::Error::other)?;
    assert_eq!(env.port, 4888);
    assert!(!env.startup_progress);
    assert!(env.tailscale_serve_enabled);
    assert_eq!(env.effective_readiness_secret(), Some("sec"));

    let optional_raw = r#"{"mode":"desktop","port":4999,"host":"127.0.0.1","desktopBootstrapToken":"tok2","desktopReadinessSecret":"rsec"}"#;
    let opt_env =
        BootstrapEnvelope::parse_ndjson_line(optional_raw).map_err(std::io::Error::other)?;
    assert_eq!(opt_env.coop_home, None);
    assert_eq!(opt_env.desktop_bootstrap_secret, None);
    assert_eq!(opt_env.effective_readiness_secret(), Some("rsec"));

    let CliCommand::Serve(mut opts) =
        parse_args(&["--home-dir", "/keep/home"]).map_err(std::io::Error::other)?
    else {
        return Err("expected Serve".into());
    };
    apply_bootstrap(&mut opts, &opt_env);
    assert_eq!(opts.home_dir, PathBuf::from("/keep/home"));
    assert_eq!(opts.port, 4999);

    apply_bootstrap(&mut opts, &env);
    assert_eq!(opts.port, 4888);
    assert_eq!(opts.mode, ServerCliMode::Desktop);
    assert!(opts.share);
    assert_eq!(opts.home_dir, PathBuf::from("/var/coop"));

    let home = temp_home("mcp-router")?;
    let db = db_path_for(&home);
    if let Some(p) = db.parent() {
        fs::create_dir_all(p)?;
    }
    let sqlite = std::sync::Arc::new(coop_sqlite::SqliteKernel::open(&db)?);
    let secrets = std::sync::Arc::new(coop_server_runtime::ServerSecretStore::new(
        crate::cli::secrets_dir_for(&home),
    )?);
    opts.home_dir = home.clone();
    let (_, gw, _) = build_gateway_state(
        &opts,
        Some(&env),
        4888,
        std::sync::Arc::clone(&sqlite),
        secrets,
        coop_pty::PtySessionPool::default(),
    )?;
    assert_eq!(gw.auth.cookie_name(), "coop_session_4888");
    assert!(gw.mcp_router.is_some());
    assert_eq!(gw.desktop_readiness_secret.as_deref(), Some("sec"));
    drop(gw);
    sqlite.shutdown()?;
    let _ = fs::remove_dir_all(&home);

    let ready = ControlFrame::ServerReady {
        port: 4888,
        host: String::from("127.0.0.1"),
        environment_id: String::from("env-1"),
        mode: String::from("desktop"),
    };
    let ready_line = ready.encode_ndjson().map_err(std::io::Error::other)?;
    assert!(ready_line.ends_with('\n'));
    assert!(ready_line.contains("\"type\":\"serverReady\""));
    assert!(ready_line.contains("\"port\":4888"));

    let hb = ControlFrame::Heartbeat {
        pid: 42,
        port: 4888,
        seq: 3,
        active_sessions: 2,
        ts_unix_secs: 1_700_000_000,
    };
    let hb_line = hb.encode_ndjson().map_err(std::io::Error::other)?;
    assert!(hb_line.contains("\"type\":\"heartbeat\""));
    assert!(hb_line.contains("\"seq\":3"));
    Ok(())
}

#[test]
fn pair_and_doctor_work_against_temp_database() -> Result<(), Box<dyn std::error::Error>> {
    let home = temp_home("pair-doctor")?;
    let missing_report = run_doctor(&DoctorOptions {
        home_dir: home.clone(),
        fix: false,
    })?;
    assert!(!missing_report.exists);
    assert!(!missing_report.lock_held_by_other);
    assert!(missing_report.integrity_ok);

    let pair = run_pair(&PairOptions {
        home_dir: home.clone(),
        host: String::from("127.0.0.1"),
        port: 3773,
        ttl_secs: 120,
        label: Some(String::from("unit-test")),
        scopes: vec![
            String::from("orchestration:read"),
            String::from("orchestration:operate"),
        ],
    })?;
    assert!(pair.id.starts_with("pair_"));
    assert!(!pair.credential.is_empty());
    assert_eq!(
        pair.pairing_url,
        format!("http://127.0.0.1:3773/#token={}", pair.credential)
    );

    let report = run_doctor(&DoctorOptions {
        home_dir: home.clone(),
        fix: true,
    })?;
    assert!(report.exists);
    assert!(!report.lock_held_by_other);
    assert!(report.integrity_ok);
    assert_eq!(report.foreign_key_violations, 0);

    let legacy_owner = coop_sqlite::owner_lock::SqliteOwnerLock::acquire(&home.join("userdata"))?;
    let blocked = run_doctor(&DoctorOptions { home_dir: home.clone(), fix: true })?;
    assert!(blocked.lock_held_by_other);
    assert_eq!(blocked.vacuumed_pages, 0);
    assert!(matches!(crate::commands::acquire_owner(&home), Err(crate::ServerCliError::StateDirOwned)));
    drop(legacy_owner);

    let db_path = db_path_for(&home);
    let mut lock_os = db_path.as_os_str().to_owned();
    lock_os.push(".rust.lock");
    let lock_file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_os)?;
    lock_file.try_lock()?;
    let locked_report = run_doctor(&DoctorOptions {
        home_dir: home.clone(),
        fix: false,
    })?;
    assert!(locked_report.lock_held_by_other);
    assert!(!locked_report.integrity_ok);
    drop(lock_file);

    let _ = fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn service_subcommands_generate_safe_units_and_commands() -> Result<(), Box<dyn std::error::Error>>
{
    for action in ["install", "uninstall", "start", "stop", "status"] {
        let cmd = parse_args(&["service", action, "--dry-run"]).map_err(std::io::Error::other)?;
        assert!(matches!(cmd, CliCommand::Service(_)));
    }
    assert!(parse_args(&["service", "restart-rogue"]).is_err());

    let home = temp_home("service-dry-run")?;
    let opts = ServiceOptions {
        action: ServiceAction::Install,
        home_dir: home.clone(),
        host: String::from("127.0.0.1"),
        port: 4000,
        program_path: Some(PathBuf::from("/opt/coop/coop-server")),
        dry_run: true,
    };
    let systemd = render_systemd_user_unit(&PathBuf::from("/opt/coop/coop-server"), &opts);
    assert!(systemd.contains("KillMode=control-group"));
    assert!(systemd.contains("--host 127.0.0.1 --port 4000 --mode server"));

    let xml =
        render_windows_schtasks_xml(&PathBuf::from(r"C:\Co-op & Test\coop-server.exe"), &opts);
    assert!(xml.contains("C:\\Co-op &amp; Test\\coop-server.exe"));
    let bom = encode_utf16le_with_bom(&xml);
    assert_eq!(&bom[0..2], &[0xFF, 0xFE]);

    let linux_cmds = service_action_commands(
        ServiceAction::Install,
        &PathBuf::from("/tmp/coop-server.service"),
        false,
    );
    assert_eq!(linux_cmds[0][0], "systemctl");
    let win_cmds = service_action_commands(
        ServiceAction::Status,
        &PathBuf::from(r"C:\coop\coop-server-task.xml"),
        true,
    );
    assert_eq!(win_cmds[0][0], "schtasks");

    let out = run_service(&opts)?;
    assert!(!out.wrote_unit);
    assert!(out.dry_run);
    assert!(!PathBuf::from(&out.unit_path).exists());

    let _ = fs::remove_dir_all(&home);
    Ok(())
}

#[test]
fn bootstrap_stdin_reader_defaults_and_static_assets_autodiscovery()
-> Result<(), Box<dyn std::error::Error>> {
    let payload = "\u{feff}{\"mode\":\"desktop\",\"port\":3773,\"allowPortFallback\":true,\"staticAssetsDir\":\"/srv/web\",\"host\":\"127.0.0.1\",\"desktopBootstrapToken\":\"tok\",\"desktopBootstrapSecret\":\"sec\"}\r\n";
    let mut cursor = std::io::Cursor::new(payload.as_bytes());
    let env = read_bootstrap_from_reader(&mut cursor, "test stdin")?
        .ok_or("expected bootstrap envelope")?;
    assert!(env.allow_port_fallback);
    assert_eq!(env.static_assets_dir.as_deref(), Some("/srv/web"));
    assert!(!env.desktop_mobile_access);

    let CliCommand::Serve(mut opts) = parse_args(&[]).map_err(std::io::Error::other)? else {
        return Err("expected Serve".into());
    };
    apply_bootstrap(&mut opts, &env);
    assert!(opts.allow_port_fallback);
    assert_eq!(opts.static_assets_dir, Some(PathBuf::from("/srv/web")));

    let root = temp_home("exe-static")?;
    let exe = root.join("coop-server.exe");
    assert_eq!(resolve_static_assets_dir(None, Some(&exe)), None);
    let web_dir = root.join("resources").join("web");
    fs::create_dir_all(&web_dir)?;
    assert_eq!(
        resolve_static_assets_dir(None, Some(&exe)),
        Some(web_dir.clone())
    );
    let explicit = root.join("custom");
    assert_eq!(
        resolve_static_assets_dir(Some(&explicit), Some(&exe)),
        Some(explicit)
    );
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[tokio::test]
async fn bind_listener_falls_back_to_ephemeral_port_when_occupied()
-> Result<(), Box<dyn std::error::Error>> {
    let ip: std::net::IpAddr = "127.0.0.1".parse()?;
    let occupied = tokio::net::TcpListener::bind((ip, 0)).await?;
    let occupied_port = occupied.local_addr()?.port();

    assert!(bind_listener(ip, occupied_port, false).await.is_err());

    let (_fallback_listener, bound_port) = bind_listener(ip, occupied_port, true).await?;
    assert_ne!(bound_port, 0);
    assert_ne!(bound_port, occupied_port);
    drop(occupied);
    Ok(())
}

#[test]
fn home_compat_windows_adoption_env_id_and_legacy_paths() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::home_compat::{
        HomeEnvSnapshot, desktop_host_scope_path, ensure_desktop_host_scope,
        load_or_create_environment_id, resolve_default_home_dir_from, server_runtime_json_path,
        write_server_runtime_json,
    };

    let root = temp_home("home-compat")?;
    let user_profile = root.join("profile");
    let local_app_data = root.join("localappdata");
    let pro_home = user_profile.join(".coop-code");
    let legacy_home = local_app_data.join("CoopCodeOffline");
    fs::create_dir_all(pro_home.join("userdata"))?;
    fs::create_dir_all(legacy_home.join("userdata"))?;
    // Seed empty DB in ~/.coop-code and real project row in CoopCodeOffline
    let empty_db = coop_sqlite::SqliteKernel::open(&pro_home.join("userdata/statev2.sqlite"))?;
    empty_db.shutdown()?;
    let legacy_db = coop_sqlite::SqliteKernel::open(&legacy_home.join("userdata/statev2.sqlite"))?;
    legacy_db.submit_write(|tx| {
        tx.execute(
            "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json, created_at, updated_at) \
             VALUES ('p1', 'Legacy', '/ws', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )?;
        Ok(())
    })?;
    legacy_db.shutdown()?;

    let env_win = HomeEnvSnapshot {
        is_windows: true,
        coop_code_home: None,
        user_profile: Some(user_profile.clone()),
        home: None,
        local_app_data: Some(local_app_data.clone()),
        app_data: None,
    };
    assert_eq!(resolve_default_home_dir_from(&env_win), legacy_home);

    // Explicit COOP_CODE_HOME always wins
    let explicit = root.join("explicit");
    let env_explicit = HomeEnvSnapshot {
        coop_code_home: Some(explicit.clone()),
        ..env_win.clone()
    };
    assert_eq!(resolve_default_home_dir_from(&env_explicit), explicit);

    // Environment-id: userdata/environment-id wins over secrets/coop.environment.id.bin
    let secrets_legacy =
        coop_server_runtime::ServerSecretStore::new(legacy_home.join("userdata/secrets"))?;
    fs::write(
        legacy_home.join("userdata/environment-id"),
        "env-legacy-verbatim-123\n",
    )?;
    assert_eq!(
        load_or_create_environment_id(&legacy_home, &secrets_legacy)?,
        "env-legacy-verbatim-123"
    );

    // Fresh home generates secret and mirrors userdata/environment-id
    let fresh = root.join("fresh");
    let secrets_fresh =
        coop_server_runtime::ServerSecretStore::new(fresh.join("userdata/secrets"))?;
    let generated = load_or_create_environment_id(&fresh, &secrets_fresh)?;
    assert!(generated.starts_with("env-"));
    assert_eq!(
        fs::read_to_string(fresh.join("userdata/environment-id"))?.trim(),
        generated
    );

    // server-runtime.json and desktop-host-scope live under <homeDir>/userdata/
    assert_eq!(
        server_runtime_json_path(&fresh),
        fresh.join("userdata").join("server-runtime.json")
    );
    assert_eq!(
        desktop_host_scope_path(&fresh),
        fresh.join("userdata").join("desktop-host-scope")
    );
    let scope = ensure_desktop_host_scope(&fresh)?;
    assert_eq!(scope.len(), 32);
    write_server_runtime_json(&fresh, "127.0.0.1", 3773, &generated, "desktop");
    assert!(server_runtime_json_path(&fresh).is_file());

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn empty_explicit_home_cannot_trigger_default_adoption() {
    for flag in ["--home-dir", "--base-dir"] {
        for args in [vec!["serve"], vec!["pair"], vec!["doctor"], vec!["service", "status"]] {
            let mut argv = args;
            argv.extend([flag, ""]);
            assert!(parse_args(&argv).is_err());
        }
    }
}
