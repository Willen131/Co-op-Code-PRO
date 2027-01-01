//! PublishLane commit-to-publish lock, ShellChangeLog, and ProviderCommitBatch snapshot coalescing & queue
//! PublishLane guarantees PubSub + ShellChangeLog order matches SQLite commit order; 4 snapshot types batched up to 64 units / 1 MiB / 100ms hold

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use coop_contracts::OrchestrationDomainEvent;
use coop_orchestrator::MAX_CHANGED_AGGREGATES;
use coop_primitives::EventSequence;
use parking_lot::{Condvar, Mutex};

use crate::RuntimeError;

pub const PROVIDER_BATCH_MAX_UNITS: usize = 64;
pub const PROVIDER_BATCH_MAX_BYTES: usize = 1_048_576;
pub const PROVIDER_BATCH_HOLD_MS: u64 = 100;
pub const PROVIDER_BATCH_MAX_QUEUED: usize = 256;

/// Returns `true` for the exact 4 high-frequency snapshot event types eligible for `ProviderCommitBatch`.
pub fn is_batchable_snapshot_type(event_type: &str) -> bool {
    matches!(
        event_type,
        "node.updated"
            | "message.updated"
            | "turn-item.updated"
            | "turn_item.updated"
            | "plan.updated"
    )
}

/// Commit-to-publish ordering lock acquired INSIDE SQLite tx before `COMMIT`
/// and held across post-commit `PubSub` + `ShellChangeLog` publication.
#[derive(Clone, Default)]
pub struct PublishLane {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl PublishLane {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn acquire_blocking(&self) -> PublishLaneGuard {
        let (lock, cvar) = &*self.inner;
        let mut held = lock.lock();
        while *held {
            cvar.wait(&mut held);
        }
        *held = true;
        PublishLaneGuard {
            inner: Arc::clone(&self.inner),
        }
    }
}

pub struct PublishLaneGuard {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for PublishLaneGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.inner;
        let mut held = lock.lock();
        *held = false;
        cvar.notify_one();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellChangeEntry {
    pub aggregate_kind: String,
    pub aggregate_id: String,
    pub sequence: EventSequence,
}

#[derive(Debug, Default)]
struct ShellChangeLogInner {
    max_entries: usize,
    earliest_covered_sequence: Option<EventSequence>,
    latest_sequence: EventSequence,
    order: VecDeque<(String, String)>,
    entries: HashMap<(String, String), EventSequence>,
}

/// Bounded in-memory change log (`MAX_CHANGED_AGGREGATES = 50`) for incremental shell resume.
#[derive(Clone)]
pub struct ShellChangeLog {
    inner: Arc<Mutex<ShellChangeLogInner>>,
}

impl Default for ShellChangeLog {
    fn default() -> Self {
        Self::new(MAX_CHANGED_AGGREGATES)
    }
}

impl ShellChangeLog {
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ShellChangeLogInner {
                max_entries: max_entries.max(1),
                ..Default::default()
            })),
        }
    }

    pub fn record(&self, aggregate_kind: &str, aggregate_id: &str, sequence: EventSequence) {
        let mut guard = self.inner.lock();
        // Other writers can bypass this sink. Never claim coverage across a
        // missing commit, even if a later publication reaches the DB watermark.
        if sequence <= guard.latest_sequence {
            return;
        }
        if guard.earliest_covered_sequence.is_none()
            || guard.latest_sequence.next() != Some(sequence)
        {
            guard.entries.clear();
            guard.order.clear();
            guard.earliest_covered_sequence = Some(sequence);
        }
        guard.latest_sequence = sequence;
        let key = (aggregate_kind.to_owned(), aggregate_id.to_owned());
        if guard.entries.contains_key(&key) {
            guard.order.retain(|k| k != &key);
        }
        guard.order.push_back(key.clone());
        guard.entries.insert(key, sequence);
        while guard.entries.len() > guard.max_entries {
            if let Some(evicted) = guard.order.pop_front()
                && let Some(evicted_seq) = guard.entries.remove(&evicted)
                && let Some(next_seq) = evicted_seq.next()
            {
                guard.earliest_covered_sequence = Some(
                    guard
                        .earliest_covered_sequence
                        .map_or(next_seq, |curr| curr.max(next_seq)),
                );
            }
        }
    }

    pub fn latest_sequence(&self) -> EventSequence {
        self.inner.lock().latest_sequence
    }

    pub fn changes_since(&self, after_sequence: EventSequence) -> Option<Vec<ShellChangeEntry>> {
        let guard = self.inner.lock();
        Self::covered_changes(&guard, after_sequence, guard.latest_sequence)
    }

    /// The caller pins a SQLite snapshot before consulting the log. A
    /// publication racing either side of that read invalidates the fast path.
    pub fn changes_through(
        &self,
        after_sequence: EventSequence,
        high_water: EventSequence,
    ) -> Option<Vec<ShellChangeEntry>> {
        Self::covered_changes(&self.inner.lock(), after_sequence, high_water)
    }

    fn covered_changes(
        guard: &ShellChangeLogInner,
        after_sequence: EventSequence,
        high_water: EventSequence,
    ) -> Option<Vec<ShellChangeEntry>> {
        if guard.latest_sequence != high_water
            || after_sequence > high_water
            || guard
                .earliest_covered_sequence
                .is_some_and(|earliest| after_sequence.0 < earliest.0.saturating_sub(1))
        {
            return None;
        }
        let mut changed: Vec<ShellChangeEntry> = guard
            .entries
            .iter()
            .filter(|&(_, &seq)| seq > after_sequence)
            .map(|((kind, id), &seq)| ShellChangeEntry {
                aggregate_kind: kind.clone(),
                aggregate_id: id.clone(),
                sequence: seq,
            })
            .collect();
        changed.sort_by_key(|e| e.sequence);
        Some(changed)
    }
}

#[derive(Debug, Clone)]
pub struct ProviderSnapshotUnit {
    pub thread_id: String,
    pub entity_id: String,
    pub event: OrchestrationDomainEvent,
    pub estimated_bytes: usize,
    pub fail_savepoint_reason: Option<String>,
    pub(crate) payload_json: Option<String>,
}

impl ProviderSnapshotUnit {
    pub fn new(
        thread_id: impl Into<String>,
        entity_id: impl Into<String>,
        event: OrchestrationDomainEvent,
    ) -> Self {
        let payload_json = serde_json::to_string(&event.payload).ok();
        let estimated_bytes = payload_json.as_ref().map_or(128, String::len);
        Self {
            thread_id: thread_id.into(),
            entity_id: entity_id.into(),
            event,
            estimated_bytes,
            fail_savepoint_reason: None,
            payload_json,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderBatchUnitOutcome {
    Committed(EventSequence),
    RolledBack(String),
}

/// Intra-stream coalescing preserving exact entity first-appearance order:
/// an earlier snapshot of `(event_type, entity_id)` is superseded by a later snapshot
/// ONLY IF no other entity makes its first appearance in between.
pub fn coalesce_snapshot_stream(units: Vec<ProviderSnapshotUnit>) -> Vec<ProviderSnapshotUnit> {
    snapshot_groups(units)
        .into_iter()
        .filter_map(|mut group| group.pop())
        .collect()
}

pub(crate) fn snapshot_groups(units: Vec<ProviderSnapshotUnit>) -> Vec<Vec<ProviderSnapshotUnit>> {
    let mut out: Vec<Vec<ProviderSnapshotUnit>> = Vec::with_capacity(units.len());
    let mut first_seen: HashSet<(String, String, String)> = HashSet::new();
    let mut last_idx_by_key: HashMap<(String, String, String), usize> = HashMap::new();
    let mut new_entity_epoch: Vec<usize> = Vec::with_capacity(units.len());
    let mut current_epoch = 0usize;

    for unit in units {
        let key = (
            unit.thread_id.clone(),
            unit.event.event_type.clone(),
            unit.entity_id.clone(),
        );
        if first_seen.insert(key.clone()) {
            current_epoch += 1;
            let idx = out.len();
            out.push(vec![unit]);
            new_entity_epoch.push(current_epoch);
            last_idx_by_key.insert(key, idx);
            continue;
        }
        if let Some(&prev_idx) = last_idx_by_key.get(&key)
            && new_entity_epoch[prev_idx] == current_epoch
        {
            out[prev_idx].push(unit);
        } else {
            let idx = out.len();
            out.push(vec![unit]);
            new_entity_epoch.push(current_epoch);
            last_idx_by_key.insert(key, idx);
        }
    }
    out
}

/// Manages queued high-frequency provider snapshots with 64-unit / 1 MiB / 100ms hold limits
/// and per-thread write barriers for ordinary commands.
pub struct ProviderCommitBatch {
    queue: Mutex<VecDeque<ProviderSnapshotUnit>>,
    pub(crate) waiting_writers: AtomicUsize,

    max_units: usize,
    max_bytes: usize,
    max_queued: usize,
    max_hold: Duration,
}

impl Default for ProviderCommitBatch {
    fn default() -> Self {
        Self::new(
            PROVIDER_BATCH_MAX_UNITS,
            PROVIDER_BATCH_MAX_BYTES,
            PROVIDER_BATCH_MAX_QUEUED,
            Duration::from_millis(PROVIDER_BATCH_HOLD_MS),
        )
    }
}

impl ProviderCommitBatch {
    pub fn new(max_units: usize, max_bytes: usize, max_queued: usize, max_hold: Duration) -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            waiting_writers: AtomicUsize::new(0),

            max_units: max_units.max(1),
            max_bytes: max_bytes.max(1),
            max_queued: max_queued.max(1),
            max_hold,
        }
    }

    pub fn enqueue(&self, unit: ProviderSnapshotUnit) -> Result<usize, RuntimeError> {
        if !is_batchable_snapshot_type(&unit.event.event_type) {
            return Err(RuntimeError::EventSink {
                reason: format!(
                    "event type `{}` is not batchable in ProviderCommitBatch",
                    unit.event.event_type
                ),
            });
        }
        let mut q = self.queue.lock();
        if q.len() >= self.max_queued {
            return Err(RuntimeError::EventSink {
                reason: format!("ProviderCommitBatch queue full ({})", self.max_queued),
            });
        }
        q.push_back(unit);
        Ok(q.len())
    }

    pub fn pending_len(&self) -> usize {
        self.queue.lock().len()
    }

    pub fn has_pending_for(&self, threads: &[String]) -> bool {
        let q = self.queue.lock();
        q.iter().any(|u| threads.iter().any(|t| t == &u.thread_id))
    }

    pub(crate) fn take_raw_batch(&self, started: Instant) -> Vec<ProviderSnapshotUnit> {
        let mut q = self.queue.lock();
        if q.is_empty() {
            return Vec::new();
        }
        let mut raw = Vec::new();
        let mut bytes = 0usize;
        while raw.len() < self.max_units {
            if !raw.is_empty()
                && self.waiting_writers.load(Ordering::Acquire) > 0
                && started.elapsed() >= self.max_hold
            {
                break;
            }
            let Some(front) = q.front() else { break };
            if !raw.is_empty() && bytes.saturating_add(front.estimated_bytes) > self.max_bytes {
                break;
            }
            if let Some(unit) = q.pop_front() {
                bytes = bytes.saturating_add(unit.estimated_bytes);
                raw.push(unit);
            }
        }
        raw
    }

    pub(crate) fn requeue_front(&self, units: Vec<ProviderSnapshotUnit>) {
        if units.is_empty() {
            return;
        }
        let mut q = self.queue.lock();
        for unit in units.into_iter().rev() {
            q.push_front(unit);
        }
    }
}

#[cfg(test)]
mod shell_log_tests {
    use super::{EventSequence as Seq, ShellChangeLog};

    #[test]
    fn coverage_requires_contiguous_publication_and_exact_high_water() {
        let log = ShellChangeLog::new(2);
        assert_eq!(log.changes_through(Seq(0), Seq(1)), None);
        log.record("thread", "a", Seq(4));
        log.record("project", "p", Seq(5));
        log.record("thread", "a", Seq(6));
        assert_eq!(log.changes_through(Seq(2), Seq(6)), None);
        assert_eq!(log.changes_through(Seq(3), Seq(5)), None);
        assert_eq!(log.changes_through(Seq(3), Seq(7)), None);
        assert_eq!(log.changes_since(Seq(i64::MAX)), None);
        let changes = log.changes_through(Seq(3), Seq(6)).unwrap_or_default();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].aggregate_id, "p");
        assert_eq!(changes[1].sequence, Seq(6));
        log.record("thread", "b", Seq(7));
        assert_eq!(log.changes_since(Seq(4)), None);
        assert_eq!(log.changes_since(Seq(5)).unwrap_or_default().len(), 2);
        log.record("thread", "b", Seq(9));
        log.record("thread", "late", Seq(8));
        assert_eq!(log.changes_since(Seq(7)), None);
        assert_eq!(log.changes_since(Seq(8)).unwrap_or_default().len(), 1);
    }
}
