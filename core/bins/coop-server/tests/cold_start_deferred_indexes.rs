//! Cold-start readiness (<500ms) and <200ms mid-index shutdown interrupt regression suite.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use coop_mcp::{McpOAuthEngine, McpServerRouter, McpSessionRegistry};
use coop_pty::PtySessionPool;
use coop_server_gateway::{
    AuthService, DefaultVoiceStreamBackend, DeviceHubProxy, GatewayRouter, GatewayState,
    LiveWsRpcConfig, LiveWsRpcDispatcher, MobileFilesConfig, MobileFilesService, OriginGuardConfig,
    ServerMode, TailscaleController, VoiceWsState, WsRpcHub, scoped_cookie_name,
};
use coop_server_runtime::{
    EventSink, SERVER_SIGNING_KEY_BYTES, SERVER_SIGNING_KEY_NAME, ServerSecretStore,
};
use coop_sqlite::{
    DeferredIndexPolicy, SqliteKernel,
    backup::{LARGE_DB_FAST_TAKEOVER_BYTES, TakeoverOptions},
};
use parking_lot::RwLock;
use rusqlite::Connection;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
static DISK_BENCH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const COVERING_INDEX_NAMES: &[&str] = &[
    "idx_outbox_active_cover",
    "idx_outbox_settled_prune_cover",
    "idx_outbox_thread_type_active_cover",
    "idx_orch_events_v2_command_seq",
    "idx_scheduled_tasks_running",
    "idx_scheduled_tasks_local_event",
    "idx_peer_links_fenced_exp",
    "idx_orch_events_v1_settlement_sweep",
    "idx_v2_messages_shell_latest",
    "idx_v2_messages_streaming",
    "idx_v2_threads_archived_updated",
    "idx_v2_runtime_req_pending_order",
    "idx_v2_plans_active_proposed",
    "idx_v2_provider_threads_root_order",
    "idx_v2_provider_sessions_thread_updated",
    "idx_v2_turn_items_thread_pturn_type",
    "idx_v2_subagents_thread_parent_origin_child",
    "idx_v2_provider_turns_thread_pt_ordinal",
    "idx_v2_checkpoints_thread_scope_ordinal",
    "idx_v2_recovery_runs",
    "idx_v2_recovery_run_attempts",
    "idx_v2_recovery_turn_items_compaction",
    "idx_v2_recovery_subagents_native",
    "idx_v2_recovery_outbox_transient",
    "idx_v2_recovery_provider_threads",
    "idx_v2_recovery_provider_sessions",
    "idx_v2_runs_pending_wake",
];

struct TempHome(PathBuf);

impl TempHome {
    fn new(tag: &str) -> std::io::Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "coop-cold-start-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("userdata"))?;
        Ok(Self(dir))
    }

    fn db_path(&self) -> PathBuf {
        self.0.join("userdata/statev2.sqlite")
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn drop_all_covering_indexes(db_path: &Path) -> TestResult {
    let conn = Connection::open(db_path)?;
    for name in COVERING_INDEX_NAMES {
        conn.execute_batch(&format!("DROP INDEX IF EXISTS {name};"))?;
    }
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    Ok(())
}

async fn http_get_json(
    addr: SocketAddr,
    path: &str,
    bearer: Option<&str>,
) -> TestResult<(u16, Value)> {
    let mut stream = TcpStream::connect(addr).await?;
    let auth_line = bearer.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{auth_line}Connection: close\r\n\r\n",
        addr.port()
    );
    stream.write_all(req.as_bytes()).await?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .ok_or("missing HTTP status")?
        .parse()?;
    Ok((status, serde_json::from_str(body.trim())?))
}

fn assemble_gateway(
    home: &Path,
    port: u16,
    sqlite: Arc<SqliteKernel>,
    secrets: Arc<ServerSecretStore>,
    token: &str,
    secret: &str,
) -> TestResult<(axum::Router, [Duration; 4])> {
    let start = Instant::now();
    let key = secrets.get_or_create_random(SERVER_SIGNING_KEY_NAME, SERVER_SIGNING_KEY_BYTES)?;
    let cookie = scoped_cookie_name(port, None);
    let auth = Arc::new(AuthService::new_with_bootstrap(
        Arc::clone(&sqlite),
        secrets,
        cookie.clone(),
        None,
        Some(token.to_owned()),
        Some(secret.to_owned()),
    )?);
    let origin_cfg = OriginGuardConfig {
        server_mode: ServerMode::Desktop,
        bind_host: "127.0.0.1".into(),
        bound_port: Some(port),
        ..OriginGuardConfig::default()
    };
    let mobile_files = Arc::new(MobileFilesService::new(MobileFilesConfig::default()));
    let rpc = Instant::now();
    let live_rpc = LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: "env-cold-test".into(),
            home_dir: home.to_path_buf(),
            cwd: home.display().to_string(),
            server_mode: ServerMode::Desktop,
            bind_host: "127.0.0.1".into(),
            cookie_name: cookie,
        },
        sqlite,
        PtySessionPool::default(),
    )
    .with_mobile_files(Arc::clone(&mobile_files));
    let voice = Instant::now();
    let speech = DefaultVoiceStreamBackend::new(home, live_rpc.settings_store())?;
    let rest = Instant::now();
    let ws_rpc = Arc::new(WsRpcHub::new(Arc::clone(&auth), Arc::new(live_rpc)));
    let ws_voice = Arc::new(VoiceWsState {
        auth: Arc::clone(&auth),
        backend: Arc::new(speech),
    });
    let state = Arc::new(GatewayState {
        environment_id: "env-cold-test".into(),
        server_port: port,
        origin_guard: Arc::new(RwLock::new(origin_cfg)),
        auth: Arc::clone(&auth),
        ws_rpc,
        ws_voice,
        device_hub: Arc::new(DeviceHubProxy::new(auth, None)),
        mobile_files,
        tailscale: Arc::new(TailscaleController::system()),
        mcp_oauth: Arc::new(McpOAuthEngine::new(key.expose_secret().to_vec(), false)),
        mcp_router: Some(Arc::new(McpServerRouter::new(McpSessionRegistry::new(
            "env-cold-test",
            format!("http://127.0.0.1:{port}/mcp"),
        )))),
        desktop_mobile_token: None,
        desktop_readiness_secret: Some(secret.to_owned()),
        mobile_enabled: Arc::new(RwLock::new(false)),
    });
    let router = GatewayRouter::build(state);
    Ok((
        router,
        [rpc - start, voice - rpc, rest - voice, rest.elapsed()],
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_covering_index_cold_start_ready_under_500ms_and_interrupts_under_200ms() -> TestResult
{
    let _bench_guard = DISK_BENCH_LOCK.lock().await;
    let home = TempHome::new("chain")?;
    let db_path = home.db_path();
    let secrets = Arc::new(ServerSecretStore::new(home.0.join("userdata/secrets"))?);
    let boot_token = "tok_cold_start_bootstrap_test";
    let boot_secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    {
        let seed = Arc::new(SqliteKernel::open(&db_path)?);
        let _ = AuthService::new_with_bootstrap(
            Arc::clone(&seed),
            Arc::clone(&secrets),
            "coop_seed",
            None,
            Some(boot_token.into()),
            Some(boot_secret.into()),
        )?;
        let blob = "x".repeat(320);
        seed.submit_write(move |tx| {
            tx.execute_batch(&format!(
                "WITH RECURSIVE cnt(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM cnt WHERE n < 180000) \
                 INSERT INTO orchestration_events(\
                   event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, \
                   actor_kind, command_id, application_event_version, payload_json, metadata_json\
                 ) \
                 SELECT 'ev_'||n, 'thread', 'thr_'||(n % 64), n, 'turn-item.updated', \
                        '2026-12-25T00:00:00Z', 'system', 'cmd_'||n, 2, '{{\"pad\":\"{blob}\"}}', '{{}}' \
                 FROM cnt;"
            ))?;
            Ok(())
        })?;
        seed.shutdown()?;
    }
    drop_all_covering_indexes(&db_path)?;

    let index_steps = Arc::new(AtomicUsize::new(0));
    let steps_probe = Arc::clone(&index_steps);
    let slow_policy = DeferredIndexPolicy {
        startup_delay: Duration::from_secs(3),
        write_quiet_delay: Duration::from_millis(250),
        on_step_start: Some(Arc::new(move |_| {
            steps_probe.fetch_add(1, Ordering::SeqCst);
            // sleep-ok: simulates slow CREATE INDEX step if background worker ever ran during cold start
            std::thread::sleep(Duration::from_secs(2));
        })),
    };

    let t0 = Instant::now();
    let sqlite = Arc::new(SqliteKernel::open_with_deferred_index_policy(
        &db_path,
        TakeoverOptions { large_db_bytes: 1 },
        slow_policy,
    )?);
    let opened = Instant::now();
    let boot_recovery = EventSink::prepare_boot_recovery(&sqlite)?;
    let recovered = Instant::now();
    assert_eq!(
        boot_recovery.mode(),
        coop_server_runtime::event_sink::BootRecoveryMode::DeferredWatermark
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (router, [setup, rpc, voice, routing]) = assemble_gateway(
        &home.0,
        addr.port(),
        Arc::clone(&sqlite),
        Arc::clone(&secrets),
        boot_token,
        boot_secret,
    )?;
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let srv = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stop_rx.changed().await;
        })
        .await
    });
    tokio::task::yield_now().await;
    let request = Instant::now();
    let (status, body) = http_get_json(addr, "/api/auth/session", Some(boot_token)).await?;
    let ready_elapsed = t0.elapsed();
    eprintln!(
        "chain open={:?} recovery={:?} setup={setup:?} rpc={rpc:?} voice={voice:?} \
         routing={routing:?} auth={:?} total={ready_elapsed:?}",
        opened - t0,
        recovered - opened,
        ready_elapsed - (request - t0),
    );
    assert_eq!(status, 200);
    assert_eq!(body["authenticated"], true);
    assert!(
        ready_elapsed < Duration::from_millis(500),
        "cold-start full chain took {ready_elapsed:?} (>= 500ms)"
    );
    assert_eq!(index_steps.load(Ordering::SeqCst), 0);
    assert_eq!(
        sqlite.deferred_indexes_remaining(),
        COVERING_INDEX_NAMES.len()
    );
    let _ = stop_tx.send(true);
    let _ = srv.await;
    sqlite.shutdown()?;

    // Phase B: interrupt mid-CREATE INDEX on the 180,000-row orchestration_events table in < 200ms.
    // Pre-create the 3 empty-table outbox indexes so idx_orch_events_v2_command_seq is step #1
    // (measuring true mid-scan CREATE INDEX interruption rather than prior-index WAL close fsync).
    {
        let prep = Connection::open(&db_path)?;
        prep.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_outbox_active_cover ON orchestration_v2_effect_outbox(status, thread_id, effect_type, available_at, created_at, completed_at, attempt_count, lease_owner, lease_expires_at, effect_id) WHERE status IN ('pending', 'running'); \
             CREATE INDEX IF NOT EXISTS idx_outbox_settled_prune_cover ON orchestration_v2_effect_outbox(status, completed_at, created_at, effect_id, effect_type) WHERE status IN ('succeeded', 'cancelled'); \
             CREATE INDEX IF NOT EXISTS idx_outbox_thread_type_active_cover ON orchestration_v2_effect_outbox(thread_id, effect_type, status, effect_id) WHERE status IN ('pending', 'running'); \
             PRAGMA wal_checkpoint(TRUNCATE);",
        )?;
    }
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let interrupt_policy = DeferredIndexPolicy {
        startup_delay: Duration::from_millis(5),
        write_quiet_delay: Duration::from_millis(5),
        on_step_start: Some(Arc::new(move |name| {
            if name == "idx_orch_events_v2_command_seq" {
                let _ = entered_tx.try_send(());
            }
        })),
    };
    let sqlite = SqliteKernel::open_with_deferred_index_policy(
        &db_path,
        TakeoverOptions { large_db_bytes: 1 },
        interrupt_policy,
    )?;
    entered_rx.recv_timeout(Duration::from_secs(5))?;
    // sleep-ok: lets SQLite enter CREATE INDEX execution immediately after on_step_start callback
    std::thread::sleep(Duration::from_millis(5));
    let t_shutdown = Instant::now();
    sqlite.shutdown()?;
    let shutdown_elapsed = t_shutdown.elapsed();
    eprintln!("interrupt={shutdown_elapsed:?}");
    assert!(
        shutdown_elapsed < Duration::from_millis(200),
        "shutdown during large CREATE INDEX took {shutdown_elapsed:?} (>= 200ms)"
    );

    {
        let check_conn = Connection::open(&db_path)?;
        let integrity: String = check_conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        assert_eq!(integrity, "ok");
    }

    // Phase C: reopening resumes and completes all remaining covering indexes cleanly.
    let resumed = SqliteKernel::open_with_options(&db_path, TakeoverOptions { large_db_bytes: 1 })?;
    assert!(resumed.deferred_indexes_remaining() > 0);
    let built = resumed.flush_deferred_indexes()?;
    assert!(built > 0);
    assert_eq!(resumed.deferred_indexes_remaining(), 0);
    resumed.read(|conn| {
        for name in COVERING_INDEX_NAMES {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?1)",
                [name],
                |r| r.get(0),
            )?;
            assert!(exists, "missing covering index `{name}` after resume");
        }
        Ok(())
    })?;
    resumed.shutdown()?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subprocess_coop_server_large_db_without_covering_indexes_ready_under_500ms() -> TestResult
{
    let _bench_guard = DISK_BENCH_LOCK.lock().await;
    let home = TempHome::new("subproc")?;
    let db_path = home.db_path();
    let boot_token = "tok_subproc_cold_start";
    let boot_secret = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    {
        let secrets = Arc::new(ServerSecretStore::new(home.0.join("userdata/secrets"))?);
        let seed = Arc::new(SqliteKernel::open(&db_path)?);
        let _ = AuthService::new_with_bootstrap(
            Arc::clone(&seed),
            secrets,
            "coop_seed",
            None,
            Some(boot_token.into()),
            Some(boot_secret.into()),
        )?;
        seed.shutdown()?;
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(&format!(
            "PRAGMA synchronous = OFF; \
             PRAGMA journal_mode = OFF; \
             PRAGMA auto_vacuum = NONE; \
             CREATE TABLE IF NOT EXISTS _cold_ballast(b BLOB); \
             INSERT INTO _cold_ballast VALUES(zeroblob({})); \
             PRAGMA journal_mode = WAL;",
            LARGE_DB_FAST_TAKEOVER_BYTES + 4 * 1024 * 1024
        ))?;
        drop(conn);
        SqliteKernel::open(&db_path)?.shutdown()?;
    }
    drop_all_covering_indexes(&db_path)?;
    assert!(std::fs::metadata(&db_path)?.len() >= LARGE_DB_FAST_TAKEOVER_BYTES);

    let bootstrap = serde_json::json!({
        "mode": "desktop",
        "noBrowser": true,
        "port": 0,
        "allowPortFallback": true,
        "coopHome": home.0,
        "host": "127.0.0.1",
        "desktopBootstrapToken": boot_token,
        "desktopBootstrapSecret": boot_secret,
        "desktopReadinessSecret": boot_secret,
    });

    // Stage binary on native temp filesystem (avoids 9P DrvFS execve page-fault latency under WSL2)
    // and pre-fault the OS loader cache before timing DB cold start.
    let server_bin = if cfg!(unix) {
        let local_bin = home.0.join("coop-server-bin");
        std::fs::copy(env!("CARGO_BIN_EXE_coop-server"), &local_bin)?;
        local_bin
    } else {
        PathBuf::from(env!("CARGO_BIN_EXE_coop-server"))
    };
    let _ = tokio::process::Command::new(&server_bin)
        .arg("--version")
        .arg("--home-dir")
        .arg(&home.0)
        .output()
        .await?;

    let t0 = Instant::now();
    let mut cmd = tokio::process::Command::new(&server_bin);
    cmd.args([
        "serve",
        "--mode",
        "desktop",
        "--port",
        "0",
        "--allow-port-fallback",
        "--no-seed",
        "--bootstrap-fd",
        "0",
    ])
    .arg("--home-dir")
    .arg(&home.0)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    #[cfg(unix)]
    cmd.env("PATH", "/usr/bin:/bin");
    let mut child = cmd.spawn()?;
    let spawned = Instant::now();
    if let Some(mut stdin) = child.stdin.take() {
        let mut line = bootstrap.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes()).await?;
        drop(stdin);
    }
    let stdout = child.stdout.take().ok_or("missing child stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    let mut bound_port = None;
    while let Some(line) = tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await?? {
        if let Ok(v) = serde_json::from_str::<Value>(&line)
            && v["type"] == "serverReady"
        {
            bound_port = v["port"].as_u64().and_then(|p| u16::try_from(p).ok());
            break;
        }
    }
    let port = bound_port.ok_or("coop-server did not emit ready frame")?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let request = Instant::now();
    let (status, body) = http_get_json(addr, "/api/auth/session", Some(boot_token)).await?;
    let total_ready = t0.elapsed();
    eprintln!(
        "subprocess spawn={:?} server_ready={:?} auth={:?} total={total_ready:?}",
        spawned - t0,
        request - spawned,
        total_ready - (request - t0),
    );
    let _ = child.kill().await;
    let _ = child.wait().await;

    assert_eq!(status, 200);
    assert_eq!(body["authenticated"], true);
    assert!(
        total_ready < Duration::from_millis(500),
        "coop-server subprocess ServerReady + /api/auth/session took {total_ready:?} (>= 500ms)"
    );
    Ok(())
}
