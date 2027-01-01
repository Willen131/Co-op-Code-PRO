//! A soft slot may resume claiming while a long-running effect retains its hard permit.
use super::*;
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, oneshot};
use tokio::time::Instant;

const INITIAL_BACKOFF: Duration = Duration::from_millis(25);
const MAX_BACKOFF: Duration = Duration::from_secs(2);

/// Count from before the SQLite transaction to the end of fenced settlement.
/// An empty or failed claim also releases its permit and wakes any drain waiters.
struct Flight {
    shared: Arc<PoolShared>,
    permit: Option<OwnedSemaphorePermit>,
}

impl Drop for Flight {
    fn drop(&mut self) {
        drop(self.permit.take());
        if self.shared.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.shared.idle_notify.notify_waiters();
        }
    }
}

struct Active {
    flight: Flight,
    lane: OutboxLane,
    effect_id: String,
    cancel: watch::Sender<bool>,
}

impl Drop for Active {
    fn drop(&mut self) {
        let shared = &self.flight.shared;
        let mut active = shared.cancellations.lock();
        if active
            .get(&self.effect_id)
            .is_some_and(|tx| tx.same_channel(&self.cancel))
        {
            active.remove(&self.effect_id);
        }
        shared.heartbeater.unregister(&self.effect_id, &self.cancel);
        drop(active);
        // Admission must see the returned capacity by the time a worker wakes.
        drop(self.flight.permit.take());
        wake_successors(shared, self.lane);
    }
}

fn wake_successors(shared: &PoolShared, lane: OutboxLane) {
    shared.lane(lane).notify(1);
    if matches!(lane, OutboxLane::Housekeeping | OutboxLane::Control) {
        let other = if lane == OutboxLane::Housekeeping {
            OutboxLane::Control
        } else {
            OutboxLane::Housekeeping
        };
        shared.lane(other).notify(1);
        shared.lane(OutboxLane::Primary).notify(1);
    }
}

fn register(
    flight: Flight,
    row: OutboxRow,
    worker_id: &str,
) -> Result<(Active, EffectExecutionContext), (Flight, Box<OutboxRow>)> {
    let shared = &flight.shared;
    let (cancel, cancel_rx) = watch::channel(false);
    // Serialize the two maps so cancellation always reaches the winning attempt.
    let mut active = shared.cancellations.lock();
    if row
        .lease_expires_at_ms
        .is_some_and(|exp| exp <= (shared.clock)())
        || !shared.heartbeater.register(
            &row,
            worker_id,
            shared.store.lease_ttl_ms(),
            cancel.clone(),
        )
    {
        drop(active);
        return Err((flight, Box::new(row)));
    }
    active.insert(row.effect_id.clone(), cancel.clone());
    if shared.stopped.load(Ordering::Acquire) {
        cancel.send_replace(true);
    }
    drop(active);
    let ctx = EffectExecutionContext {
        effect: row,
        worker_id: worker_id.to_owned(),
        cancel_rx,
        store: shared.store.clone(),
        clock: shared.clock.clone(),
    };
    let guard = Active {
        flight,
        lane: ctx.effect.effect_type.lane(),
        effect_id: ctx.effect.effect_id.clone(),
        cancel,
    };
    Ok((guard, ctx))
}

pub(super) async fn worker_loop(
    shared: Arc<PoolShared>,
    worker_id: String,
    mut shutdown: watch::Receiver<bool>,
    kind: OutboxLane,
) {
    let lane = shared.lane(kind);
    let mut jobs = JoinSet::new();
    let mut backoff = INITIAL_BACKOFF;
    if *shutdown.borrow() {
        return;
    }
    tokio::select! {
        _ = shutdown.changed() => return,
        _ = lane.wake.notified() => {}
    }
    loop {
        if shared.stopped.load(Ordering::Acquire) {
            break;
        }
        let mut notified = Box::pin(lane.wake.notified());
        notified.as_mut().enable();

        // Serialize capacity accounting through the post-commit admission callback.
        // Never hold the lock during execution, or count workers waiting for permits.
        let (lock, permit) = tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            pair = async {
                let lock = lane.claim.lock().await;
                let permit = lane.permits.clone().acquire_owned().await;
                (lock, permit)
            } => pair,
        };
        let Ok(permit) = permit else { break };
        if shared.stopped.load(Ordering::Acquire) {
            break;
        }
        shared.in_flight.fetch_add(1, Ordering::AcqRel);
        let flight = Flight {
            shared: shared.clone(),
            permit: Some(permit),
        };
        let store = shared.store.clone();
        let wid = worker_id.clone();
        let opts = claim_opts(&shared);
        let slots = lane.permits.clone();
        let result = tokio::task::spawn_blocking(move || {
            store.claim_in_lane(&wid, opts, Some((kind, slots)))
        })
        .await;
        let result = result.unwrap_or_else(|err| {
            Err(RuntimeError::Effect {
                effect: worker_id.clone(),
                reason: format!("claim join error: {err}"),
            })
        });
        if matches!(result, Ok((_, _, true))) {
            // Expiry recovery or corrupt payload removal may unblock another lane.
            for other in &shared.lanes {
                if other.kind != kind {
                    other.notify(1);
                }
            }
        }
        let wait = match result {
            Ok((Some(row), _, _)) => {
                drop(notified);
                backoff = INITIAL_BACKOFF;
                let (active, ctx) = match register(flight, row, &worker_id) {
                    Ok(pair) => pair,
                    Err((flight, row)) => {
                        drop(lock);
                        let store = shared.store.clone();
                        let owner = worker_id.clone();
                        let now = (shared.clock)();
                        let release = tokio::task::spawn_blocking(move || {
                            store.release_unregistered(&row, &owner, now)
                        })
                        .await;
                        if !matches!(release, Ok(Ok(()))) {
                            tracing::warn!(%worker_id, ?release, "cannot release unregistered lease");
                        }
                        drop(flight);
                        wake_successors(&shared, kind);
                        continue;
                    }
                };
                shared.store.record_claim(&ctx.effect);
                drop(lock);
                if lane.soft > 1 {
                    lane.notify(1);
                }
                while let Some(result) = jobs.try_join_next() {
                    report_exit(result);
                }
                let (done, completed) = oneshot::channel();
                jobs.spawn(async move {
                    execute(active, ctx).await;
                    let _ = done.send(());
                });
                // A timeout only returns this worker to the lane. The JoinSet still
                // owns the execution, its permit and its heartbeat registration.
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = tokio::time::timeout(lane.slot_wait, completed) => continue,
                }
            }
            Ok((None, next, _)) => {
                backoff = INITIAL_BACKOFF;
                next.map(|due| {
                    let delay = due.saturating_sub((shared.clock)()).clamp(1, 86_400_000);
                    Duration::from_millis(delay as u64)
                })
            }
            Err(err) => {
                tracing::warn!(%worker_id, ?backoff, error = %err, "outbox claim failed");
                let delay = backoff;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                Some(delay)
            }
        };
        drop(flight);
        drop(lock);
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = notified => continue,
            _ = async {
                match wait {
                    Some(delay) => tokio::time::sleep_until(Instant::now() + delay).await,
                    None => std::future::pending().await,
                }
            } => continue,
        }
    }
    while let Some(result) = jobs.join_next().await {
        report_exit(result);
    }
}

fn report_exit(result: Result<(), tokio::task::JoinError>) {
    if let Err(err) = result {
        tracing::error!(error = %err, "outbox settlement task exited unexpectedly");
    }
}

async fn execute(active: Active, ctx: EffectExecutionContext) {
    let shared = active.flight.shared.clone();
    let worker = ctx.worker_id.clone();
    let attempt = ctx.effect.attempt_count;
    let checkpoint = if ctx.effect.effect_type == OutboxEffectType::CheckpointCapture {
        ctx.effect.payload["runId"]
            .as_str()
            .map(|run| (ctx.effect.thread_id.clone(), run.to_owned()))
    } else {
        None
    };
    // Isolate handler and receipt verification panics so the attempt can be failed
    // under its own fence without terminating a worker or leaving a running row.
    let result = tokio::spawn(async move {
        let outcome = shared.handler.execute(ctx.clone()).await?;
        let row = &ctx.effect;
        if matches!(outcome, EffectOutcome::Succeeded)
            && !ctx.is_cancelled()
            && matches!(row.effect_type, OutboxEffectType::ProviderTurnStart | OutboxEffectType::ProviderTurnSteer)
            && let Ok(child) = coop_primitives::ThreadId::new(&row.thread_id)
            && let Some(input) = shared.receipt_gate.registered_scope_settlement(child.clone())
        {
            ctx.heartbeat()?;
            let outcome = shared.receipt_gate.evaluate_after_completion(input).await;
            apply_receipt_gate(&shared, child.as_str(), outcome).await?;
        }
        Ok::<_, RuntimeError>(outcome)
    })
    .await;
    let outcome = match result {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(err)) => EffectOutcome::Failed {
            reason: err.to_string(),
        },
        Err(err) => EffectOutcome::Failed {
            reason: format!("effect handler exited: {err}"),
        },
    };
    let shared = &active.flight.shared;
    let store = shared.store.clone();
    let id = active.effect_id.clone();
    let clock = shared.clock.clone();
    let result = tokio::task::spawn_blocking(move || {
        let now = clock();
        let terminal = !matches!(
            outcome,
            EffectOutcome::Retry { .. } | EffectOutcome::Cancelled
        );
        let settlement = match outcome {
            EffectOutcome::Succeeded => {
                store.succeed_fenced(&id, &worker, attempt, now)
            }
            EffectOutcome::Cancelled => store.cancel_fenced(&id, &worker, attempt, now),
            EffectOutcome::Retry { delay_ms, reason } => {
                let next = now.saturating_add(delay_ms.max(0));
                store.retry_fenced(&id, &worker, attempt, now, next, &reason)
            }
            EffectOutcome::Failed { reason } => {
                store.fail_fenced(&id, &worker, attempt, now, &reason)
            }
        };
        // A committed stop owns the final state. Never re-settle it or wake checkpoint waiters.
        if matches!(settlement, Err(RuntimeError::OutboxFenceViolation { .. }))
            && store.cancellation_committed(&id, attempt)
        {
            tracing::debug!(effect_id = %id, attempt, "stop committed before handler returned");
            return Ok(());
        }
        settlement?;
        // Wake after SQLite commit, while drain still counts this flight.
        if terminal
            && let Some((thread, run)) = checkpoint
            && let Some(wake) = store.checkpoint_settled.get()
        {
            wake(&thread, &run);
        }
        Ok::<_, RuntimeError>(())
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(effect_id = %active.effect_id, error = %err, "outbox settlement failed")
        }
        Err(err) => {
            tracing::warn!(effect_id = %active.effect_id, error = %err, "outbox settlement join failed")
        }
    }
}
