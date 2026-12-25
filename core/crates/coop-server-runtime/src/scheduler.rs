//! @layer L3
//! @purpose ScheduledTaskEngine: 5s tick + DueHint wake, all 5 schedule kinds, 10m missed-run recovery, overlap policy
//! @invariants Single-active-run overlap policy (Skip/Queue/CancelPrevious); 10m startup recovery; DST-safe fixed_time; constant-time webhook auth
//! @public-surface SCHEDULER_TICK_MS, MISSED_RUN_RECOVERY_WINDOW_MS, IDLE_SKIP_HINT_MS, MIN_INTERVAL_MS, DEFAULT_WEBHOOK_QUEUE_CAP, TaskSchedule, OverlapPolicy, ScheduledTaskSpec, TriggerSource, TriggerDisposition, DueHint, WebhookIngressRequest, LocalEventTrigger, ScheduledTaskRunContext, ScheduledTaskRunner, ScheduledTaskEngine

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use tokio::sync::{Notify, watch};

use crate::RuntimeError;
pub use crate::scheduler_time::{
    CivilDate, FixedOffsetResolver, FnOffsetResolver, LocalOffsetResolver, WebhookAuthMode,
    compute_hmac_sha256_hex, compute_next_fixed_time_ms, days_to_civil, verify_webhook_auth,
};
pub use crate::scheduler_types::{
    DEFAULT_WEBHOOK_QUEUE_CAP, DueHint, IDLE_SKIP_HINT_MS, MAX_WEBHOOK_REPLAY_KEYS,
    MIN_INTERVAL_MS, MISSED_RUN_RECOVERY_WINDOW_MS, OverlapPolicy, SCHEDULER_TICK_MS,
    ScheduledTaskSpec, TaskSchedule, TriggerDisposition, TriggerSource, WebhookIngressRequest,
};
use crate::scheduler_types::{
    WebhookReplayWindow, advance_after_due, compute_next_run_ms, now_epoch_ms, persist_task_row,
    validate_schedule,
};

pub type BoxRunFuture<'a> = Pin<Box<dyn Future<Output = Result<(), RuntimeError>> + Send + 'a>>;

#[derive(Clone)]
pub struct ScheduledTaskRunContext {
    pub task: ScheduledTaskSpec,
    pub source: TriggerSource,
    pub triggered_at_ms: i64,
    pub cancel_rx: watch::Receiver<bool>,
}

impl ScheduledTaskRunContext {
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }
}

pub trait ScheduledTaskRunner: Send + Sync {
    fn run<'a>(&'a self, ctx: ScheduledTaskRunContext) -> BoxRunFuture<'a>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupRecoveryReport {
    pub recovered_stuck_running: usize,
    pub missed_runs_fired: Vec<String>,
    pub stale_runs_skipped: Vec<String>,
}

struct ActiveTaskRun {
    run_seq: u64,
    cancel_tx: watch::Sender<bool>,
}

struct DebouncedEventState {
    event_kind: String,
    due_at_ms: i64,
    coalesced_count: usize,
}

struct EngineState {
    tasks: HashMap<String, ScheduledTaskSpec>,
    active_runs: HashMap<String, ActiveTaskRun>,
    queued: HashMap<String, VecDeque<(TriggerSource, i64)>>,
    debounced_events: HashMap<String, DebouncedEventState>,
    webhook_replays: HashMap<String, WebhookReplayWindow>,
    next_run_seq: u64,
}

impl EngineState {
    fn next_due_ms(&self) -> Option<i64> {
        let task_min = self
            .tasks
            .values()
            .filter(|s| s.enabled)
            .filter_map(|s| s.next_run_at_ms)
            .min();
        let ev_min = self.debounced_events.values().map(|e| e.due_at_ms).min();
        match (task_min, ev_min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// ScheduledTaskEngine coordinating all 5 schedule kinds, 10m startup recovery,
/// `DueHint` wakeups, and single-active-run overlap policies.
#[derive(Clone)]
pub struct ScheduledTaskEngine {
    kernel: Option<Arc<SqliteKernel>>,
    runner: Arc<dyn ScheduledTaskRunner>,
    tz: Arc<dyn LocalOffsetResolver>,
    due_hint: DueHint,
    state: Arc<Mutex<EngineState>>,
    settled_notify: Arc<Notify>,
}

impl ScheduledTaskEngine {
    pub fn new(
        kernel: Option<Arc<SqliteKernel>>,
        runner: Arc<dyn ScheduledTaskRunner>,
        tz: Arc<dyn LocalOffsetResolver>,
    ) -> Self {
        Self {
            kernel,
            runner,
            tz,
            due_hint: DueHint::new(),
            state: Arc::new(Mutex::new(EngineState {
                tasks: HashMap::new(),
                active_runs: HashMap::new(),
                queued: HashMap::new(),
                debounced_events: HashMap::new(),
                webhook_replays: HashMap::new(),
                next_run_seq: 1,
            })),
            settled_notify: Arc::new(Notify::new()),
        }
    }

    pub fn due_hint(&self) -> &DueHint {
        &self.due_hint
    }

    pub async fn wait_until_next_due(&self) {
        self.due_hint.wait_until_due_or_wake(now_epoch_ms).await;
    }

    /// Runs the event-driven scheduler loop until `shutdown_rx` becomes `true` (zero idle polling).
    pub async fn run_until_shutdown(&self, mut shutdown_rx: watch::Receiver<bool>) {
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => return,
                () = self.due_hint.wait_until_due_or_wake(now_epoch_ms) => {}
            }
            if *shutdown_rx.borrow() {
                return;
            }
            let _ = self.tick_once(now_epoch_ms()).await;
        }
    }

    /// Registers or updates a scheduled task, validates schedule constraints, computes initial `next_run_at_ms`,
    /// persists to SQLite `scheduled_tasks` if backed by `SqliteKernel`, and updates `DueHint`.
    pub fn upsert_task(
        &self,
        mut spec: ScheduledTaskSpec,
        now_ms: i64,
    ) -> Result<ScheduledTaskSpec, RuntimeError> {
        validate_schedule(&spec.task_id, &spec.schedule)?;
        if spec.enabled && spec.next_run_at_ms.is_none() {
            spec.next_run_at_ms = compute_next_run_ms(&spec.schedule, now_ms, self.tz.as_ref())?;
        }
        if let Some(kernel) = &self.kernel {
            persist_task_row(kernel, &spec, now_ms)?;
        }
        let mut st = self.state.lock();
        st.tasks.insert(spec.task_id.clone(), spec.clone());
        self.due_hint.set_next_due_ms(st.next_due_ms());
        Ok(spec)
    }

    pub fn get_task(&self, task_id: &str) -> Option<ScheduledTaskSpec> {
        self.state.lock().tasks.get(task_id).cloned()
    }

    /// Startup recovery with `10m` (`MISSED_RUN_RECOVERY_WINDOW_MS`) missed-run window:
    /// resets stuck `running` SQLite rows, fires missed tasks within 10m once, and skips older stale runs.
    pub async fn recover_on_startup(
        &self,
        now_ms: i64,
    ) -> Result<StartupRecoveryReport, RuntimeError> {
        let mut report = StartupRecoveryReport::default();
        if let Some(kernel) = &self.kernel {
            let now_str = now_ms.to_string();
            let recovered = kernel
                .submit_write(move |tx| {
                    let n = tx.execute(
                        "UPDATE scheduled_tasks \
                         SET last_run_status = 'interrupted', updated_at = ?1 \
                         WHERE last_run_status = 'running'",
                        [now_str.as_str()],
                    )?;
                    Ok(n)
                })
                .map_err(|e| RuntimeError::ScheduledTask {
                    task: String::from("startup-recovery"),
                    reason: e.to_string(),
                })?;
            report.recovered_stuck_running = recovered;
        }
        let to_fire: Vec<String> = {
            let mut st = self.state.lock();
            let mut fire = Vec::new();
            for spec in st.tasks.values_mut() {
                if !spec.enabled {
                    continue;
                }
                let Some(due_at) = spec.next_run_at_ms else {
                    continue;
                };
                if due_at > now_ms {
                    continue;
                }
                let missed_by = now_ms.saturating_sub(due_at);
                if missed_by <= MISSED_RUN_RECOVERY_WINDOW_MS {
                    fire.push(spec.task_id.clone());
                    report.missed_runs_fired.push(spec.task_id.clone());
                } else {
                    report.stale_runs_skipped.push(spec.task_id.clone());
                }
                advance_after_due(spec, now_ms, self.tz.as_ref())?;
            }
            self.due_hint.set_next_due_ms(st.next_due_ms());
            fire
        };
        for task_id in to_fire {
            let _ = self
                .dispatch_trigger(&task_id, TriggerSource::MissedRunRecovery, now_ms)
                .await?;
        }
        Ok(report)
    }

    /// Handles an inbound webhook trigger with HMAC-SHA256 / Bearer verification and replay-key dedup.
    pub async fn trigger_webhook(
        &self,
        req: WebhookIngressRequest,
        now_ms: i64,
    ) -> Result<TriggerDisposition, RuntimeError> {
        let replay_key = req
            .replay_key
            .as_deref()
            .filter(|k| !k.is_empty())
            .map(str::to_owned);
        {
            let st = self.state.lock();
            let Some(spec) = st.tasks.get(&req.task_id) else {
                return Err(RuntimeError::ScheduledTask {
                    task: req.task_id,
                    reason: String::from("task not found"),
                });
            };
            if !spec.enabled {
                return Ok(TriggerDisposition::Skipped);
            }
            let TaskSchedule::Webhook { auth, .. } = &spec.schedule else {
                return Err(RuntimeError::ScheduledTask {
                    task: req.task_id,
                    reason: String::from("task does not have a webhook schedule"),
                });
            };
            let ok = verify_webhook_auth(
                auth,
                req.authorization_header.as_deref(),
                req.signature_header.as_deref(),
                &req.body,
            );
            if !ok {
                return Ok(TriggerDisposition::RejectedAuth);
            }
            if let Some(key) = replay_key.as_deref()
                && st
                    .webhook_replays
                    .get(&req.task_id)
                    .is_some_and(|window| window.contains(key))
            {
                return Ok(TriggerDisposition::DuplicateReplay);
            }
        }
        let body_text = String::from_utf8_lossy(&req.body).into_owned();
        let disposition = self
            .dispatch_trigger(
                &req.task_id,
                TriggerSource::Webhook {
                    delivery_id: req.delivery_id,
                    body: body_text,
                },
                now_ms,
            )
            .await?;
        if matches!(
            disposition,
            TriggerDisposition::Started
                | TriggerDisposition::Queued
                | TriggerDisposition::CancelledPreviousAndStarted
        ) && let Some(key) = replay_key
        {
            self.state
                .lock()
                .webhook_replays
                .entry(req.task_id)
                .or_default()
                .insert(key);
        }
        Ok(disposition)
    }

    /// Emits a local event, scheduling/debouncing all enabled `LocalEvent` tasks matching `event_kind`.
    pub fn emit_local_event(&self, event_kind: &str, now_ms: i64) -> usize {
        let mut st = self.state.lock();
        let matching: Vec<(String, i64)> = st
            .tasks
            .values()
            .filter_map(|spec| {
                if !spec.enabled {
                    return None;
                }
                match &spec.schedule {
                    TaskSchedule::LocalEvent {
                        event_kind: kind,
                        debounce_ms,
                    } if kind == event_kind => Some((spec.task_id.clone(), (*debounce_ms).max(0))),
                    _ => None,
                }
            })
            .collect();
        for (task_id, debounce_ms) in &matching {
            let due_at = now_ms.saturating_add(*debounce_ms);
            st.debounced_events
                .entry(task_id.clone())
                .and_modify(|entry| {
                    entry.due_at_ms = due_at;
                    entry.coalesced_count = entry.coalesced_count.saturating_add(1);
                })
                .or_insert_with(|| DebouncedEventState {
                    event_kind: event_kind.to_owned(),
                    due_at_ms: due_at,
                    coalesced_count: 1,
                });
        }
        if !matching.is_empty() {
            self.due_hint.set_next_due_ms(st.next_due_ms());
        }
        drop(st);
        matching.len()
    }

    /// Evaluates one scheduler tick at `now_ms`, firing due time-based and debounced local-event tasks.
    pub async fn tick_once(
        &self,
        now_ms: i64,
    ) -> Result<Vec<(String, TriggerDisposition)>, RuntimeError> {
        let mut ready: Vec<(String, TriggerSource)> = Vec::new();
        {
            let mut st = self.state.lock();
            for spec in st.tasks.values_mut() {
                if !spec.enabled {
                    continue;
                }
                if let Some(due_at) = spec.next_run_at_ms
                    && due_at <= now_ms
                {
                    ready.push((spec.task_id.clone(), TriggerSource::Scheduled));
                    advance_after_due(spec, now_ms, self.tz.as_ref())?;
                }
            }
            let due_events: Vec<String> = st
                .debounced_events
                .iter()
                .filter(|(_, ev)| ev.due_at_ms <= now_ms)
                .map(|(task_id, _)| task_id.clone())
                .collect();
            for task_id in due_events {
                if let Some(ev) = st.debounced_events.remove(&task_id) {
                    ready.push((
                        task_id,
                        TriggerSource::LocalEvent {
                            event_kind: ev.event_kind,
                            coalesced_count: ev.coalesced_count,
                        },
                    ));
                }
            }
            self.due_hint.set_next_due_ms(st.next_due_ms());
        }
        let mut results = Vec::with_capacity(ready.len());
        for (task_id, source) in ready {
            let disp = self.dispatch_trigger(&task_id, source, now_ms).await?;
            results.push((task_id, disp));
        }
        Ok(results)
    }

    /// Dispatches a task trigger under its single-active-run `OverlapPolicy` (`Skip` / `Queue` / `CancelPrevious`).
    pub async fn dispatch_trigger(
        &self,
        task_id: &str,
        source: TriggerSource,
        now_ms: i64,
    ) -> Result<TriggerDisposition, RuntimeError> {
        let launch_info = {
            let mut st = self.state.lock();
            let Some(spec) = st.tasks.get(task_id).cloned() else {
                return Err(RuntimeError::ScheduledTask {
                    task: task_id.to_owned(),
                    reason: String::from("task not found"),
                });
            };
            let queue_cap = match &spec.schedule {
                TaskSchedule::Webhook { queue_cap, .. } => (*queue_cap).max(1),
                _ => spec.max_queue_len.max(1),
            };
            if let Some(active) = st.active_runs.get(task_id) {
                match spec.overlap_policy {
                    OverlapPolicy::Skip => return Ok(TriggerDisposition::Skipped),
                    OverlapPolicy::Queue => {
                        let q = st.queued.entry(task_id.to_owned()).or_default();
                        if q.len() >= queue_cap {
                            return Ok(TriggerDisposition::RejectedQueueFull);
                        }
                        q.push_back((source, now_ms));
                        return Ok(TriggerDisposition::Queued);
                    }
                    OverlapPolicy::CancelPrevious => {
                        let _ = active.cancel_tx.send(true);
                        let run_seq = st.next_run_seq;
                        st.next_run_seq = st.next_run_seq.saturating_add(1);
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        st.active_runs
                            .insert(task_id.to_owned(), ActiveTaskRun { run_seq, cancel_tx });
                        (spec, run_seq, cancel_rx, TriggerDisposition::CancelledPreviousAndStarted)
                    }
                }
            } else {
                let run_seq = st.next_run_seq;
                st.next_run_seq = st.next_run_seq.saturating_add(1);
                let (cancel_tx, cancel_rx) = watch::channel(false);
                st.active_runs
                    .insert(task_id.to_owned(), ActiveTaskRun { run_seq, cancel_tx });
                (spec, run_seq, cancel_rx, TriggerDisposition::Started)
            }
        };
        let (spec, run_seq, cancel_rx, disposition) = launch_info;
        self.spawn_run_loop(spec, source, now_ms, run_seq, cancel_rx);
        Ok(disposition)
    }

    fn spawn_run_loop(
        &self,
        initial_spec: ScheduledTaskSpec,
        initial_source: TriggerSource,
        initial_triggered_at: i64,
        initial_run_seq: u64,
        initial_cancel_rx: watch::Receiver<bool>,
    ) {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut spec = initial_spec;
            let mut source = initial_source;
            let mut triggered_at = initial_triggered_at;
            let mut run_seq = initial_run_seq;
            let mut cancel_rx = initial_cancel_rx;
            loop {
                let task_id = spec.task_id.clone();
                let _ = engine
                    .runner
                    .run(ScheduledTaskRunContext {
                        task: spec.clone(),
                        source,
                        triggered_at_ms: triggered_at,
                        cancel_rx,
                    })
                    .await;
                let next_queued = {
                    let mut st = engine.state.lock();
                    if let Some(t) = st.tasks.get_mut(&task_id) {
                        t.last_run_at_ms = Some(triggered_at);
                    }
                    let still_owner = st
                        .active_runs
                        .get(&task_id)
                        .is_some_and(|a| a.run_seq == run_seq);
                    if !still_owner {
                        engine.settled_notify.notify_waiters();
                        return;
                    }
                    let popped = st.queued.get_mut(&task_id).and_then(VecDeque::pop_front);
                    if let Some((next_src, next_ts)) = popped {
                        let next_seq = st.next_run_seq;
                        st.next_run_seq = st.next_run_seq.saturating_add(1);
                        let (tx, rx) = watch::channel(false);
                        st.active_runs.insert(
                            task_id.clone(),
                            ActiveTaskRun {
                                run_seq: next_seq,
                                cancel_tx: tx,
                            },
                        );
                        let latest_spec = st.tasks.get(&task_id).cloned().unwrap_or(spec);
                        Some((latest_spec, next_src, next_ts, next_seq, rx))
                    } else {
                        st.active_runs.remove(&task_id);
                        engine.settled_notify.notify_waiters();
                        None
                    }
                };
                match next_queued {
                    Some((s, src, ts, seq, rx)) => {
                        spec = s;
                        source = src;
                        triggered_at = ts;
                        run_seq = seq;
                        cancel_rx = rx;
                    }
                    None => return,
                }
            }
        });
    }

    /// Deterministically awaits completion of all active and queued runs (zero sleeps!).
    pub async fn drain_active_runs(&self) {
        loop {
            let notified = self.settled_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let idle = {
                let st = self.state.lock();
                st.active_runs.is_empty() && st.queued.values().all(VecDeque::is_empty)
            };
            if idle {
                return;
            }
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BlockingRunner(watch::Receiver<bool>);
    impl ScheduledTaskRunner for BlockingRunner {
        fn run<'a>(&'a self, _ctx: ScheduledTaskRunContext) -> BoxRunFuture<'a> {
            let mut rx = self.0.clone();
            Box::pin(async move { let _ = rx.wait_for(|v| *v).await; Ok(()) })
        }
    }

    #[tokio::test]
    async fn webhook_replay_skips_rejected_queue_full_and_evicts_past_1024() -> Result<(), Box<dyn std::error::Error>> {
        let mut window = WebhookReplayWindow::default();
        for i in 0..=MAX_WEBHOOK_REPLAY_KEYS { window.insert(format!("k-{i}")); }
        assert_eq!(window.len(), MAX_WEBHOOK_REPLAY_KEYS);
        assert!(!window.contains("k-0") && window.contains(&format!("k-{MAX_WEBHOOK_REPLAY_KEYS}")));
        let (tx, rx) = watch::channel(false);
        let engine = ScheduledTaskEngine::new(None, Arc::new(BlockingRunner(rx)), Arc::new(FixedOffsetResolver { offset_minutes: 0 }));
        engine.upsert_task(ScheduledTaskSpec {
            task_id: "wh-q".into(), title: "wh".into(), prompt: "p".into(), project_id: "proj".into(), enabled: true,
            schedule: TaskSchedule::Webhook { auth: WebhookAuthMode::Bearer { token: "tok".into() }, queue_cap: 1 },
            overlap_policy: OverlapPolicy::Queue, max_queue_len: 1, next_run_at_ms: None, last_run_at_ms: None,
        }, 1_000)?;
        let req = |rk: &str| WebhookIngressRequest {
            task_id: "wh-q".into(), delivery_id: rk.into(), authorization_header: Some("Bearer tok".into()),
            signature_header: None, replay_key: Some(rk.into()), body: b"{}".to_vec(),
        };
        assert_eq!(engine.trigger_webhook(req("k1"), 1_001).await?, TriggerDisposition::Started);
        assert_eq!(engine.trigger_webhook(req("k2"), 1_002).await?, TriggerDisposition::Queued);
        assert_eq!(engine.trigger_webhook(req("k3"), 1_003).await?, TriggerDisposition::RejectedQueueFull);
        let _ = tx.send(true);
        engine.drain_active_runs().await;
        assert_eq!(engine.trigger_webhook(req("k3"), 1_004).await?, TriggerDisposition::Started);
        engine.drain_active_runs().await;
        Ok(())
    }
}


