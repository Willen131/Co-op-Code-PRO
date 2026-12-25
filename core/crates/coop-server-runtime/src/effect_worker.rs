//! @layer L3
//! @purpose 4-worker 2-lane Effect Outbox consumer pool with fenced heartbeats, live SubagentReceiptGate wiring, and zero-sleep drain()
//! @invariants TitleGeneration capped at concurrency-1; lease_owner fencing; SubagentReceiptGate::evaluate_on_settlement live-wired; zero sleeps/polling in drain()
//! @public-surface EffectExecutionContext, EffectOutcome, EffectHandler, SubagentSettlementAction, EffectWorkerConfig, EffectWorkerPool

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
    OutboxRow, ProcessLossReconciliationPlan,
};
use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::RuntimeError;
pub use crate::effect_outbox_store::{DEFAULT_LEASE_TTL_MS, OutboxStore};
#[path = "effect_worker_heartbeat.rs"]
mod heartbeat;
use heartbeat::PoolHeartbeater;

pub type BoxEffectFuture<'a> =
    Pin<Box<dyn Future<Output = Result<EffectOutcome, RuntimeError>> + Send + 'a>>;

/// Outcome reported by an `EffectHandler` for a claimed outbox row.
#[derive(Debug, Clone)]
pub enum EffectOutcome {
    Succeeded,
    Cancelled,
    Retry { delay_ms: i64, reason: String },
    Failed { reason: String },
    /// Live-wired hook: invokes `SubagentReceiptGate::evaluate_on_settlement` immediately.
    SettledSubagent(Box<EvaluateSettlementInput>),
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
    work_notify: Notify,
    idle_notify: Notify,
    cancellations: Mutex<HashMap<String, watch::Sender<bool>>>,
    finalized_hook: Mutex<Option<FinalizedHook>>,
    heartbeater: Arc<PoolHeartbeater>,
    stopped: AtomicBool,
}

/// 4-worker 2-lane Outbox consumer pool with deterministic zero-sleep `drain()`.
pub struct EffectWorkerPool {
    shared: Arc<PoolShared>,
    shutdown_tx: watch::Sender<bool>,
    handles: Mutex<Vec<JoinHandle<()>>>,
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

    pub fn with_clock(
        store: Arc<OutboxStore>,
        receipt_gate: Arc<SubagentReceiptGate>,
        handler: Arc<dyn EffectHandler>,
        config: EffectWorkerConfig,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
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
                work_notify: Notify::new(),
                idle_notify: Notify::new(),
                cancellations: Mutex::new(HashMap::new()),
                finalized_hook: Mutex::new(None),
                heartbeater: Arc::new(PoolHeartbeater::new()),
                stopped: AtomicBool::new(false),
            }),
            shutdown_tx,
            handles: Mutex::new(Vec::new()),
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

    /// Startup recovery: requeues the 10 replay-safe running effects and cancels the 8 process-bound effects.
    pub fn reconcile_on_startup(&self) -> Result<ProcessLossReconciliationPlan, RuntimeError> {
        let now = (self.shared.clock)();
        let plan = self.shared.store.reconcile_after_process_loss(now)?;
        if !plan.requeue_ids.is_empty() {
            self.notify_available();
        }
        Ok(plan)
    }

    /// Live-wired `SubagentReceiptGate::evaluate_on_settlement` production entry point.
    /// On `Steer`, enqueues a `provider-turn.steer` outbox effect to bounce the child thread;
    /// on `Finalize`, invokes the finalized hook and returns the verified receipt.
    pub async fn settle_subagent_run(
        &self,
        input: EvaluateSettlementInput,
    ) -> Result<SubagentSettlementAction, RuntimeError> {
        evaluate_and_apply_receipt_gate(&self.shared, input, None).await
    }

    /// Starts `config.concurrency` (default 4) background worker tasks.
    pub fn start(&self) {
        let mut handles = self.handles.lock();
        if !handles.is_empty() {
            return;
        }
        let hb_coord = Arc::clone(&self.shared.heartbeater);
        let hb_store = Arc::clone(&self.shared.store);
        let hb_clock = Arc::clone(&self.shared.clock);
        let hb_shutdown = self.shutdown_tx.subscribe();
        handles.push(tokio::spawn(async move {
            hb_coord.run(hb_store, hb_clock, hb_shutdown).await;
        }));
        let count = self.shared.config.concurrency.max(1);
        for idx in 0..count {
            let shared = Arc::clone(&self.shared);
            let shutdown_rx = self.shutdown_tx.subscribe();
            let worker_id = format!("{}-{idx}", shared.config.worker_prefix);
            handles.push(tokio::spawn(async move {
                worker_loop(shared, worker_id, shutdown_rx).await;
            }));
        }
        self.notify_available();
    }

    pub fn notify_available(&self) {
        self.shared.work_notify.notify_one();
    }

    pub fn notify_available_count(&self, count: usize) {
        let n = count.min(self.shared.config.concurrency.max(1));
        for _ in 0..n {
            self.shared.work_notify.notify_one();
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
        self.shared.work_notify.notify_one();
    }

    /// Deterministically awaits completion of all immediately claimable and in-flight effects
    /// using `Notify` coordination (zero sleeps, zero polling!).
    pub async fn drain(&self) -> Result<(), RuntimeError> {
        self.notify_available();
        loop {
            let notified = self.shared.idle_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let in_flight = self.shared.in_flight.load(Ordering::Acquire);
            if in_flight == 0 {
                let opts = claim_opts(&self.shared);
                let store = Arc::clone(&self.shared.store);
                let has_more = tokio::task::spawn_blocking(move || store.has_claimable_now(opts))
                    .await
                    .map_err(|e| RuntimeError::Effect {
                        effect: String::from("drain"),
                        reason: format!("join error: {e}"),
                    })??;
                if !has_more && self.shared.in_flight.load(Ordering::Acquire) == 0 {
                    return Ok(());
                }
                self.notify_available();
            }
            notified.await;
        }
    }

    pub(crate) fn request_shutdown(&self) {
        self.shared.stopped.store(true, Ordering::Release);
        for tx in self.shared.cancellations.lock().values() {
            tx.send_replace(true);
        }
        let _ = self.shutdown_tx.send(true);
        self.shared.work_notify.notify_waiters();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::Acquire)
    }

    pub async fn shutdown(&self) {
        self.request_shutdown();
        let handles = {
            let mut guard = self.handles.lock();
            std::mem::take(&mut *guard)
        };
        for h in handles {
            let _ = h.await;
        }
    }
}

fn claim_opts(shared: &PoolShared) -> ClaimPlanOptions {
    ClaimPlanOptions {
        now_ms: (shared.clock)(),
        concurrency: shared.config.concurrency,
        exclude_restart_continuations: shared.config.exclude_restart_continuations,
        max_running_title_generations_override: None,
    }
}

const INITIAL_CLAIM_ERROR_BACKOFF_MS: u64 = 25;
const MAX_CLAIM_ERROR_BACKOFF_MS: u64 = 2_000;

async fn worker_loop(shared: Arc<PoolShared>, worker_id: String, mut shutdown_rx: watch::Receiver<bool>) {
    let mut claim_error_backoff_ms = INITIAL_CLAIM_ERROR_BACKOFF_MS;
    loop {
        if *shutdown_rx.borrow() || shared.stopped.load(Ordering::Acquire) {
            return;
        }
        let notified = shared.work_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        shared.in_flight.fetch_add(1, Ordering::AcqRel);
        let opts = claim_opts(&shared);
        let opts_now_ms = opts.now_ms;
        let store = Arc::clone(&shared.store);
        let wid = worker_id.clone();
        let claimed = tokio::task::spawn_blocking(move || store.claim_next_with_wake(&wid, opts)).await;
        let row = match claimed {
            Ok(Ok((Some(row), _))) => {
                claim_error_backoff_ms = INITIAL_CLAIM_ERROR_BACKOFF_MS;
                shared.work_notify.notify_one();
                row
            }
            Ok(Ok((None, next_wake_at_ms))) => {
                claim_error_backoff_ms = INITIAL_CLAIM_ERROR_BACKOFF_MS;
                let remaining = shared.in_flight.fetch_sub(1, Ordering::AcqRel) - 1;
                if remaining == 0 {
                    shared.idle_notify.notify_waiters();
                }
                match next_wake_at_ms {
                    Some(due_ms) => {
                        let wait_ms = due_ms.saturating_sub(opts_now_ms).max(1) as u64;
                        let deadline = tokio::time::Instant::now()
                            + std::time::Duration::from_millis(wait_ms.min(86_400_000));
                        tokio::select! {
                            biased;
                            _ = shutdown_rx.changed() => return,
                            _ = notified => continue,
                            _ = tokio::time::sleep_until(deadline) => continue,
                        }
                    }
                    None => {
                        tokio::select! {
                            biased;
                            _ = shutdown_rx.changed() => return,
                            _ = notified => continue,
                        }
                    }
                }
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    worker_id = %worker_id,
                    backoff_ms = claim_error_backoff_ms,
                    error = %err,
                    "outbox claim_next failed; backing off"
                );
                let remaining = shared.in_flight.fetch_sub(1, Ordering::AcqRel) - 1;
                if remaining == 0 {
                    shared.idle_notify.notify_waiters();
                }
                let backoff = std::time::Duration::from_millis(claim_error_backoff_ms);
                claim_error_backoff_ms =
                    claim_error_backoff_ms.saturating_mul(2).min(MAX_CLAIM_ERROR_BACKOFF_MS);
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => continue,
                    _ = notified => continue,
                    _ = shutdown_rx.changed() => return,
                }
            }
            Err(join_err) => {
                tracing::warn!(
                    worker_id = %worker_id,
                    backoff_ms = claim_error_backoff_ms,
                    error = %join_err,
                    "outbox claim_next task join failed; backing off"
                );
                let remaining = shared.in_flight.fetch_sub(1, Ordering::AcqRel) - 1;
                if remaining == 0 {
                    shared.idle_notify.notify_waiters();
                }
                let backoff = std::time::Duration::from_millis(claim_error_backoff_ms);
                claim_error_backoff_ms =
                    claim_error_backoff_ms.saturating_mul(2).min(MAX_CLAIM_ERROR_BACKOFF_MS);
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => continue,
                    _ = notified => continue,
                    _ = shutdown_rx.changed() => return,
                }
            }
        };

        let (cancel_tx, cancel_rx) = watch::channel(false);
        shared
            .cancellations
            .lock()
            .insert(row.effect_id.clone(), cancel_tx.clone());
        if shared.stopped.load(Ordering::Acquire) {
            cancel_tx.send_replace(true);
        }

        let ctx = EffectExecutionContext {
            effect: row.clone(),
            worker_id: worker_id.clone(),
            cancel_rx,
            store: Arc::clone(&shared.store),
            clock: Arc::clone(&shared.clock),
        };
        let hb_interval_ms = (shared.store.lease_ttl_ms() / 3).max(50);
        let first_hb_due = (shared.clock)().saturating_add(hb_interval_ms);
        shared.heartbeater.register(
            row.effect_id.clone(),
            worker_id.clone(),
            row.attempt_count,
            first_hb_due,
            cancel_tx,
        );
        let outcome = shared.handler.execute(ctx).await;
        shared.cancellations.lock().remove(&row.effect_id);

        // Keep lease heartbeats alive across receipt-gate verification before settling SQLite.
        let settled_outcome = match outcome {
            Ok(EffectOutcome::SettledSubagent(input)) => {
                let source_run_id = row
                    .source_run_id
                    .as_deref()
                    .or_else(|| row.payload.get("runId").and_then(serde_json::Value::as_str));
                match evaluate_and_apply_receipt_gate(&shared, *input, source_run_id).await {
                    Ok(_) => Ok(EffectOutcome::Succeeded),
                    Err(err) => Err(err),
                }
            }
            other => other,
        };

        shared.heartbeater.unregister(&row.effect_id);
        let now = (shared.clock)();
        let store_settle = Arc::clone(&shared.store);
        let eff_id = row.effect_id.clone();
        let wid_settle = worker_id.clone();
        let attempt = row.attempt_count;
        let settle_res = match settled_outcome {
            Ok(EffectOutcome::Succeeded | EffectOutcome::SettledSubagent(_)) => {
                tokio::task::spawn_blocking(move || {
                    store_settle.succeed_fenced(&eff_id, &wid_settle, attempt, now)
                })
                .await
            }
            Ok(EffectOutcome::Cancelled) => {
                tokio::task::spawn_blocking(move || {
                    store_settle.cancel_fenced(&eff_id, &wid_settle, attempt, now)
                })
                .await
            }
            Ok(EffectOutcome::Retry { delay_ms, reason }) => {
                let next_at = now.saturating_add(delay_ms.max(0));
                tokio::task::spawn_blocking(move || {
                    store_settle.retry_fenced(&eff_id, &wid_settle, attempt, now, next_at, &reason)
                })
                .await
            }
            Ok(EffectOutcome::Failed { reason }) => {
                tokio::task::spawn_blocking(move || {
                    store_settle.fail_fenced(&eff_id, &wid_settle, attempt, now, &reason)
                })
                .await
            }
            Err(err) => {
                let msg = err.to_string();
                tokio::task::spawn_blocking(move || {
                    store_settle.fail_fenced(&eff_id, &wid_settle, attempt, now, &msg)
                })
                .await
            }
        };
        match settle_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    effect_id = %row.effect_id,
                    worker_id = %worker_id,
                    error = %err,
                    "failed to settle outbox effect status"
                );
            }
            Err(join_err) => {
                tracing::warn!(
                    effect_id = %row.effect_id,
                    worker_id = %worker_id,
                    error = %join_err,
                    "outbox settlement task join failed"
                );
            }
        }

        let remaining = shared.in_flight.fetch_sub(1, Ordering::AcqRel) - 1;
        shared.work_notify.notify_one();
        if remaining == 0 {
            shared.idle_notify.notify_waiters();
        }
    }
}

async fn evaluate_and_apply_receipt_gate(
    shared: &PoolShared,
    input: EvaluateSettlementInput,
    source_run_id: Option<&str>,
) -> Result<SubagentSettlementAction, RuntimeError> {
    let child_thread = input.child_thread_id.as_str().to_owned();
    match shared.receipt_gate.evaluate_on_settlement(input).await {
        SubagentReceiptGateOutcome::Steer {
            reason,
            steer_message,
        } => {
            let now = (shared.clock)();
            let seq = shared.bounce_seq.fetch_add(1, Ordering::Relaxed);
            let steer_effect_id = format!("receipt-gate-steer:{child_thread}:{now}:{seq}");
            let run_id = source_run_id
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("run:receipt-gate:{child_thread}:{now}:{seq}"));
            let message_id = format!("msg:receipt-gate-steer:{child_thread}:{now}:{seq}");
            let decision = OutboxDecision {
                effect_id: steer_effect_id.clone(),
                thread_id: child_thread,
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
            shared.work_notify.notify_one();
            Ok(SubagentSettlementAction::Bounced {
                steer_effect_id,
                reason,
                steer_message,
            })
        }
        SubagentReceiptGateOutcome::Finalize { receipt } => {
            if let Some(hook) = shared.finalized_hook.lock().clone() {
                hook(&child_thread, &receipt);
            }
            Ok(SubagentSettlementAction::Finalized { receipt })
        }
    }
}

fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
