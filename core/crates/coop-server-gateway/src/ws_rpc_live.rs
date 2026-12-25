//! @layer L3
//! @purpose Real live WS RPC dispatcher wired to SQLite, settings.json, ProviderRegistry, and PtySessionPool
//! @invariants Exact `packages/contracts` wire shapes; keeps subscription streams open until client interrupt; zero unwrap/expect
//! @public-surface LiveWsRpcConfig, LiveWsRpcDispatcher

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
use crate::provider_hydration::build_providers_snapshot_for_home;
use crate::ws_rpc_fallback::{unavailable, server_lifecycle};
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
    activity:crate::client_activity::Activity,
    forge_refresh: crate::forge_rpc::Refreshes,
    usage: Arc<crate::usage_rpc::UsageRpc>,
    forge_access: crate::forge_access::ForgeAccess,
    providers:crate::provider_rpc::ProviderRpc,
    storage: Arc<crate::storage_rpc::StorageRpc>,
    settings: Arc<SettingsStore>,
    shell: Arc<ShellStore>,
    projects: crate::project_mutation::ProjectMutations,
    sqlite: Arc<SqliteKernel>,
    scheduled: crate::scheduled::ScheduledTasks,
    attachments: Option<Arc<crate::attachments::AttachmentStore>>,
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
        let shell = Arc::new(ShellStore::new(Arc::clone(&sqlite), config.home_dir.clone()));
        let projects = crate::project_mutation::ProjectMutations::new(Arc::clone(&sqlite), Arc::clone(&shell));
        let terminals = Arc::new(TerminalRpcHandler::new(pty_pool, config.cwd.clone()));
        shell.attach_runtime_services(Arc::clone(&terminals), Arc::clone(&settings));
        let (config_tx, _) = broadcast::channel(64);
        Self {
            models: Default::default(),
            jobs: Default::default(),
            activity:Default::default(),
            forge_refresh: Default::default(),
            usage: Arc::default(),
            forge_access: Default::default(),
            providers:crate::provider_rpc::ProviderRpc::new(config.home_dir.clone(),settings.clone(),config_tx.clone(),config.environment_id.clone()),
            storage: Arc::new(crate::storage_rpc::StorageRpc::new(config.home_dir.clone(), Arc::clone(&sqlite))),
            config,
            settings,
            scheduled: crate::scheduled::ScheduledTasks::new(Arc::clone(&sqlite)).with_shell(Arc::clone(&shell)),
            shell,
            projects,
            sqlite,
            attachments: None,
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

pub(super) fn handle_subscribe_server_config_parts(
    config: &LiveWsRpcConfig,
    settings: &SettingsStore,
    config_tx: &broadcast::Sender<Value>,
    payload: &Value,
) -> WsRpcOutcome {
    let mut config_rx = config_tx.subscribe();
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
    if payload.get("environmentThemes").and_then(Value::as_bool) == Some(true) {
        initial.push(json!({
            "version": 1,
            "type": "environmentThemesUpdated",
            "payload": { "themes": crate::ws_rpc_settings::themes::published(&config.home_dir.join("userdata/themes")) },
        }));
    }
    if payload.get("usageLimitSources").and_then(Value::as_bool) == Some(true) {
        initial.push(json!({
            "version": 1,
            "type": "usageLimitSourcesUpdated",
            "payload": { "sources": [] },
        }));
    }
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            match tokio::select! {
                _ = tx.closed() => break,
                event = config_rx.recv() => event,
            } {
                Ok(ev) => {
                    if tx.send(ev).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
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

pub(super) fn handle_subscribe_shell_parts(
    shell: &Arc<ShellStore>,
    sqlite: &Arc<SqliteKernel>,
    payload: &Value,
) -> Result<WsRpcOutcome, GatewayError> {
    let mut shell_rx = shell.subscribe();
    let omit = payload["omitIdleSubagents"] == true;
    let omit_older = payload["omitOlderSettled"] == true;
    let mut sequence = crate::projection_sql_shell::read_application_sequence(sqlite)?.max(shell.current_sequence());
    let mut initial = Vec::new();
    if payload["afterSequence"].as_u64() != Some(sequence) || payload["requestCompletionMarker"] != true {
        let snapshot = crate::projection_sql_shell::load_client_shell_filtered(sqlite, sequence, omit, omit_older)?;
        sequence = snapshot["snapshotSequence"].as_u64().unwrap_or(sequence);
        initial.push(json!({ "kind": "snapshot", "snapshot": snapshot }));
    }
    initial.push(json!({ "kind": "synchronized" }));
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
                        if next <= sequence { continue; }
                        sequence = next;
                    }
                    if tx.send(ev).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Closed) => break,
                _ => {
                    shell_rx = shell_rx.resubscribe();
                    let shell = Arc::clone(&store);
                    let Ok(Ok(snapshot)) = tokio::task::spawn_blocking(move || crate::projection_sql_shell::load_client_shell_filtered(shell.sqlite(), shell.current_sequence(), omit, omit_older)).await else {break};
                    sequence = snapshot["snapshotSequence"].as_u64().unwrap_or(sequence);
                    if tx.send(json!({"kind":"snapshot","snapshot":snapshot})).await.is_err()
                        || tx.send(json!({"kind":"synchronized"})).await.is_err() { break; }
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
    let events = shell.subscribe_thread(thread_id);
    let bounded = (payload["acceptBoundedSnapshot"] == true).then_some(payload["acceptCompactTurnItems"] == true);
    let compact = payload["acceptCompactIds"] == true;
    let mut seq = crate::projection_sql_shell::read_application_sequence(sqlite)?.max(shell.current_sequence());
    let mut initial_chunks = Vec::new();
    if payload["afterSequence"].as_u64() != Some(seq) || payload["requestCompletionMarker"] != true {
        let snap = thread_snapshot(shell, thread_id, bounded, compact)?;
        seq = snap["snapshotSequence"].as_u64().unwrap_or(seq);
        initial_chunks.push(snap);
    }
    initial_chunks.push(json!({"kind":"synchronized"}));
    let (tx, rx) = mpsc::channel(8);
    let shell = Arc::clone(shell);
    let id = thread_id.to_owned();
    tokio::spawn(forward_thread(shell, id, compact, bounded, seq, events, tx));
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks,
        rx,
        is_terminal: false,
    })
}

fn thread_snapshot(shell: &ShellStore, id: &str, bounded: Option<bool>, compact: bool) -> Result<Value, GatewayError> {
    let mut snap = if let Some(compact_turn_items) = bounded {
        use crate::projection_sql_history::{BoundedQuery, load_bounded_thread_snapshot};
        load_bounded_thread_snapshot(shell.sqlite(), id, shell.current_sequence(), &BoundedQuery { compact_turn_items, ..Default::default() })?
    } else {
        let (seq, mut projection) = shell.thread_projection_with_seq(id)?;
        crate::projection_sql_thread::project_projection_for_wire(&mut projection);
        json!({"snapshotSequence":seq,"projection":projection})
    };
    snap["kind"] = json!("snapshot");
    if compact { snap["idTable"] = Value::Bool(true); }
    Ok(snap)
}

fn project_live_event(event: &coop_contracts::OrchestrationDomainEvent) -> coop_contracts::OrchestrationDomainEvent {
    let mut projected = event.clone();
    match projected.event_type.as_str() {
        "turn-item.updated" => {
            projected.payload = coop_orchestrator::WireProjector::project_turn_item_for_wire(&projected.payload);
        }
        "checkpoint.captured" => {
            projected.payload = coop_orchestrator::cap_checkpoint_files(&projected.payload);
        }
        "context-handoff.created" | "context-handoff.updated" => {
            projected.payload = coop_orchestrator::WireProjector::project_context_handoff_for_wire(&projected.payload);
        }
        _ => {}
    }
    projected
}

async fn emit_live_events(
    deduper: &mut coop_orchestrator::LiveBodyDeduper,
    batch: Vec<coop_orchestrator::SequencedLiveEvent>,
    tx: &mpsc::Sender<Value>,
) -> bool {
    for ready in batch {
        let deduped = deduper.dedupe_live_event(&ready.event);
        let mut item = json!({"kind": "event", "sequence": ready.sequence, "event": deduped});
        // The persisted visit command carries only a watermark, not an AppThread.
        if ready.event.event_type == "thread.visited" {
            item["event"]["type"] = json!("thread.visit-recorded");
            item["event"]["payload"] = json!({"lastVisitedAt": ready.event.payload["visitedAt"]});
        }
        if tx.send(item).await.is_err() {
            return false;
        }
    }
    true
}

async fn forward_thread(
    shell: Arc<ShellStore>,
    thread_id: String,
    compact: bool,
    bounded: Option<bool>,
    mut sequence: u64,
    mut events: broadcast::Receiver<Arc<coop_server_runtime::event_sink::SequencedEvent>>,
    tx: mpsc::Sender<Value>,
) {
    use coop_orchestrator::{COALESCE_WINDOW_MS, LiveBodyDeduper, LiveEventCoalescer, SequencedLiveEvent};
    let mut deduper = LiveBodyDeduper::new();
    let mut coalescer = LiveEventCoalescer::new();
    let epoch = tokio::time::Instant::now();
    let mut flush_at: Option<tokio::time::Instant> = None;
    loop {
        let sleep_fut = async {
            match flush_at {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tx.closed() => return,
            () = sleep_fut => {
                flush_at = None;
                let ready = coalescer.flush();
                if !emit_live_events(&mut deduper, ready, &tx).await { return; }
            }
            result = events.recv() => match result {
                Ok(row) => {
                    let Ok(next) = u64::try_from(row.sequence.as_i64()) else { return };
                    // Registration precedes the snapshot, so the first committed rows may overlap.
                    if next <= sequence { continue; }
                    sequence = next;
                    let projected = project_live_event(&row.event);
                    let now = tokio::time::Instant::now();
                    let received_at_ms = i64::try_from(now.saturating_duration_since(epoch).as_millis()).unwrap_or(i64::MAX);
                    let ready = coalescer.push(SequencedLiveEvent {
                        sequence: next,
                        received_at_ms,
                        event: projected,
                    });
                    let buffered = ready.last().is_none_or(|e| e.sequence != next);
                    if !ready.is_empty() {
                        flush_at = None;
                        if !emit_live_events(&mut deduper, ready, &tx).await { return; }
                    }
                    if buffered {
                        let window_ms = u64::try_from(COALESCE_WINDOW_MS).unwrap_or(50);
                        flush_at.get_or_insert_with(|| now + std::time::Duration::from_millis(window_ms));
                    } else {
                        flush_at = None;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let _ = coalescer.flush();
                    flush_at = None;
                    deduper = LiveBodyDeduper::new();
                    events = events.resubscribe();
                    let store = Arc::clone(&shell);
                    let id = thread_id.clone();
                    let read = tokio::task::spawn_blocking(move || thread_snapshot(&store, &id, bounded, compact));
                    let Ok(Ok(snap)) = read.await else { return };
                    sequence = snap["snapshotSequence"].as_u64().unwrap_or(sequence);
                    if tx.send(snap).await.is_err() || tx.send(json!({"kind":"synchronized"})).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {
                    let _ = emit_live_events(&mut deduper, coalescer.flush(), &tx).await;
                    return;
                }
            }
        }
    }
}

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
