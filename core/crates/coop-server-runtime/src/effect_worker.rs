//! Independent outbox lanes share a fenced lease heartbeater and notification-driven drain.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use coop_context_diet::{
    EvaluateSettlementInput, SteerReason, SubagentReceiptGate, SubagentReceiptGateOutcome,
    SubagentVerifiedReceipt,
};
use coop_orchestrator::{
    ClaimPlanOptions, DEFAULT_EFFECT_WORKER_CONCURRENCY, OutboxDecision, OutboxEffectType,
    OutboxRow,
};
use coop_primitives::OutboxLane;
use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;

use crate::RuntimeError;
pub use crate::effect_outbox_store::{DEFAULT_LEASE_TTL_MS, OutboxStore};
#[path = "effect_worker_heartbeat.rs"]
mod heartbeat;
use heartbeat::PoolHeartbeater;
mod lanes;
#[cfg(test)]
mod tests;
use lanes::Lane;

pub type BoxEffectFuture<'a> =
    Pin<Box<dyn Future<Output = Result<EffectOutcome, RuntimeError>> + Send + 'a>>;

/// Outcome reported by an `EffectHandler` for a claimed outbox row.
#[derive(Debug, Clone)]
pub enum EffectOutcome {
    Succeeded,
    Cancelled,
    Retry {
        delay_ms: i64,
        reason: String,
    },
    Failed {
        reason: String,
    },
}

/// Result of evaluating a settling subagent run through `SubagentReceiptGate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentSettlementAction {
    Bounced {
        steer_effect_id: String,
        reason: SteerReason,
        steer_message: String,
    },
    Finalized {
        receipt: SubagentVerifiedReceipt,
    },
}

/// Execution context passed to `EffectHandler::execute` with fenced heartbeat & cancellation signal.
#[derive(Clone)]
pub struct EffectExecutionContext {
    pub effect: OutboxRow,
    pub worker_id: String,
    pub cancel_rx: watch::Receiver<bool>,
    store: Arc<OutboxStore>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl EffectExecutionContext {
    #[cfg(test)]
    pub(crate) fn for_claim(store: Arc<OutboxStore>, effect: OutboxRow, worker_id: String) -> Self {
        Self {
            store,
            effect,
            worker_id,
            cancel_rx: watch::channel(false).1,
            clock: Arc::new(now_epoch_ms),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    pub fn heartbeat(&self) -> Result<(), RuntimeError> {
        let now = (self.clock)();
        self.store.heartbeat_fenced(
            &self.effect.effect_id,
            &self.worker_id,
            Some(self.effect.attempt_count),
            now,
        )
    }
}

pub trait EffectHandler: Send + Sync {
    fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a>;
}

#[derive(Debug, Clone)]
pub struct EffectWorkerConfig {
    pub concurrency: usize,
    pub exclude_restart_continuations: bool,
    pub worker_prefix: String,
}

impl Default for EffectWorkerConfig {
    fn default() -> Self {
        Self {
            concurrency: DEFAULT_EFFECT_WORKER_CONCURRENCY,
            exclude_restart_continuations: false,
            worker_prefix: String::from("effect-worker"),
        }
    }
}

type FinalizedHook = Arc<dyn Fn(&str, &SubagentVerifiedReceipt) + Send + Sync>;

struct PoolShared {
    store: Arc<OutboxStore>,
    receipt_gate: Arc<SubagentReceiptGate>,
    handler: Arc<dyn EffectHandler>,
    config: EffectWorkerConfig,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    in_flight: AtomicUsize,
    bounce_seq: AtomicI64,
    lanes: [Lane; 4],
    idle_notify: Notify,
    cancellations: Mutex<HashMap<String, watch::Sender<bool>>>,
    finalized_hook: Mutex<Option<FinalizedHook>>,
    heartbeater: Arc<PoolHeartbeater>,
    stopped: AtomicBool,
}

impl PoolShared {
    fn lane(&self, kind: OutboxLane) -> &Lane {
        match kind {
            OutboxLane::Primary => &self.lanes[0],
            OutboxLane::Control => &self.lanes[1],
            OutboxLane::TitleGeneration => &self.lanes[2],
            OutboxLane::Housekeeping => &self.lanes[3],
        }
    }

    async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        let (stop_heartbeat, heartbeat_rx) = watch::channel(false);
        let heartbeat = tokio::spawn(self.heartbeater.clone().run(
            self.store.clone(),
            self.clock.clone(),
            heartbeat_rx,
        ));
        let mut workers = JoinSet::new();
        let mut idx = 0;
        for lane in &self.lanes {
            for _ in 0..lane.soft {
                let worker_id = format!("{}-{idx}", self.config.worker_prefix);
                idx += 1;
                workers.spawn(consumer::worker_loop(
                    self.clone(),
                    worker_id,
                    shutdown.clone(),
                    lane.kind,
                ));
            }
        }
        while let Some(result) = workers.join_next().await {
            if let Err(err) = result {
                tracing::error!(error = %err, "outbox worker exited unexpectedly");
            }
        }
        // Workers also join all detached effects. Maintain their leases until settlement.
        stop_heartbeat.send_replace(true);
        let _ = heartbeat.await;
        drop(shutdown);
    }
}

/// Four-lane Outbox consumer pool with deterministic zero-sleep `drain()`.
pub struct EffectWorkerPool {
    shared: Arc<PoolShared>,
    shutdown_tx: watch::Sender<bool>,
    started: Mutex<bool>,
}

impl EffectWorkerPool {
    pub fn new(
        store: Arc<OutboxStore>,
        receipt_gate: Arc<SubagentReceiptGate>,
        handler: Arc<dyn EffectHandler>,
        config: EffectWorkerConfig,
    ) -> Self {
        let clock: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(now_epoch_ms);
        Self::with_clock(store, receipt_gate, handler, config, clock)
    }

    /// Use the provider budgets, with `COOP_EFFECT_<LANE>_{SOFT,HARD,SLOT_WAIT_MS}` overrides.
    pub fn for_providers(
        store: Arc<OutboxStore>,
        receipt_gate: Arc<SubagentReceiptGate>,
        handler: Arc<dyn EffectHandler>,
        config: EffectWorkerConfig,
    ) -> Self {
        Self::build(
            store,
            receipt_gate,
            handler,
            config,
            Arc::new(now_epoch_ms),
            lanes::providers(),
        )
    }

    pub fn with_clock(
        store: Arc<OutboxStore>,
        receipt_gate: Arc<SubagentReceiptGate>,
        handler: Arc<dyn EffectHandler>,
        config: EffectWorkerConfig,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        let lanes = lanes::fixed(config.concurrency);
        Self::build(store, receipt_gate, handler, config, clock, lanes)
    }

    fn build(
        store: Arc<OutboxStore>,
        receipt_gate: Arc<SubagentReceiptGate>,
        handler: Arc<dyn EffectHandler>,
        config: EffectWorkerConfig,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
        lanes: [Lane; 4],
    ) -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            shared: Arc::new(PoolShared {
                store,
                receipt_gate,
                handler,
                config,
                clock,
                in_flight: AtomicUsize::new(0),
                bounce_seq: AtomicI64::new(1),
                lanes,
                idle_notify: Notify::new(),
                cancellations: Mutex::new(HashMap::new()),
                finalized_hook: Mutex::new(None),
                heartbeater: Arc::new(PoolHeartbeater::new()),
                stopped: AtomicBool::new(false),
            }),
            shutdown_tx,
            started: Mutex::new(false),
        }
    }

    pub fn store(&self) -> &Arc<OutboxStore> {
        &self.shared.store
    }

    pub fn receipt_gate(&self) -> &Arc<SubagentReceiptGate> {
        &self.shared.receipt_gate
    }

    pub fn set_subagent_finalized_hook(&self, hook: FinalizedHook) {
        *self.shared.finalized_hook.lock() = Some(hook);
    }

    /// Explicit settlement for hosts supplying their own verification evidence.
    /// The normal consumer also uses this gate for registered scope checks.
    pub async fn settle_subagent_run(
        &self,
        input: EvaluateSettlementInput,
    ) -> Result<SubagentSettlementAction, RuntimeError> {
        let child = input.child_thread_id.clone();
        let outcome = self.shared.receipt_gate.evaluate_on_settlement(input).await;
        apply_receipt_gate(&self.shared, child.as_str(), outcome).await
    }

    pub fn start(&self) {
        let mut started = self.started.lock();
        let shutdown = self.shutdown_tx.subscribe();
        if *started || self.is_stopped() {
            return;
        }
        *started = true;
        tokio::spawn(self.shared.clone().run(shutdown));
        self.notify_available();
    }

    pub fn notify_lane(&self, lane: OutboxLane, n: usize) {
        self.shared.lane(lane).notify(n);
    }

    pub fn notify_available(&self) {
        self.notify_available_count(1);
    }

    pub fn notify_available_count(&self, count: usize) {
        for lane in &self.shared.lanes {
            lane.notify(count);
        }
    }

    pub fn signal_cancellations(&self, effect_ids: &[String]) {
        let map = self.shared.cancellations.lock();
        for id in effect_ids {
            if let Some(tx) = map.get(id) {
                let _ = tx.send(true);
            }
        }
        drop(map);
        self.notify_available();
    }

    /// Waits on notifications until no immediately claimable or in-flight effects remain.
    /// Returns an error if shutdown leaves claimable effects without consumers.
    pub async fn drain(&self) -> Result<(), RuntimeError> {
        self.notify_available();
        loop {
            let notified = self.shared.idle_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let in_flight = self.shared.in_flight.load(Ordering::Acquire);
            if in_flight == 0 {
                let stopped = self.is_stopped();
                let opts = claim_opts(&self.shared);
                let store = Arc::clone(&self.shared.store);
                let has_more = tokio::task::spawn_blocking(move || store.has_claimable_now(opts))
                    .await
                    .map_err(|e| RuntimeError::Effect {
                        effect: String::from("drain"),
                        reason: format!("join error: {e}"),
                    })??;
                if self.shared.in_flight.load(Ordering::Acquire) == 0 {
                    // A claim and its entire settlement may fit inside the SQLite
                    // read. Recheck any successors or retries from that attempt.
                    if notified.as_mut().enable() {
                        continue;
                    }
                    if !has_more {
                        return Ok(());
                    }
                    if stopped {
                        return Err(RuntimeError::Effect {
                            effect: String::from("drain"),
                            reason: String::from("worker pool stopped with claimable effects"),
                        });
                    }
                    // Admission may be cooling down. Its deadline will wake the lane.
                }
            }
            notified.await;
        }
    }

    pub(crate) fn request_shutdown(&self) {
        self.shared.stopped.store(true, Ordering::Release);
        for tx in self.shared.cancellations.lock().values() {
            tx.send_replace(true);
        }
        self.shutdown_tx.send_replace(true);
        self.shared.idle_notify.notify_waiters();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::Acquire)
    }

    pub async fn shutdown(&self) {
        self.request_shutdown();
        // The supervisor retains a receiver until all workers and the heartbeater exit.
        self.shutdown_tx.closed().await;
    }
}

impl Drop for EffectWorkerPool {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

fn claim_opts(shared: &PoolShared) -> ClaimPlanOptions {
    ClaimPlanOptions {
        now_ms: (shared.clock)(),
        // The shared planner reserves one slot beyond its housekeeping quota.
        concurrency: shared.lane(OutboxLane::Housekeeping).hard + 1,
        exclude_restart_continuations: shared.config.exclude_restart_continuations,
        max_running_title_generations_override: Some(shared.lane(OutboxLane::TitleGeneration).hard),
    }
}

#[path = "effect_consumer.rs"]
mod consumer;

async fn apply_receipt_gate(
    shared: &PoolShared,
    child_thread: &str,
    outcome: SubagentReceiptGateOutcome,
) -> Result<SubagentSettlementAction, RuntimeError> {
    match outcome {
        SubagentReceiptGateOutcome::Steer {
            reason,
            steer_message,
        } => {
            let now = (shared.clock)();
            let seq = shared.bounce_seq.fetch_add(1, Ordering::Relaxed);
            let steer_effect_id = format!("receipt-gate-steer:{child_thread}:{now}:{seq}");
            let run_id = format!("run:receipt-gate:{child_thread}:{now}:{seq}");
            let message_id = format!("msg:receipt-gate-steer:{child_thread}:{now}:{seq}");
            let decision = OutboxDecision {
                effect_id: steer_effect_id.clone(),
                thread_id: child_thread.into(),
                effect_type: OutboxEffectType::ProviderTurnSteer,
                payload: json!({
                    "runId": run_id,
                    "messageId": message_id,
                    "text": steer_message,
                    "reason": reason,
                    "steerMessage": steer_message,
                }),
            };
            let store = Arc::clone(&shared.store);
            let decision_clone = decision.clone();
            tokio::task::spawn_blocking(move || {
                store.enqueue("receipt-gate-bounce", &decision_clone, now)
            })
            .await
            .map_err(|e| RuntimeError::Effect {
                effect: steer_effect_id.clone(),
                reason: format!("join error: {e}"),
            })??;
            shared.lane(OutboxLane::Primary).notify(1);
            Ok(SubagentSettlementAction::Bounced {
                steer_effect_id,
                reason,
                steer_message,
            })
        }
        SubagentReceiptGateOutcome::Finalize { receipt } => {
            if let Some(hook) = shared.finalized_hook.lock().clone() {
                hook(child_thread, &receipt);
            }
            Ok(SubagentSettlementAction::Finalized { receipt })
        }
    }
}

fn now_epoch_ms() -> i64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static EPOCH: AtomicI64 = AtomicI64::new(0);
    let start = START.get_or_init(std::time::Instant::now);
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    lease_clock_ms(&EPOCH, start.elapsed().as_millis() as i64, wall)
}

// Advance deadlines on monotonic time after a wall-clock rollback. Accept
// forward wall time immediately, including sleep on platforms where Instant pauses.
fn lease_clock_ms(epoch: &AtomicI64, elapsed: i64, wall: i64) -> i64 {
    let offset = wall.saturating_sub(elapsed);
    let prior = epoch.fetch_max(offset, Ordering::Relaxed);
    prior.max(offset).saturating_add(elapsed)
}

#[test]
fn lease_clock_keeps_advancing_through_rollback_and_catches_up_on_resume() {
    let epoch = AtomicI64::new(0);
    assert_eq!(lease_clock_ms(&epoch, 0, 100_000), 100_000);
    assert_eq!(lease_clock_ms(&epoch, 30_000, 10), 130_000);
    assert_eq!(lease_clock_ms(&epoch, 30_001, 3_700_000), 3_700_000);
    assert_eq!(lease_clock_ms(&epoch, 30_011, 200_000), 3_700_010);
}
