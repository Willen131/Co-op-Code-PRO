use std::collections::VecDeque;
use std::sync::Arc;

use crate::types::{HistoryChunk, PROTOCOL_VERSION, ResourceSnapshot};

pub const MAX_HISTORY_AGE_SECS: u64 = 3_600;
pub const HISTORY_RETENTION_MS: u64 = MAX_HISTORY_AGE_SECS * 1_000;
pub const MAX_HISTORY_SNAPSHOTS: usize = 3_600;
pub const MAX_HISTORY_ENTRIES: usize = 20_000;
pub const MAX_HISTORY_BYTES: usize = 64 * 1024 * 1024;
pub const HISTORY_CHUNK_SNAPSHOTS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryStats {
    pub snapshot_count: usize,
    pub entry_count: usize,
    pub estimated_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLimits {
    pub max_age_ms: u64,
    pub max_snapshots: usize,
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            max_age_ms: HISTORY_RETENTION_MS,
            max_snapshots: MAX_HISTORY_SNAPSHOTS,
            max_entries: MAX_HISTORY_ENTRIES,
            max_bytes: MAX_HISTORY_BYTES,
        }
    }
}

#[derive(Debug, Default)]
pub struct HistoryRing {
    snapshots: VecDeque<Arc<ResourceSnapshot>>,
    retained_entry_count: usize,
    retained_bytes: usize,
}

impl HistoryRing {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    pub fn stats(&self) -> HistoryStats {
        HistoryStats {
            snapshot_count: self.snapshots.len(),
            entry_count: self.retained_entry_count,
            estimated_bytes: self.retained_bytes,
        }
    }

    pub fn clear(&mut self) {
        self.snapshots.clear();
        self.retained_entry_count = 0;
        self.retained_bytes = 0;
    }

    pub fn record(&mut self, snapshot: &ResourceSnapshot) {
        self.record_with_limits(snapshot, HistoryLimits::default());
    }

    pub fn record_arc(&mut self, snapshot: Arc<ResourceSnapshot>) {
        self.record_arc_with_limits(snapshot, HistoryLimits::default());
    }

    pub fn record_with_limits(&mut self, snapshot: &ResourceSnapshot, limits: HistoryLimits) {
        let mut retained = snapshot.clone();
        retained.request_id = None;
        self.insert_arc(Arc::new(retained), limits);
    }

    pub fn record_arc_with_limits(
        &mut self,
        mut snapshot: Arc<ResourceSnapshot>,
        limits: HistoryLimits,
    ) {
        if snapshot.request_id.is_some() {
            Arc::make_mut(&mut snapshot).request_id = None;
        }
        self.insert_arc(snapshot, limits);
    }

    fn insert_arc(&mut self, retained: Arc<ResourceSnapshot>, limits: HistoryLimits) {
        let sampled_at_unix_ms = retained.sampled_at_unix_ms;
        let clock_moved_backward = self
            .snapshots
            .back()
            .is_some_and(|previous| previous.sampled_at_unix_ms > sampled_at_unix_ms);
        self.retained_entry_count = self
            .retained_entry_count
            .saturating_add(retained.retained_entry_count());
        self.retained_bytes = self
            .retained_bytes
            .saturating_add(retained.estimated_history_bytes());
        self.snapshots.push_back(retained);
        self.trim_to_limits(sampled_at_unix_ms, limits, clock_moved_backward);
    }

    fn trim_to_limits(&mut self, now_ms: u64, limits: HistoryLimits, clock_moved_backward: bool) {
        if clock_moved_backward {
            let mut future_entries = 0usize;
            let mut future_bytes = 0usize;
            self.snapshots.retain(|snapshot| {
                let keep = snapshot.sampled_at_unix_ms <= now_ms;
                if !keep {
                    future_entries = future_entries.saturating_add(snapshot.retained_entry_count());
                    future_bytes = future_bytes.saturating_add(snapshot.estimated_history_bytes());
                }
                keep
            });
            self.retained_entry_count = self.retained_entry_count.saturating_sub(future_entries);
            self.retained_bytes = self.retained_bytes.saturating_sub(future_bytes);
        }

        let oldest_allowed = now_ms.saturating_sub(limits.max_age_ms);
        while self.snapshots.front().is_some_and(|snapshot| {
            snapshot.sampled_at_unix_ms < oldest_allowed
                || self.snapshots.len() > limits.max_snapshots
                || self.retained_entry_count > limits.max_entries
                || self.retained_bytes > limits.max_bytes
        }) {
            if let Some(removed) = self.snapshots.pop_front() {
                self.retained_entry_count = self
                    .retained_entry_count
                    .saturating_sub(removed.retained_entry_count());
                self.retained_bytes = self
                    .retained_bytes
                    .saturating_sub(removed.estimated_history_bytes());
            }
        }
    }
}

impl HistoryRing {
    pub fn read_shared(&self, window_ms: u64, now_ms: u64) -> Vec<Arc<ResourceSnapshot>> {
        let started_at_ms = now_ms.saturating_sub(window_ms.min(HISTORY_RETENTION_MS));
        self.snapshots
            .iter()
            .filter(|snapshot| {
                snapshot.sampled_at_unix_ms >= started_at_ms
                    && snapshot.sampled_at_unix_ms <= now_ms
            })
            .cloned()
            .collect()
    }

    pub fn read(&self, window_ms: u64, now_ms: u64) -> Vec<ResourceSnapshot> {
        let started_at_ms = now_ms.saturating_sub(window_ms.min(HISTORY_RETENTION_MS));
        self.snapshots
            .iter()
            .filter(|snapshot| {
                snapshot.sampled_at_unix_ms >= started_at_ms
                    && snapshot.sampled_at_unix_ms <= now_ms
            })
            .map(|snapshot| (**snapshot).clone())
            .collect()
    }

    pub fn read_chunks(&self, request_id: &str, window_ms: u64, now_ms: u64) -> Vec<HistoryChunk> {
        let snapshots = self.read(window_ms, now_ms);
        paginate_history_chunks(request_id, snapshots, HISTORY_CHUNK_SNAPSHOTS)
    }
}

pub fn paginate_history_chunks(
    request_id: &str,
    snapshots: Vec<ResourceSnapshot>,
    chunk_size: usize,
) -> Vec<HistoryChunk> {
    let effective_chunk_size = chunk_size.max(1);
    if snapshots.is_empty() {
        return vec![HistoryChunk {
            version: PROTOCOL_VERSION,
            event_type: String::from("historyChunk"),
            request_id: request_id.to_owned(),
            done: true,
            snapshots,
        }];
    }

    let chunk_count = snapshots.len().div_ceil(effective_chunk_size);
    let mut chunks = Vec::with_capacity(chunk_count);
    let mut iter = snapshots.into_iter();
    for index in 0..chunk_count {
        let batch = iter
            .by_ref()
            .take(effective_chunk_size)
            .collect::<Vec<_>>();
        chunks.push(HistoryChunk {
            version: PROTOCOL_VERSION,
            event_type: String::from("historyChunk"),
            request_id: request_id.to_owned(),
            done: index + 1 == chunk_count,
            snapshots: batch,
        });
    }
    chunks
}
