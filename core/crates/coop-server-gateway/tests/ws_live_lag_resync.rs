//! Integration tests proving lagged config and shell subscriptions push authoritative snapshots.
//! Isolated temp_dir home with automatic cleanup; deterministic overflow without sleeps or private APIs.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use coop_server_gateway::auth::{
    AuthenticatedSession, random_hex, scoped_cookie_name, unix_now_secs,
};
use coop_server_gateway::auth_schema::AUTH_ADMIN_CLIENT_SCOPES;
use coop_server_gateway::origin_guard::ServerMode;
use coop_server_gateway::ws_rpc::{WsRpcDispatcher, WsRpcOutcome};
use coop_server_gateway::{LiveWsRpcConfig, LiveWsRpcDispatcher};
use coop_server_runtime::coop_pty::PtySessionPool;
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::timeout;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const RECV_TIMEOUT: Duration = Duration::from_secs(5);
const CONFIG_LAG_UPDATES: usize = 85;
const SHELL_LAG_UPDATES: usize = 275;

struct TempHome(PathBuf);

impl TempHome {
    fn new(tag: &str) -> TestResult<Self> {
        let base = std::env::temp_dir();
        #[cfg(unix)]
        let base = std::fs::canonicalize(&base).unwrap_or(base);
        let dir = base.join(format!("coop-ws-lag-{tag}-{}", random_hex(12)));
        std::fs::create_dir_all(dir.join("userdata").join("themes"))?;
        Ok(Self(dir))
    }

    fn userdata(&self) -> PathBuf {
        self.0.join("userdata")
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn admin_session() -> AuthenticatedSession {
    AuthenticatedSession {
        session_id: String::from("sess_lag_resync"),
        subject: String::from("desktop-local"),
        scopes: AUTH_ADMIN_CLIENT_SCOPES
            .iter()
            .map(|scope| (*scope).to_owned())
            .collect(),
        method: String::from("bearer-access-token"),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: unix_now_secs() + 3_600,
        renewable: false,
    }
}

fn build_dispatcher(
    home: &TempHome,
    env_id: &str,
) -> TestResult<(Arc<SqliteKernel>, LiveWsRpcDispatcher)> {
    let sqlite = Arc::new(SqliteKernel::open(&home.userdata().join("statev2.sqlite"))?);
    let dispatcher = LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: env_id.to_owned(),
            home_dir: home.0.clone(),
            cwd: home.0.display().to_string(),
            server_mode: ServerMode::Desktop,
            bind_host: String::from("127.0.0.1"),
            cookie_name: scoped_cookie_name(18099, Some(env_id)),
        },
        Arc::clone(&sqlite),
        PtySessionPool::default(),
    );
    Ok((sqlite, dispatcher))
}

async fn recv_frame(rx: &mut mpsc::Receiver<Value>) -> TestResult<Value> {
    timeout(RECV_TIMEOUT, rx.recv())
        .await
        .map_err(|_| "timed out waiting for live stream frame")?
        .ok_or_else(|| "live stream closed unexpectedly".into())
}

fn expect_live_stream(
    outcome: WsRpcOutcome,
) -> TestResult<(Vec<Value>, mpsc::Receiver<Value>, bool)> {
    match outcome {
        WsRpcOutcome::LiveStream {
            initial_chunks,
            rx,
            is_terminal,
        } => Ok((initial_chunks, rx, is_terminal)),
        other => Err(format!("expected LiveStream outcome, got {other:?}").into()),
    }
}

#[tokio::test]
async fn server_config_subscription_lag_pushes_authoritative_snapshot() -> TestResult {
    let home = TempHome::new("config")?;
    let themes_dir = home.userdata().join("themes");
    std::fs::write(
        themes_dir.join("initial.json"),
        r##"{"name":"Initial","appearance":"dark","canvas":"#111111","accent":"#222222"}"##,
    )?;

    let (sqlite, dispatcher) = build_dispatcher(&home, "env-config-lag")?;
    let session = admin_session();

    let (initial, mut rx, is_terminal) = expect_live_stream(
        dispatcher
            .dispatch(
                "subscribeServerConfig",
                json!({ "environmentThemes": true }),
                &session,
            )
            .await?,
    )?;
    assert!(!is_terminal);
    assert_eq!(initial.len(), 2);
    assert_eq!(initial[0]["version"], 1);
    assert_eq!(initial[0]["type"], "snapshot");
    assert_eq!(initial[0]["config"]["settings"]["branchNamePrefix"], "coop");
    assert_eq!(initial[1]["type"], "environmentThemesUpdated");

    // Write a new theme before bursting settings so any lag-triggered snapshot must pick it up.
    std::fs::write(
        themes_dir.join("after-lag.json"),
        r##"{"name":"After Lag","appearance":"light","canvas":"#ffffff","accent":"#0055ff"}"##,
    )?;

    // Backpressure mpsc(8) + 1 in-flight and overflow broadcast(64) deterministically.
    for i in 1..=CONFIG_LAG_UPDATES {
        let prefix = format!("lag-{i}");
        let outcome = dispatcher
            .dispatch(
                "server.updateSettings",
                json!({ "patch": { "branchNamePrefix": prefix } }),
                &session,
            )
            .await?;
        let WsRpcOutcome::Unary(updated) = outcome else {
            return Err("expected Unary outcome for server.updateSettings".into());
        };
        assert_eq!(updated["branchNamePrefix"], format!("lag-{i}"));
    }

    let final_prefix = format!("lag-{CONFIG_LAG_UPDATES}");
    let mut saw_resync_snapshot = false;
    let mut saw_resync_themes = false;
    let mut observed_prefix = String::new();
    for _ in 0..=CONFIG_LAG_UPDATES + 16 {
        let frame = recv_frame(&mut rx).await?;
        match frame["type"].as_str() {
            Some("snapshot") => {
                assert_eq!(frame["version"], 1);
                saw_resync_snapshot = true;
                observed_prefix = frame["config"]["settings"]["branchNamePrefix"]
                    .as_str()
                    .ok_or("missing branchNamePrefix in resync snapshot")?
                    .to_owned();
                let themes_frame = recv_frame(&mut rx).await?;
                assert_eq!(themes_frame["version"], 1);
                assert_eq!(themes_frame["type"], "environmentThemesUpdated");
                let themes = themes_frame["payload"]["themes"]
                    .as_array()
                    .ok_or("missing themes array after config lag resync")?;
                assert!(themes.iter().any(|t| t["id"] == "initial"));
                assert!(themes.iter().any(|t| t["id"] == "after-lag"));
                saw_resync_themes = true;
            }
            Some("settingsUpdated") => {
                observed_prefix = frame["payload"]["settings"]["branchNamePrefix"]
                    .as_str()
                    .ok_or("missing branchNamePrefix in settingsUpdated")?
                    .to_owned();
            }
            other => return Err(format!("unexpected config stream event: {other:?}").into()),
        }
        if observed_prefix == final_prefix && saw_resync_themes {
            break;
        }
    }

    assert!(
        saw_resync_snapshot && saw_resync_themes,
        "expected proactive authoritative snapshot + themes resync after config lag"
    );
    assert_eq!(observed_prefix, final_prefix);

    let _ = dispatcher
        .dispatch(
            "server.updateSettings",
            json!({ "patch": { "branchNamePrefix": "post-resync" } }),
            &session,
        )
        .await?;
    let live_after = recv_frame(&mut rx).await?;
    assert_eq!(live_after["type"], "settingsUpdated");
    assert_eq!(
        live_after["payload"]["settings"]["branchNamePrefix"],
        "post-resync"
    );

    drop(rx);
    drop(dispatcher);
    sqlite.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn shell_subscription_lag_pushes_authoritative_snapshot_and_synchronized() -> TestResult {
    let home = TempHome::new("shell")?;
    let workspace = home.0.join("workspace");
    std::fs::create_dir_all(&workspace)?;

    let (sqlite, dispatcher) = build_dispatcher(&home, "env-shell-lag")?;
    let session = admin_session();

    let _ = dispatcher
        .dispatch(
            "projects.mutate",
            json!({
                "type": "project.create",
                "commandId": "cmd-shell-lag-init",
                "projectId": "proj_lag",
                "title": "Project v0",
                "workspaceRoot": workspace.display().to_string(),
            }),
            &session,
        )
        .await?;

    let (initial, mut rx, is_terminal) = expect_live_stream(
        dispatcher
            .dispatch(
                "orchestration.subscribeShell",
                json!({ "requestCompletionMarker": true }),
                &session,
            )
            .await?,
    )?;
    assert!(!is_terminal);
    assert_eq!(initial.len(), 2);
    assert_eq!(initial[0]["kind"], "snapshot");
    let initial_seq = initial[0]["snapshot"]["snapshotSequence"]
        .as_u64()
        .ok_or("missing initial shell snapshotSequence")?;
    assert_eq!(initial[0]["snapshot"]["projects"][0]["id"], "proj_lag");
    assert_eq!(initial[0]["snapshot"]["projects"][0]["title"], "Project v0");
    assert_eq!(initial[1]["kind"], "synchronized");

    // Backpressure mpsc(8) + 1 in-flight and overflow shell broadcast(256) deterministically.
    for i in 1..=SHELL_LAG_UPDATES {
        let _ = dispatcher
            .dispatch(
                "projects.mutate",
                json!({
                    "type": "project.update",
                    "commandId": format!("cmd-shell-lag-{i}"),
                    "projectId": "proj_lag",
                    "title": format!("Project v{i}"),
                }),
                &session,
            )
            .await?;
    }

    let final_title = format!("Project v{SHELL_LAG_UPDATES}");
    let mut saw_resync_snapshot = false;
    let mut resync_seq = initial_seq;
    let mut observed_title = String::from("Project v0");
    for _ in 0..=SHELL_LAG_UPDATES + 32 {
        let frame = recv_frame(&mut rx).await?;
        match frame["kind"].as_str() {
            Some("snapshot") => {
                assert_eq!(frame["snapshot"]["schemaVersion"], 2);
                let snap_seq = frame["snapshot"]["snapshotSequence"]
                    .as_u64()
                    .ok_or("missing resync shell snapshotSequence")?;
                assert!(snap_seq >= resync_seq);
                resync_seq = snap_seq;
                let projects = frame["snapshot"]["projects"]
                    .as_array()
                    .ok_or("missing projects array in resync shell snapshot")?;
                let project = projects
                    .iter()
                    .find(|p| p["id"] == "proj_lag")
                    .ok_or("missing proj_lag in resync shell snapshot")?;
                observed_title = project["title"]
                    .as_str()
                    .ok_or("missing title in resync shell snapshot")?
                    .to_owned();
                let sync_frame = recv_frame(&mut rx).await?;
                assert_eq!(sync_frame["kind"], "synchronized");
                saw_resync_snapshot = true;
            }
            Some("project.updated") => {
                let seq = frame["sequence"]
                    .as_u64()
                    .ok_or("missing sequence in project.updated")?;
                assert!(seq > resync_seq);
                resync_seq = seq;
                observed_title = frame["project"]["title"]
                    .as_str()
                    .ok_or("missing title in project.updated")?
                    .to_owned();
            }
            other => return Err(format!("unexpected shell stream event: {other:?}").into()),
        }
        if observed_title == final_title && resync_seq >= initial_seq + (SHELL_LAG_UPDATES as u64) {
            break;
        }
    }

    assert!(
        saw_resync_snapshot,
        "expected proactive authoritative snapshot + synchronized after shell lag"
    );
    assert!(
        resync_seq >= initial_seq + (SHELL_LAG_UPDATES as u64),
        "resync sequence ({resync_seq}) must cover all {SHELL_LAG_UPDATES} mutations from {initial_seq}"
    );
    assert_eq!(observed_title, final_title);

    let _ = dispatcher
        .dispatch(
            "projects.mutate",
            json!({
                "type": "project.update",
                "commandId": "cmd-shell-post-resync",
                "projectId": "proj_lag",
                "title": "Project post-resync",
            }),
            &session,
        )
        .await?;
    let live_after = recv_frame(&mut rx).await?;
    assert_eq!(live_after["kind"], "project.updated");
    assert!(
        live_after["sequence"]
            .as_u64()
            .is_some_and(|seq| seq > resync_seq)
    );
    assert_eq!(live_after["project"]["title"], "Project post-resync");

    drop(rx);
    drop(dispatcher);
    sqlite.shutdown()?;
    Ok(())
}
