//! Live terminal WS RPC handlers backed by `coop_pty::PtySessionPool`
//! Subscribes to PTY output before snapshotting history; exact `packages/contracts/src/terminal.ts` wire shapes

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use coop_server_runtime::coop_pty::{
    DEFAULT_OPEN_COLS, DEFAULT_OPEN_ROWS, MAX_PENDING_CHUNKS, PtyHandle, PtySessionConfig,
    ActivityStatus, PtySessionPool, TerminalActivity,
};
use coop_server_runtime::coop_sys_telemetry::TelemetryEngine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{broadcast, futures::Notified, mpsc, watch};

use crate::GatewayError;
use crate::auth::unix_now_secs;
use crate::auth_schema::format_unix_secs_rfc3339;
use crate::ws_rpc_window::WsRpcOutcome;

#[cfg(test)]
#[path = "ws_rpc_terminal_tests.rs"]
mod tests;

#[derive(Clone)]
struct TerminalMeta {
    thread_id: String,
    terminal_id: String,
    cwd: String,
    worktree_path: Option<String>,
    label: String,
    child: watch::Sender<Option<String>>,
    activity: watch::Receiver<ActivityStatus>,
    activity_session: String,
    exited: bool,
    cleared: watch::Sender<String>,
}

pub struct TerminalRpcHandler {
    pool: PtySessionPool,
    default_cwd: String,
    meta: Arc<Mutex<HashMap<(String, String), TerminalMeta>>>,
    telemetry: Arc<TelemetryEngine>,
    monitor: OnceLock<watch::Sender<()>>,
    relays: OnceLock<activity::Relays>,
    seq: AtomicU64,
    lifecycle: Mutex<()>,
    meta_tx: broadcast::Sender<Value>,
}

impl TerminalRpcHandler {
    pub(crate) fn workspace_in_use(&self, thread_id: &str, root: &std::path::Path) -> bool {
        let live = self.meta.lock().values().filter(|m| !m.exited).cloned().collect::<Vec<_>>();
        live.iter().any(|m| {
            m.thread_id == thread_id
                || std::iter::once(&m.cwd)
                    .chain(m.worktree_path.iter())
                    .any(|cwd| crate::workspace_roots::path_within(std::path::Path::new(cwd), root))
        })
    }

    pub(crate) fn close_for_thread(&self, thread_id: &str) {
        let _guard = self.lifecycle.lock();
        let ids: Vec<String> = self
            .meta
            .lock()
            .keys()
            .filter(|(tid, _)| tid == thread_id)
            .map(|(_, term_id)| term_id.clone())
            .collect();
        for terminal_id in ids {
            let _ = self.pool.close(thread_id, &terminal_id);
            self.meta.lock().remove(&(thread_id.to_owned(), terminal_id.clone()));
            let _ = self.meta_tx.send(json!({
                "type": "remove", "threadId": thread_id, "terminalId": terminal_id,
            }));
        }
    }
    pub fn new(pool: PtySessionPool, default_cwd: String) -> Self {
        let (meta_tx, _) = broadcast::channel(128);
        let meta = Arc::default();
        snapshot::track(&meta);
        Self {
            pool,
            default_cwd,
            meta,
            telemetry: Arc::new(TelemetryEngine::new()),
            monitor: OnceLock::new(),
            relays: OnceLock::new(),
            seq: AtomicU64::new(0),
            lifecycle: Mutex::new(()),
            meta_tx,
        }
    }

    fn wake_monitor(&self) {
        if let Some(wake) = self.monitor.get() {
            wake.send_replace(());
        }
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn handle(&self, method: &str, payload: &Value) -> Result<WsRpcOutcome, GatewayError> {
        match method {
            "terminal.open" => self.open(payload).map(WsRpcOutcome::Unary),
            "terminal.attach" => self.attach_or_observe(payload, true),
            "terminal.observe" => self.attach_or_observe(payload, false),
            "terminal.clear" => self.clear(payload).map(|()| WsRpcOutcome::UnaryVoid),
            "terminal.write" => self.write(payload).map(|()| WsRpcOutcome::Unary(Value::Null)),
            "terminal.resize" => self.resize(payload).map(|()| WsRpcOutcome::Unary(Value::Null)),
            "terminal.close" => self.close(payload).map(|()| WsRpcOutcome::Unary(Value::Null)),
            "subscribeTerminalMetadata" => Ok(self.subscribe_metadata()),
            _ => Err(GatewayError::UnknownMethod {
                method: method.to_owned(),
            }),
        }
    }

    fn parse_ids(payload: &Value) -> Result<(String, String), GatewayError> {
        let thread_id = payload
            .get("threadId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| GatewayError::BadRequest {
                reason: String::from("missing threadId"),
            })?
            .to_owned();
        let terminal_id = payload
            .get("terminalId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("term-1")
            .to_owned();
        Ok((thread_id, terminal_id))
    }

    fn build_config(&self, payload: &Value) -> (PtySessionConfig, String, Option<String>) {
        let cwd = payload
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.default_cwd.clone());
        let worktree_path = payload
            .get("worktreePath")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let cols = payload
            .get("cols")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(DEFAULT_OPEN_COLS);
        let rows = payload
            .get("rows")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(DEFAULT_OPEN_ROWS);
        let mut env_overrides = Vec::new();
        if let Some(env_map) = payload.get("env").and_then(Value::as_object) {
            for (k, v) in env_map {
                if let Some(s) = v.as_str() {
                    env_overrides.push((k.clone(), s.to_owned()));
                }
            }
        }
        let cfg = PtySessionConfig {
            cols,
            rows,
            cwd: Some(PathBuf::from(&cwd)),
            requested_shell: payload.get("shell").and_then(Value::as_str)
                .map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
            env_overrides,
            ..PtySessionConfig::default()
        };
        (cfg, cwd, worktree_path)
    }
}

impl TerminalRpcHandler {
    fn ensure_open(
        &self,
        payload: &Value,
        thread_id: &str,
        terminal_id: &str,
    ) -> Result<(TerminalMeta, PtyHandle), GatewayError> {
        let _guard = self.lifecycle.lock();
        let (cfg, cwd, worktree_path) = self.build_config(payload);
        let handle = self
            .pool
            .reopen(thread_id, terminal_id, cfg)
            .map_err(|err| GatewayError::Internal {
                reason: err.to_string(),
            })?;
        let meta = self.register(&handle, cwd, worktree_path)?;
        Ok((meta, handle))
    }

    fn open(&self, payload: &Value) -> Result<Value, GatewayError> {
        let (thread_id, terminal_id) = Self::parse_ids(payload)?;
        let (meta, handle) = self.ensure_open(payload, &thread_id, &terminal_id)?;
        let history = self
            .pool
            .history_snapshot(&thread_id, &terminal_id)
            .map_err(|err| GatewayError::Internal {
                reason: err.to_string(),
            })?;
        Ok(snapshot_json(
            &meta,
            &handle,
            String::from_utf8_lossy(&history).into_owned(),
            self.next_seq(),
        ))
    }

    fn attach_or_observe(
        &self,
        payload: &Value,
        allow_open: bool,
    ) -> Result<WsRpcOutcome, GatewayError> {
        let (thread_id, terminal_id) = Self::parse_ids(payload)?;
        let existing = self
            .meta
            .lock()
            .get(&(thread_id.clone(), terminal_id.clone()))
            .cloned();
        let meta = match (existing, self.pool.get(&thread_id, &terminal_id)) {
            (Some(meta), Some(_)) => meta,
            (None, Some(handle)) => self.register(&handle, self.default_cwd.clone(), None)?,
            (_, None) if allow_open => self.ensure_open(payload, &thread_id, &terminal_id)?.0,
            _ => {
                return Err(GatewayError::NotFound {
                    reason: format!("unknown terminal {thread_id}/{terminal_id}"),
                });
            }
        };
        let mut cleared = meta.cleared.subscribe();
        let (handle, history, mut pty_rx) = self
            .pool
            .subscribe_with_history(&thread_id, &terminal_id)
            .map_err(|err| GatewayError::Internal {
                reason: err.to_string(),
            })?;
        let mut seq = self.next_seq();
        let initial = snapshot_event(&meta, &handle, &history, seq);
        // A single resync snapshot can already contain the entire bounded history.
        let (tx, rx) = mpsc::channel(1);
        let pool = self.pool.clone();
        let mut activity = meta.child.subscribe();
        if activity.borrow().is_some() {
            activity.mark_changed();
        }
        self.ensure_monitor();
        let monitor_wake = self.monitor.get().cloned();
        tokio::spawn(async move {
            while let Ok(permit) = tx.reserve().await {
                seq = seq.saturating_add(1);
                let event = tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    _ = cleared.changed() => {
                        permit.send(json!({"type":"cleared","threadId":thread_id,
                            "terminalId":terminal_id,"sequence":seq}));
                        if let Ok((current, history, cursor)) =
                            pool.subscribe_with_history(&thread_id, &terminal_id)
                            && current.pid == handle.pid {
                            pty_rx = cursor;
                            seq = seq.saturating_add(1);
                            if tx.send(snapshot_event(&meta, &current, &history, seq)).await.is_err() {
                                break;
                            }
                        }
                        continue;
                    }
                    _ = activity.changed() => {
                        let child = activity.borrow_and_update();
                        permit.send(json!({
                            "type": "activity", "threadId": thread_id, "terminalId": terminal_id,
                            "sequence": seq, "hasRunningSubprocess": child.is_some(),
                            "label": child.as_ref().unwrap_or(&meta.label),
                        }));
                        continue;
                    }
                    event = pty_rx.recv() => event,
                };
                if let Some(wake) = &monitor_wake {
                    wake.send_replace(());
                }
                match event {
                    Ok(bytes) if !bytes.is_empty() => permit.send(json!({
                        "type": "output", "threadId": thread_id, "terminalId": terminal_id,
                        "sequence": seq, "data": String::from_utf8_lossy(&bytes),
                    })),
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Ok((current, history, cursor)) =
                            pool.subscribe_with_history(&thread_id, &terminal_id)
                            && current.pid == handle.pid
                        {
                            pty_rx = cursor;
                            permit.send(snapshot_event(&meta, &current, &history, seq));
                            continue;
                        }
                        permit.send(json!({
                            "type": "closed", "threadId": thread_id, "terminalId": terminal_id,
                            "sequence": seq,
                        }));
                        break;
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        let final_event = match pool.get(&thread_id, &terminal_id) {
                            Some(current) if current.pid == handle.pid && !current.is_alive => {
                                json!({
                                    "type": "exited", "threadId": thread_id, "terminalId": terminal_id,
                                    "sequence": seq, "exitCode": current.exit_code, "exitSignal": null,
                                })
                            }
                            _ => json!({
                                "type": "closed", "threadId": thread_id, "terminalId": terminal_id,
                                "sequence": seq,
                            }),
                        };
                        permit.send(final_event);
                        break;
                    }
                }
            }
        });
        Ok(WsRpcOutcome::LiveStream {
            initial_chunks: vec![initial],
            rx,
            is_terminal: true,
        })
    }

    fn write(&self, payload: &Value) -> Result<(), GatewayError> {
        let (thread_id, terminal_id) = Self::parse_ids(payload)?;
        let _guard = self.lifecycle.lock();
        if let Some(expected) = payload.get("expectedPid").filter(|v| !v.is_null()) {
            let pid = expected.as_u64().and_then(|v| u32::try_from(v).ok());
            if pid.is_none() || self.pool.get(&thread_id, &terminal_id)
                .is_none_or(|handle| !handle.is_alive || handle.pid != pid)
            {
                return Err(GatewayError::BadRequest { reason: "Terminal process changed".into() });
            }
        }
        let data = payload
            .get("data")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| GatewayError::BadRequest {
                reason: String::from("missing terminal write data"),
            })?;
        let binary = payload.get("binary").and_then(Value::as_bool) == Some(true);
        let bytes: Vec<u8> = if binary {
            data.chars().map(|c| (c as u32 & 0xFF) as u8).collect()
        } else {
            data.as_bytes().to_vec()
        };
        self.pool
            .write_input(&thread_id, &terminal_id, &bytes)
            .map_err(|err| GatewayError::Internal {
                reason: err.to_string(),
            })?;
        self.wake_monitor();
        Ok(())
    }

    fn resize(&self, payload: &Value) -> Result<(), GatewayError> {
        let (thread_id, terminal_id) = Self::parse_ids(payload)?;
        let cols = payload
            .get("cols")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(DEFAULT_OPEN_COLS);
        let rows = payload
            .get("rows")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(DEFAULT_OPEN_ROWS);
        self.pool
            .resize(&thread_id, &terminal_id, cols, rows)
            .map_err(|err| GatewayError::Internal {
                reason: err.to_string(),
            })
    }

    fn close(&self, payload: &Value) -> Result<(), GatewayError> {
        let (thread_id, terminal_id) = Self::parse_ids(payload)?;
        let _guard = self.lifecycle.lock();
        self.pool
            .close(&thread_id, &terminal_id)
            .map_err(|err| GatewayError::Internal {
                reason: err.to_string(),
            })?;
        let mut entries = self.meta.lock();
        entries.remove(&(thread_id.clone(), terminal_id.clone()));
        let _ = self.meta_tx.send(json!({
            "type": "remove",
            "threadId": thread_id,
            "terminalId": terminal_id,
        }));
        Ok(())
    }

    fn ensure_monitor(&self) {
        let wake = self.monitor.get_or_init(|| {
            let (wake, mut requested) = watch::channel(());
            let entries = Arc::downgrade(&self.meta);
            let sender = self.meta_tx.downgrade();
            let pool = self.pool.clone();
            let telemetry = Arc::clone(&self.telemetry);
            tokio::spawn(async move {
                const BACKOFF_MS: [u64; 4] = [150, 500, 1_500, 4_000];
                let mut step: usize = 0;
                loop {
                    let (Some(entries), Some(sender)) = (entries.upgrade(), sender.upgrade()) else {
                        break;
                    };
                    let inspect = entries.lock().values().any(|m| {
                        !m.exited && (sender.receiver_count() > 0 || m.child.receiver_count() > 0)
                    });
                    if !inspect {
                        step = 0;
                        drop(entries);
                        drop(sender);
                        if requested.changed().await.is_err() {
                            break;
                        }
                        continue;
                    }
                    if let Some(foreground) = foreground_wait(
                        crate::client_activity::foreground_notified,
                        crate::client_activity::any_foreground_active,
                    ) {
                        step = 0;
                        drop(entries);
                        drop(sender);
                        tokio::select! {
                            _ = foreground => continue,
                            res = requested.changed() => if res.is_err() { break; } else { continue; }
                        }
                    }
                    let engine = Arc::clone(&telemetry);
                    let children = tokio::task::spawn_blocking(move || {
                        let _sub = engine.subscribe();
                        let mut children = HashMap::new();
                        for process in engine.process_table_if_active().unwrap_or_default() {
                            if process.ppid != 0 && process.pid != process.ppid {
                                children.entry(process.ppid).or_insert(process.name);
                            }
                        }
                        children
                    }).await;
                    let mut any_change = false;
                    if let Ok(children) = children {
                        entries.lock().retain(|_, m| {
                            let Some(handle) = pool.get(&m.thread_id, &m.terminal_id) else {
                                let _ = sender.send(json!({
                                    "type": "remove", "threadId": m.thread_id, "terminalId": m.terminal_id,
                                }));
                                any_change = true;
                                return false;
                            };
                            let child = handle.pid.filter(|_| handle.is_alive)
                                .and_then(|pid| children.get(&pid))
                                .map(|name| name.chars().take(128).collect::<String>());
                            let changed = m.child.send_if_modified(|current| {
                                if *current == child { return false; }
                                *current = child;
                                true
                            });
                            let exited = !handle.is_alive;
                            if changed || m.exited != exited {
                                m.exited = exited;
                                any_change = true;
                                let _ = sender.send(json!({
                                    "type": "upsert", "terminal": summary_json(m, &handle),
                                }));
                            }
                            true
                        });
                    }
                    drop(entries);
                    drop(sender);
                    if any_change {
                        step = 0;
                    }
                    if let Some(&delay_ms) = BACKOFF_MS.get(step) {
                        step += 1;
                        tokio::select! {
                            res = requested.changed() => {
                                if res.is_err() { break; }
                                step = 0;
                            }
                            () = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
                        }
                    } else if requested.changed().await.is_err() {
                        break;
                    } else {
                        step = 0;
                    }
                }
            });
            wake
        });
        wake.send_replace(());
    }

    pub(crate) fn metadata_events(&self) -> broadcast::Receiver<Value> {
        let events = self.meta_tx.subscribe();
        self.ensure_activity_relays();
        events
    }

    fn subscribe_metadata(&self) -> WsRpcOutcome {
        let mut rx_b = self.metadata_events();
        let entries = self.meta.clone();
        let pool = self.pool.clone();
        let snapshot = move |cursor: &mut broadcast::Receiver<Value>| {
            let entries = entries.lock();
            *cursor = cursor.resubscribe();
            let terminals: Vec<Value> = entries
                .values()
                .filter_map(|m| {
                    pool.get(&m.thread_id, &m.terminal_id)
                        .map(|h| summary_json(m, &h))
                })
                .collect();
            json!({ "type": "snapshot", "terminals": terminals })
        };
        let initial = snapshot(&mut rx_b);
        self.ensure_monitor();
        let (tx, rx) = mpsc::channel(MAX_PENDING_CHUNKS);
        tokio::spawn(async move {
            while let Ok(permit) = tx.reserve().await {
                let event = tokio::select! {
                    _ = tx.closed() => break,
                    event = rx_b.recv() => event,
                };
                match event {
                    Ok(event) => permit.send(event),
                    Err(broadcast::error::RecvError::Lagged(_)) => permit.send(snapshot(&mut rx_b)),
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        WsRpcOutcome::LiveStream {
            initial_chunks: vec![initial],
            rx,
            is_terminal: false,
        }
    }
}

mod activity;
mod snapshot;
pub(crate) use snapshot::terminal_in_use;
use snapshot::{snapshot_event, snapshot_json, summary_json};

fn foreground_wait<'a>(
    notified: impl FnOnce() -> Notified<'a>,
    active: impl FnOnce() -> bool,
) -> Option<Notified<'a>> {
    // notify_waiters only reaches futures created before the foreground report.
    let wake = notified();
    (!active()).then_some(wake)
}

#[test]
fn foreground_report_between_check_and_first_poll_wakes_monitor() {
    use futures_util::FutureExt;

    let notify = tokio::sync::Notify::new();
    let wait = foreground_wait(
        || notify.notified(),
        || {
            // The state read returned background just before a foreground report.
            notify.notify_waiters();
            false
        },
    );
    assert_eq!(wait.and_then(FutureExt::now_or_never), Some(()));
}
