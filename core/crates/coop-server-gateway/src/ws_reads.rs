//! Bounded multi-lane async RPC task scheduler eliminating WebSocket head-of-line blocking
//! Urgent stop/interrupt RPCs have a dedicated lane never starved by slow DB/FS reads; Interrupts discard even completed results until handed to the stream window; Drop aborts all tasks

use std::sync::atomic::{AtomicBool, Ordering};

use tokio::task::{AbortHandle, JoinError, JoinSet};

use super::*;

pub(super) const MAX_IN_FLIGHT_URGENT_RPCS: usize = 16;
pub(super) const MAX_IN_FLIGHT_GENERAL_RPCS: usize = 32;
pub(super) const MAX_IN_FLIGHT_TERMINAL_RPCS: usize = 64;

pub(super) type RpcCompletion = (String, Value, Result<WsRpcOutcome, GatewayError>);

async fn dispatch_request(
    dispatcher: &dyn WsRpcDispatcher,
    method: &str,
    payload: Value,
    session: &AuthenticatedSession,
) -> Result<WsRpcOutcome, GatewayError> {
    dispatcher.dispatch(method, payload, session).await
        .map_err(|err| crate::rpc_permissions::rpc_error(method, err))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RpcLane {
    Urgent,
    General,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SpawnOutcome {
    Spawned,
    Busy,
}

pub(super) fn classify_rpc_lane(method: &str, payload: &Value) -> RpcLane {
    if matches!(
        method,
        "orchestration.forceStopThread" | "orchestration.stopWorkflow" | "server.probe"
    ) {
        return RpcLane::Urgent;
    }
    if method == "orchestration.dispatchCommand"
        && matches!(
            payload.get("type").and_then(Value::as_str),
            Some(
                "run.interrupt"
                    | "thread.stop"
                    | "subagent.stop"
                    | "provider-session.detach"
                    | "run.cancel-queued"
            )
        )
    {
        return RpcLane::Urgent;
    }
    if matches!(
        method,
        "terminal.open" | "terminal.write" | "terminal.resize" | "terminal.close"
    ) {
        return RpcLane::Terminal;
    }
    RpcLane::General
}

enum ActiveEntry {
    Urgent(AbortHandle),
    General(AbortHandle),
    Terminal {
        token: u64,
        cancelled: Arc<AtomicBool>,
    },
}

impl ActiveEntry {
    fn abort(self) {
        match self {
            Self::Urgent(handle) | Self::General(handle) => handle.abort(),
            Self::Terminal { cancelled, .. } => cancelled.store(true, Ordering::Release),
        }
    }
}

struct TerminalJob {
    token: u64,
    cancelled: Arc<AtomicBool>,
    key: String,
    wire_id: Value,
    method: String,
    payload: Value,
    dispatcher: Arc<dyn WsRpcDispatcher>,
    session: AuthenticatedSession,
}

struct TerminalLane {
    tx: mpsc::Sender<TerminalJob>,
    rx: mpsc::Receiver<(u64, Option<RpcCompletion>)>,
    worker: tokio::task::JoinHandle<()>,
    in_flight: usize,
}

impl TerminalLane {
    fn new() -> Self {
        let (job_tx, mut job_rx) = mpsc::channel::<TerminalJob>(MAX_IN_FLIGHT_TERMINAL_RPCS);
        let (done_tx, done_rx) =
            mpsc::channel::<(u64, Option<RpcCompletion>)>(MAX_IN_FLIGHT_TERMINAL_RPCS);
        let worker = tokio::spawn(async move {
            while let Some(job) = job_rx.recv().await {
                if job.cancelled.load(Ordering::Acquire) {
                    if done_tx.send((job.token, None)).await.is_err() {
                        return;
                    }
                    continue;
                }
                let outcome = dispatch_request(
                    job.dispatcher.as_ref(), &job.method, job.payload, &job.session,
                ).await;
                let row = (!job.cancelled.load(Ordering::Acquire))
                    .then_some((job.key, job.wire_id, outcome));
                if done_tx.send((job.token, row)).await.is_err() {
                    return;
                }
            }
        });
        Self {
            tx: job_tx,
            rx: done_rx,
            worker,
            in_flight: 0,
        }
    }
}

impl Drop for TerminalLane {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

#[derive(Default)]
pub(super) struct PendingRpcs {
    urgent: JoinSet<RpcCompletion>,
    general: JoinSet<RpcCompletion>,
    terminal: Option<TerminalLane>,
    next_terminal_token: u64,
    active: HashMap<String, ActiveEntry>,
}

impl PendingRpcs {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_request(
        &mut self,
        key: String,
        wire_id: Value,
        method: String,
        payload: Value,
        dispatcher: &Arc<dyn WsRpcDispatcher>,
        session: &AuthenticatedSession,
    ) -> SpawnOutcome {
        let lane = classify_rpc_lane(&method, &payload);
        match lane {
            RpcLane::Urgent => {
                if self.urgent.len() >= MAX_IN_FLIGHT_URGENT_RPCS {
                    return SpawnOutcome::Busy;
                }
                let (dispatcher, session, task_key) =
                    (Arc::clone(dispatcher), session.clone(), key.clone());
                let handle = self.urgent.spawn(async move {
                    let res = dispatch_request(dispatcher.as_ref(), &method, payload, &session).await;
                    (task_key, wire_id, res)
                });
                if let Some(old) = self.active.insert(key, ActiveEntry::Urgent(handle)) {
                    old.abort();
                }
                SpawnOutcome::Spawned
            }
            RpcLane::General => {
                if self.general.len() >= MAX_IN_FLIGHT_GENERAL_RPCS {
                    return SpawnOutcome::Busy;
                }
                let (dispatcher, session, task_key) =
                    (Arc::clone(dispatcher), session.clone(), key.clone());
                let handle = self.general.spawn(async move {
                    let res = dispatch_request(dispatcher.as_ref(), &method, payload, &session).await;
                    (task_key, wire_id, res)
                });
                if let Some(old) = self.active.insert(key, ActiveEntry::General(handle)) {
                    old.abort();
                }
                SpawnOutcome::Spawned
            }
            RpcLane::Terminal => {
                let term = self.terminal.get_or_insert_with(TerminalLane::new);
                if term.in_flight >= MAX_IN_FLIGHT_TERMINAL_RPCS {
                    return SpawnOutcome::Busy;
                }
                self.next_terminal_token = self.next_terminal_token.wrapping_add(1);
                let token = self.next_terminal_token;
                let cancelled = Arc::new(AtomicBool::new(false));
                let job = TerminalJob {
                    token,
                    cancelled: Arc::clone(&cancelled),
                    key: key.clone(),
                    wire_id,
                    method,
                    payload,
                    dispatcher: Arc::clone(dispatcher),
                    session: session.clone(),
                };
                if term.tx.try_send(job).is_err() {
                    return SpawnOutcome::Busy;
                }
                term.in_flight += 1;
                if let Some(old) = self
                    .active
                    .insert(key, ActiveEntry::Terminal { token, cancelled })
                {
                    old.abort();
                }
                SpawnOutcome::Spawned
            }
        }
    }

    pub(super) fn cancel(&mut self, key: &str) {
        if let Some(entry) = self.active.remove(key) {
            entry.abort();
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.urgent.is_empty()
            && self.general.is_empty()
            && !self.terminal.as_ref().is_some_and(|lane| lane.in_flight > 0)
    }

    pub(super) async fn next(&mut self) -> Option<Result<RpcCompletion, JoinError>> {
        enum Done {
            Urgent(Result<(tokio::task::Id, RpcCompletion), JoinError>),
            General(Result<(tokio::task::Id, RpcCompletion), JoinError>),
            Terminal(u64, Option<RpcCompletion>),
        }
        loop {
            let has_urgent = !self.urgent.is_empty();
            let has_general = !self.general.is_empty();
            let has_terminal = self.terminal.as_ref().is_some_and(|lane| lane.in_flight > 0);
            if !has_urgent && !has_general && !has_terminal {
                return None;
            }
            let done = tokio::select! {
                biased;
                Some(res) = self.urgent.join_next_with_id(), if has_urgent => Done::Urgent(res),
                Some(res) = self.general.join_next_with_id(), if has_general => Done::General(res),
                Some((tok, row)) = async {
                    match self.terminal.as_mut() {
                        Some(lane) => lane.rx.recv().await,
                        None => std::future::pending().await,
                    }
                }, if has_terminal => Done::Terminal(tok, row),
            };
            match done {
                Done::Urgent(Ok((id, row))) => {
                    if matches!(self.active.get(&row.0), Some(ActiveEntry::Urgent(h)) if h.id() == id) {
                        self.active.remove(&row.0);
                        return Some(Ok(row));
                    }
                }
                Done::General(Ok((id, row))) => {
                    if matches!(self.active.get(&row.0), Some(ActiveEntry::General(h)) if h.id() == id) {
                        self.active.remove(&row.0);
                        return Some(Ok(row));
                    }
                }
                Done::Urgent(Err(err)) | Done::General(Err(err)) => {
                    if !err.is_cancelled() {
                        return Some(Err(err));
                    }
                }
                Done::Terminal(tok, maybe_row) => {
                    if let Some(lane) = self.terminal.as_mut() {
                        lane.in_flight = lane.in_flight.saturating_sub(1);
                    }
                    if let Some(row) = maybe_row
                        && matches!(
                            self.active.get(&row.0),
                            Some(ActiveEntry::Terminal { token, .. }) if *token == tok
                        )
                    {
                        self.active.remove(&row.0);
                        return Some(Ok(row));
                    }
                }
            }
        }
    }
}
