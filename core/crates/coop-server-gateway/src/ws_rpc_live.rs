//! Real live WS RPC dispatcher wired to SQLite, settings.json, ProviderRegistry, and PtySessionPool
//! Exact `packages/contracts` wire shapes; keeps subscription streams open until client interrupt

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use coop_server_runtime::coop_pty::PtySessionPool;
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use crate::GatewayError;
use crate::auth::{AuthenticatedSession, unix_now_secs};
use crate::auth_schema::format_unix_secs_rfc3339;
use crate::keybindings_store::{remove_keybinding_file, upsert_keybinding_file};
use crate::origin_guard::ServerMode;
use crate::projection_sql_shell::load_client_shell_filtered;
use crate::provider_hydration::build_providers_snapshot_for_home;
use crate::ws_rpc_fallback::{server_lifecycle, unavailable};
use crate::ws_rpc_settings::{
    SettingsStore, build_environment_descriptor_from_parts, build_server_config_snapshot,
};
use crate::ws_rpc_shell_store::ShellStore;
use crate::ws_rpc_terminal::TerminalRpcHandler;
use crate::ws_rpc_window::{WsRpcDispatcher, WsRpcOutcome, is_known_ws_method};

#[path = "mcp_tools/tk_orchestrator/secret_requests.rs"]
pub(crate) mod secret_requests;

#[derive(Debug, Clone)]
pub struct LiveWsRpcConfig {
    pub environment_id: String,
    pub home_dir: PathBuf,
    pub cwd: String,
    pub server_mode: ServerMode,
    pub bind_host: String,
    pub cookie_name: String,
}

pub struct LiveWsRpcDispatcher {
    config: LiveWsRpcConfig,
    models: crate::text_generator_models::Models,
    jobs: crate::vcs_rpc::Jobs,
    activity: crate::client_activity::Activity,
    forge_refresh: crate::forge_rpc::Refreshes,
    usage: Arc<crate::usage_rpc::UsageRpc>,
    forge_access: crate::forge_access::ForgeAccess,
    providers: crate::provider_rpc::ProviderRpc,
    storage: Arc<crate::storage_rpc::StorageRpc>,
    settings: Arc<SettingsStore>,
    shell: Arc<ShellStore>,
    projects: crate::project_mutation::ProjectMutations,
    sqlite: Arc<SqliteKernel>,
    scheduled: crate::scheduled::ScheduledTasks,
    attachments: Option<Arc<crate::attachments::AttachmentStore>>,
    mobile_files: Option<Arc<crate::MobileFilesService>>,
    terminals: Arc<TerminalRpcHandler>,
    config_tx: broadcast::Sender<Value>,
}

impl LiveWsRpcDispatcher {
    pub fn new(
        config: LiveWsRpcConfig,
        sqlite: Arc<SqliteKernel>,
        pty_pool: PtySessionPool,
    ) -> Self {
        let settings = Arc::new(SettingsStore::open(&config.home_dir));
        let shell = Arc::new(ShellStore::new(
            Arc::clone(&sqlite),
            config.home_dir.clone(),
        ));
        let projects =
            crate::project_mutation::ProjectMutations::new(Arc::clone(&sqlite), Arc::clone(&shell));
        let terminals = Arc::new(TerminalRpcHandler::new(pty_pool, config.cwd.clone()));
        shell.attach_runtime_services(Arc::clone(&terminals), Arc::clone(&settings));
        let (config_tx, _) = broadcast::channel(64);
        Self {
            models: Default::default(),
            jobs: Default::default(),
            activity: Default::default(),
            forge_refresh: Default::default(),
            usage: Arc::default(),
            forge_access: Default::default(),
            providers: crate::provider_rpc::ProviderRpc::new(
                config.home_dir.clone(),
                settings.clone(),
                config_tx.clone(),
                config.environment_id.clone(),
            ),
            storage: Arc::new(crate::storage_rpc::StorageRpc::new(
                config.home_dir.clone(),
                Arc::clone(&sqlite),
            )),
            config,
            settings,
            scheduled: crate::scheduled::ScheduledTasks::new(Arc::clone(&sqlite))
                .with_shell(Arc::clone(&shell)),
            shell,
            projects,
            sqlite,
            attachments: None,
            mobile_files: None,
            terminals,
            config_tx,
        }
    }

    pub fn settings_store(&self) -> Arc<SettingsStore> {
        Arc::clone(&self.settings)
    }

    pub fn shell_store(&self) -> Arc<ShellStore> {
        Arc::clone(&self.shell)
    }

    pub fn with_attachments(mut self, store: Arc<crate::attachments::AttachmentStore>) -> Self {
        self.shell.attach_attachments(Arc::clone(&store));
        self.attachments = Some(store);
        self
    }

    pub fn with_mobile_files(mut self, files: Arc<crate::MobileFilesService>) -> Self {
        self.mobile_files = Some(files.clone());
        self.projects.attach_mobile_files(files);
        self
    }

    fn sync_context(&self) -> dispatch::SyncContext {
        dispatch::SyncContext {
            config: self.config.clone(),
            usage: Arc::clone(&self.usage),
            settings: Arc::clone(&self.settings),
            shell: Arc::clone(&self.shell),
            sqlite: Arc::clone(&self.sqlite),
            terminals: Arc::clone(&self.terminals),
            config_tx: self.config_tx.clone(),
        }
    }
}

#[derive(Clone, Copy)]
struct ConfigTopics {
    environment_themes: bool,
    usage_limit_sources: bool,
}

impl ConfigTopics {
    fn accepts(self, event: &Value) -> bool {
        match event["type"].as_str() {
            Some("environmentThemesUpdated") => self.environment_themes,
            Some("usageLimitSourcesUpdated") => self.usage_limit_sources,
            _ => true,
        }
    }
}

fn config_snapshot_chunks(
    config: &LiveWsRpcConfig,
    settings: &SettingsStore,
    topics: ConfigTopics,
) -> Vec<Value> {
    let snapshot_cfg = build_server_config_snapshot(
        &config.environment_id,
        config.server_mode,
        &config.bind_host,
        &config.cookie_name,
        &config.home_dir,
        &config.cwd,
        settings.snapshot(),
    );
    let mut initial = vec![json!({
        "version": 1,
        "type": "snapshot",
        "config": snapshot_cfg,
    })];
    if topics.environment_themes {
        initial.push(json!({
            "version": 1,
            "type": "environmentThemesUpdated",
            "payload": { "themes": crate::ws_rpc_settings::themes::published(&config.home_dir.join("userdata/themes")) },
        }));
    }
    if topics.usage_limit_sources {
        initial.push(json!({
            "version": 1,
            "type": "usageLimitSourcesUpdated",
            "payload": { "sources": [] },
        }));
    }
    initial
}

pub(super) fn handle_subscribe_server_config_parts(
    config: &LiveWsRpcConfig,
    settings: &Arc<SettingsStore>,
    config_tx: &broadcast::Sender<Value>,
    mut catalog: tokio::sync::watch::Receiver<()>,
    payload: &Value,
) -> WsRpcOutcome {
    let topics = ConfigTopics {
        environment_themes: payload["environmentThemes"] == true,
        usage_limit_sources: payload["usageLimitSources"] == true,
    };
    let mut config_rx = config_tx.subscribe();
    let initial = config_snapshot_chunks(config, settings, topics);
    let mut refresh = !config_rx.is_empty();
    let config = config.clone();
    let settings = Arc::clone(settings);
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            if refresh {
                if tx.is_closed() {
                    return;
                }
                // Subscribe first to avoid a gap. Config has no sequence, so a write
                // overlapping the read requires another snapshot instead of replay.
                config_rx = config_rx.resubscribe();
                let config = config.clone();
                let settings = Arc::clone(&settings);
                let read = tokio::task::spawn_blocking(move || {
                    // There is no authoritative usage-source store here. Preserve the last
                    // live update instead of resetting the client to the bootstrap default.
                    config_snapshot_chunks(
                        &config,
                        &settings,
                        ConfigTopics {
                            usage_limit_sources: false,
                            ..topics
                        },
                    )
                });
                let Ok(chunks) = read.await else { return };
                refresh = !config_rx.is_empty();
                for chunk in chunks {
                    if tx.send(chunk).await.is_err() {
                        return;
                    }
                }
                continue;
            }
            match tokio::select! {
                _ = tx.closed() => break,
                changed = catalog.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let home = config.home_dir.clone();
                    let store = settings.clone();
                    let read = tokio::task::spawn_blocking(move || {
                        build_providers_snapshot_for_home(&home, &store.snapshot())
                    });
                    let Ok(providers) = read.await else { break };
                    // A newer observation supersedes a read that was still in flight.
                    if catalog.has_changed().unwrap_or(false) {
                        continue;
                    }
                    Ok(json!({"version":1,"type":"providerStatuses","payload":{"providers":providers}}))
                }
                event = config_rx.recv() => event,
            } {
                Ok(ev) if !topics.accepts(&ev) => continue,
                Ok(ev) => {
                    if tx.send(ev).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => refresh = true,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    WsRpcOutcome::LiveStream {
        initial_chunks: initial,
        rx,
        is_terminal: false,
    }
}

pub(super) fn handle_subscribe_lifecycle_parts(config: &LiveWsRpcConfig) -> WsRpcOutcome {
    let env = build_environment_descriptor_from_parts(
        &config.environment_id,
        config.server_mode,
        &config.bind_host,
    );
    let project_name = std::path::Path::new(&config.cwd)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Co-op Code")
        .to_owned();
    let now = format_unix_secs_rfc3339(unix_now_secs());
    let welcome = json!({
        "version": 1,
        "sequence": 1,
        "type": "welcome",
        "payload": {
            "environment": env.clone(),
            "cwd": config.cwd,
            "projectName": project_name,
            "bootstrapStatus": "complete",
        },
    });
    let ready = json!({
        "version": 1,
        "sequence": 2,
        "type": "ready",
        "payload": {
            "at": now,
            "environment": env,
        },
    });
    server_lifecycle(vec![welcome, ready])
}

// Both initial subscriptions run inside dispatch_live's spawn_blocking.
// Forwarders must offload subsequent reads separately.
pub(crate) mod resume;
pub(crate) mod shell_resume;

pub(super) fn handle_subscribe_shell_parts(
    shell: &Arc<ShellStore>,
    sqlite: &Arc<SqliteKernel>,
    payload: &Value,
) -> Result<WsRpcOutcome, GatewayError> {
    let mut shell_rx = shell.subscribe();
    // Recheck wall-clock deadlines after a disconnected client resumes.
    shell.wake_limit_recovery();
    let omit = payload["omitIdleSubagents"] == true;
    let omit_older = payload["omitOlderSettled"] == true;
    let cursor = resume::cursor(payload);
    let (mut sequence, initial) = if let Some((after, id)) = cursor
        && let Some(replay) = shell_resume::replay(shell, after, id, shell_resume::Omissions { idle: omit, older: omit_older })?
    {
        replay
    } else if cursor.is_some() && payload["httpSnapshotFallback"] == true {
        return Ok(WsRpcOutcome::Stream {
            chunks: vec![json!({"kind":"snapshot-required"})],
            is_terminal: false,
        });
    } else {
        let snapshot = load_client_shell_filtered(sqlite, 0, omit, omit_older)?;
        let sequence =
            snapshot["snapshotSequence"]
                .as_u64()
                .ok_or_else(|| GatewayError::Internal {
                    reason: "missing shell snapshot sequence".into(),
                })?;
        let marker = resume::marker(&snapshot["eventLogId"], sequence);
        (sequence, vec![shell_frame(snapshot), marker])
    };
    let (tx, rx) = mpsc::channel(8);
    let store = Arc::clone(shell);
    tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                _ = tx.closed() => break,
                event = shell_rx.recv() => event,
            };
            match event {
                Ok(ev) if ev["kind"] != "snapshot-required" => {
                    if let Some(next) = ev["sequence"].as_u64() {
                        if next <= sequence {
                            continue;
                        }
                        sequence = next;
                    }
                    if tx.send(ev).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    shell_rx = shell_rx.resubscribe();
                    let shell = Arc::clone(&store);
                    let Some(snapshot) = refresh_snapshot(&tx, move || {
                        load_client_shell_filtered(shell.sqlite(), 0, omit, omit_older)
                    })
                    .await
                    else {
                        break;
                    };
                    let Some(next) = snapshot["snapshotSequence"].as_u64() else {
                        break;
                    };
                    sequence = next;
                    let marker = resume::marker(&snapshot["eventLogId"], sequence);
                    let frame = shell_frame(snapshot);
                    if tx.send(frame).await.is_err() || tx.send(marker).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks: initial,
        rx,
        is_terminal: false,
    })
}

fn shell_frame(snapshot: Value) -> Value {
    let mut frame = json!({"kind":"snapshot"});
    frame["snapshot"] = snapshot;
    frame
}

pub(super) fn handle_subscribe_thread_parts(
    shell: &Arc<ShellStore>,
    sqlite: &Arc<SqliteKernel>,
    payload: &Value,
) -> Result<WsRpcOutcome, GatewayError> {
    let thread_id = payload
        .get("threadId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError::BadRequest {
            reason: String::from("missing threadId"),
        })?;
    // Subscribe before pinning the read transaction. A commit concurrent with
    // the probe is either in the snapshot or queued on this same receiver.
    let events = shell.subscribe_thread(thread_id);
    let options = ThreadOptions::from_payload(payload);
    let (seq, initial_chunks) = if let Some((after, id)) = resume::cursor(payload)
        && let Some(replay) = resume::thread(sqlite, thread_id, after, id)?
    {
        replay
    } else {
        let snap = thread_snapshot(shell, thread_id, &options)?;
        let seq = snap["snapshotSequence"]
            .as_u64()
            .ok_or_else(|| GatewayError::Internal {
                reason: "missing thread snapshot sequence".into(),
            })?;
        let marker = resume::marker(&snap["eventLogId"], seq);
        (seq, vec![snap, marker])
    };
    let (tx, rx) = mpsc::channel(8);
    let shell = Arc::clone(shell);
    let id = thread_id.to_owned();
    tokio::spawn(forward_thread(shell, id, options, seq, events, tx));
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks,
        rx,
        is_terminal: false,
    })
}

#[derive(Clone)]
struct ThreadOptions {
    bounded: bool,
    query: crate::projection_sql_history::BoundedQuery,
}

impl ThreadOptions {
    fn from_payload(payload: &Value) -> Self {
        Self {
            bounded: payload["acceptBoundedSnapshot"] == true,
            query: crate::projection_sql_history::BoundedQuery {
                compact_turn_items: payload["acceptCompactTurnItems"] == true,
                dedupe_bodies: payload["acceptDedupedBodies"] == true,
                compact_ids: payload["acceptCompactIds"] == true,
                defer_work: payload["acceptDeferredWork"] == true,
            },
        }
    }
}

fn thread_snapshot(
    shell: &ShellStore,
    id: &str,
    options: &ThreadOptions,
) -> Result<Value, GatewayError> {
    let mut snap = resume::identified_snapshot(shell.sqlite(), || {
        if options.bounded {
            crate::projection_sql_history::load_bounded_thread_snapshot(
                shell.sqlite(),
                id,
                0,
                &options.query,
            )
        } else {
            let (seq, mut projection) =
                crate::projection_sql_thread::load_thread_projection(shell.sqlite(), id, 0)?;
            crate::projection_sql_thread::project_projection_for_wire(&mut projection);
            let mut snapshot = json!({"snapshotSequence":seq});
            snapshot["projection"] = projection;
            Ok(snapshot)
        }
    })?;
    snap["kind"] = json!("snapshot");
    if options.query.compact_ids && !options.bounded {
        snap["idTable"] = Value::Bool(true);
    }
    Ok(snap)
}

mod forward;
use forward::{forward_thread, refresh_snapshot};
fn extract_string_array(payload: &Value, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

impl WsRpcDispatcher for LiveWsRpcDispatcher {
    fn scheduled(&self) -> Option<&crate::scheduled::ScheduledTasks> {
        Some(&self.scheduled)
    }

    fn set_mobile_delegation(&self, enabled: bool) -> Result<bool, GatewayError> {
        let Some(settings) = self.settings.set_mobile_delegation(enabled)? else {
            return Ok(false);
        };
        let _ = self.config_tx.send(json!({
            "version": 1, "type": "settingsUpdated", "payload": { "settings": settings },
        }));
        Ok(true)
    }

    fn attachments(&self) -> Option<Arc<crate::attachments::AttachmentStore>> {
        self.attachments.clone()
    }

    fn projects(&self) -> Option<&crate::project_mutation::ProjectMutations> {
        Some(&self.projects)
    }

    fn settings(&self) -> Option<Arc<SettingsStore>> {
        Some(Arc::clone(&self.settings))
    }

    fn dispatch<'a>(
        &'a self,
        method: &'a str,
        payload: Value,
        session: &'a AuthenticatedSession,
    ) -> Pin<Box<dyn Future<Output = Result<WsRpcOutcome, GatewayError>> + Send + 'a>> {
        Box::pin(self.dispatch_live(method, payload, session))
    }
}

#[path = "ws_rpc_live_dispatch.rs"]
mod dispatch;

#[cfg(test)]
mod tests;
