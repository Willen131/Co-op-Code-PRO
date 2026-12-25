//! @layer L3
//! @purpose Pool-level coalesced lease heartbeat coordinator (zero idle timers, 1 SQLite tx per batch)
//! @invariants Idle when no active leases (pure Notify); fenced by (worker_id, attempt_count, lease_expires_at)

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{Notify, watch};

use crate::effect_outbox_store::OutboxStore;

struct ActiveLease {
    worker_id: String,
    attempt_count: u32,
    next_due_ms: i64,
    cancel_tx: watch::Sender<bool>,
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
        effect_id: String,
        worker_id: String,
        attempt_count: u32,
        next_due_ms: i64,
        cancel_tx: watch::Sender<bool>,
    ) {
        self.leases.lock().insert(
            effect_id,
            ActiveLease {
                worker_id,
                attempt_count,
                next_due_ms,
                cancel_tx,
            },
        );
        self.notify.notify_one();
    }

    pub(super) fn unregister(&self, effect_id: &str) {
        self.leases.lock().remove(effect_id);
        self.notify.notify_one();
    }

    pub(super) async fn run(
        self: Arc<Self>,
        store: Arc<OutboxStore>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let interval_ms = (store.lease_ttl_ms() / 3).max(50);
        let coalesce_window_ms = (interval_ms / 4).max(10);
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
            let now_hb = (clock)();
            let cutoff = now_hb.saturating_add(coalesce_window_ms);
            let due_batch: Vec<(String, String, u32)> = {
                let guard = self.leases.lock();
                guard
                    .iter()
                    .filter(|(_, l)| l.next_due_ms <= cutoff)
                    .map(|(id, l)| (id.clone(), l.worker_id.clone(), l.attempt_count))
                    .collect()
            };
            if due_batch.is_empty() {
                continue;
            }
            let store_clone = Arc::clone(&store);
            let batch_for_sql = due_batch.clone();
            let res =
                tokio::task::spawn_blocking(move || store_clone.heartbeat_batch(&batch_for_sql, now_hb))
                    .await;
            let mut guard = self.leases.lock();
            match res {
                Ok(Ok(failed_ids)) => {
                    let next_ms = now_hb.saturating_add(interval_ms);
                    for (id, _, attempt) in &due_batch {
                        if let Some(lease) = guard.get_mut(id)
                            && lease.attempt_count == *attempt
                        {
                            lease.next_due_ms = next_ms;
                        }
                    }
                    for failed in failed_ids {
                        if let Some(lease) = guard.remove(&failed) {
                            lease.cancel_tx.send_replace(true);
                            tracing::warn!(effect_id = %failed, "outbox coalesced heartbeat failed");
                        }
                    }
                }
                _ => {
                    for (id, _, _) in &due_batch {
                        if let Some(lease) = guard.remove(id) {
                            lease.cancel_tx.send_replace(true);
                        }
                    }
                }
            }
        }
    }
}
