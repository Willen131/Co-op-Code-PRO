//! Pool-level coalesced lease heartbeat coordinator (zero idle timers, 1 SQLite tx per batch)
//! Idle when no active leases (pure Notify); fenced by (worker_id, attempt_count, lease_expires_at)

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{Notify, watch};

use crate::effect_outbox_store::OutboxStore;
use coop_orchestrator::OutboxRow;

#[cfg(test)]
#[path = "effect_worker_heartbeat/tests.rs"]
mod tests;

const INITIAL_RETRY_MS: i64 = 25;
const MAX_RETRY_MS: i64 = 1_000;
type LeaseKey = (String, String, u32);

fn renewal_interval(ttl_ms: i64) -> i64 {
    (ttl_ms / 3).max(1)
}

struct ActiveLease {
    worker_id: String,
    attempt_count: u32,
    next_due_ms: i64,
    expires_at_ms: i64,
    retry_ms: i64,
    cancel_tx: watch::Sender<bool>,
}

impl ActiveLease {
    fn retry(&mut self, now: i64) -> bool {
        let remaining = self.expires_at_ms.saturating_sub(now);
        if remaining <= 0 {
            return false;
        }
        self.retry_ms = (self.retry_ms * 2).clamp(INITIAL_RETRY_MS, MAX_RETRY_MS);
        self.next_due_ms = now.saturating_add(self.retry_ms.min((remaining / 2).max(1)));
        true
    }
}

pub(super) struct PoolHeartbeater {
    leases: Mutex<HashMap<String, ActiveLease>>,
    notify: Notify,
}

impl PoolHeartbeater {
    pub(super) fn new() -> Self {
        Self {
            leases: Mutex::new(HashMap::new()),
            notify: Notify::new(),
        }
    }

    pub(super) fn register(
        &self,
        row: &OutboxRow,
        worker_id: &str,
        ttl_ms: i64,
        cancel_tx: watch::Sender<bool>,
    ) -> bool {
        let Some(expires_at_ms) = row.lease_expires_at_ms else {
            tracing::warn!(effect_id = %row.effect_id, "missing expiry for claimed lease");
            cancel_tx.send_replace(true);
            return false;
        };
        let mut leases = self.leases.lock();
        // Claim futures can resume in the opposite order from their SQLite commits.
        if let Some(current) = leases.get(&row.effect_id)
            && current.attempt_count >= row.attempt_count
        {
            if current.cancel_tx.same_channel(&cancel_tx) {
                return true;
            }
            drop(leases);
            cancel_tx.send_replace(true);
            return false;
        }
        let previous = leases.insert(
            row.effect_id.clone(),
            ActiveLease {
                worker_id: worker_id.to_owned(),
                attempt_count: row.attempt_count,
                next_due_ms: expires_at_ms.saturating_sub(ttl_ms - renewal_interval(ttl_ms)),
                expires_at_ms,
                retry_ms: 0,
                cancel_tx,
            },
        );
        drop(leases);
        if let Some(previous) = previous {
            previous.cancel_tx.send_replace(true);
        }
        self.notify.notify_one();
        true
    }

    pub(super) fn unregister(&self, effect_id: &str, cancel_tx: &watch::Sender<bool>) {
        let mut leases = self.leases.lock();
        if leases
            .get(effect_id)
            .is_none_or(|lease| !lease.cancel_tx.same_channel(cancel_tx))
        {
            return;
        }
        leases.remove(effect_id);
        drop(leases);
        self.notify.notify_one();
    }

    fn due(&self, now: i64, ttl_ms: i64) -> Vec<LeaseKey> {
        let cutoff = now.saturating_add(renewal_interval(ttl_ms) / 4);
        self.leases
            .lock()
            .iter()
            // A nearby healthy lease must not bypass another lease's retry backoff.
            .filter(|(_, l)| l.next_due_ms <= if l.retry_ms == 0 { cutoff } else { now })
            .map(|(id, l)| (id.clone(), l.worker_id.clone(), l.attempt_count))
            .collect()
    }

    fn settle_batch(
        &self,
        batch: &[LeaseKey],
        now: i64,
        ttl_ms: i64,
        confirmed: Option<HashSet<String>>,
    ) {
        let mut leases = self.leases.lock();
        for (id, worker, attempt) in batch {
            let Some(lease) = leases.get_mut(id) else {
                continue;
            };
            // A late SQLite result belongs only to the owner and attempt that sent it.
            if lease.worker_id != *worker || lease.attempt_count != *attempt {
                continue;
            }
            if let Some(fenced) = &confirmed {
                if !fenced.contains(id) {
                    lease.expires_at_ms = lease.expires_at_ms.max(now.saturating_add(ttl_ms));
                    lease.next_due_ms = now.saturating_add(renewal_interval(ttl_ms));
                    lease.retry_ms = 0;
                    continue;
                }
            } else if lease.retry(now) {
                continue;
            }
            lease.cancel_tx.send_replace(true);
            leases.remove(id);
            tracing::warn!(effect_id = %id, fenced = confirmed.is_some(), "outbox lease lost");
        }
    }

    async fn renew_due(&self, store: &Arc<OutboxStore>, clock: &(dyn Fn() -> i64 + Send + Sync)) {
        let now = clock();
        let ttl = store.lease_ttl_ms();
        let batch = Arc::new(self.due(now, ttl));
        if batch.is_empty() {
            return;
        }
        let writer = Arc::clone(store);
        let keys = Arc::clone(&batch);
        let result = tokio::task::spawn_blocking(move || writer.heartbeat_batch(&keys, now)).await;
        let failure = match result {
            Ok(Ok(fenced)) => {
                self.settle_batch(&batch, now, ttl, Some(fenced.into_iter().collect()));
                return;
            }
            Ok(Err(err)) => err.to_string(),
            Err(err) => err.to_string(),
        };
        tracing::warn!(error = %failure, count = batch.len(), "outbox heartbeat unavailable; backing off");
        self.settle_batch(&batch, clock(), ttl, None);
    }

    pub(super) async fn run(
        self: Arc<Self>,
        store: Arc<OutboxStore>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let next_due = self.leases.lock().values().map(|l| l.next_due_ms).min();
            let Some(earliest_due) = next_due else {
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => return,
                    _ = notified => continue,
                }
            };
            let now_ms = (clock)();
            if earliest_due > now_ms {
                let wait_ms = (earliest_due.saturating_sub(now_ms) as u64).min(86_400_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => return,
                    _ = notified => continue,
                    _ = tokio::time::sleep_until(deadline) => {}
                }
            }
            self.renew_due(&store, clock.as_ref()).await;
        }
    }
}
