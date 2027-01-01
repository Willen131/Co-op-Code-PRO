//! Output backpressure window and subscriber batch queue (`OutputProtocol.ts`).

use std::collections::VecDeque;
use std::time::Duration;

use bytes::Bytes;

/// Maximum unacknowledged chunks in flight per stream (`OutputProtocol.ts:16`).
pub const MAX_PENDING_CHUNKS: usize = 8;
/// Maximum unacknowledged bytes in flight per stream (`OutputProtocol.ts:17`).
pub const MAX_PENDING_BYTES: usize = 64 * 1024;
/// Fixed envelope charge per event so tiny events cannot bypass byte budgets (`OutputProtocol.ts:19`).
pub const EVENT_OVERHEAD_BYTES: usize = 128;
/// Maximum queued bytes per slow subscriber before resync/eviction (`OutputProtocol.ts:141`).
pub const MAX_QUEUE_BYTES: usize = 8 * 1024 * 1024;
/// Coalescing window for rapid PTY callbacks such as ConPTY (`OutputProtocol.ts:144`).
pub const BATCH_COALESCE_WINDOW: Duration = Duration::from_millis(2);

/// Per-stream in-flight ACK window enforcing both chunk-count and byte caps.
#[derive(Debug, Clone)]
pub struct OutputFlowWindow {
    max_chunks: usize,
    max_bytes: usize,
    event_overhead: usize,
    sizes: VecDeque<usize>,
    pending_bytes: usize,
}

impl Default for OutputFlowWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputFlowWindow {
    pub fn new() -> Self {
        Self::with_limits(MAX_PENDING_CHUNKS, MAX_PENDING_BYTES, EVENT_OVERHEAD_BYTES)
    }

    pub fn with_limits(max_chunks: usize, max_bytes: usize, event_overhead: usize) -> Self {
        Self {
            max_chunks,
            max_bytes,
            event_overhead,
            sizes: VecDeque::new(),
            pending_bytes: 0,
        }
    }

    pub fn max_chunks(&self) -> usize {
        self.max_chunks
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn event_overhead(&self) -> usize {
        self.event_overhead
    }

    pub fn pending_chunks(&self) -> usize {
        self.sizes.len()
    }

    pub fn pending_bytes(&self) -> usize {
        self.pending_bytes
    }

    pub fn is_full(&self) -> bool {
        self.sizes.len() >= self.max_chunks || self.pending_bytes >= self.max_bytes
    }

    pub fn can_emit(&self) -> bool {
        !self.is_full()
    }

    /// Records a sent chunk of `payload_bytes` plus `event_overhead`.
    /// Returns `true` if the window remains open for another emission.
    pub fn record_sent(&mut self, payload_bytes: usize) -> bool {
        let charged = payload_bytes.saturating_add(self.event_overhead);
        self.sizes.push_back(charged);
        self.pending_bytes = self.pending_bytes.saturating_add(charged);
        self.can_emit()
    }

    /// Acknowledges the oldest in-flight chunk in FIFO order.
    /// Returns `true` iff the window transitioned from full to open.
    pub fn ack_one(&mut self) -> bool {
        let was_full = self.is_full();
        if let Some(size) = self.sizes.pop_front() {
            self.pending_bytes = self.pending_bytes.saturating_sub(size);
        }
        was_full && self.can_emit()
    }

    pub fn reset(&mut self) {
        self.sizes.clear();
        self.pending_bytes = 0;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueuedOutputEvent {
    Output(Bytes),
    Lifecycle(Bytes),
}

impl QueuedOutputEvent {
    pub fn is_lifecycle(&self) -> bool {
        matches!(self, Self::Lifecycle(_))
    }

    pub fn payload_len(&self) -> usize {
        match self {
            Self::Output(data) | Self::Lifecycle(data) => data.len(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePushResult {
    Enqueued { urgent: bool },
    Overflowed,
}

/// Bounded subscriber queue with 2 ms coalescing and 64 KiB batch flushing.
pub struct OutputBatchQueue {
    max_queue_bytes: usize,
    max_batch_bytes: usize,
    event_overhead: usize,
    pending: VecDeque<(QueuedOutputEvent, usize)>,
    queued_bytes: usize,
    lifecycle_count: usize,
}

impl Default for OutputBatchQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputBatchQueue {
    pub fn new() -> Self {
        Self {
            max_queue_bytes: MAX_QUEUE_BYTES,
            max_batch_bytes: MAX_PENDING_BYTES,
            event_overhead: EVENT_OVERHEAD_BYTES,
            pending: VecDeque::new(),
            queued_bytes: 0,
            lifecycle_count: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    pub fn is_urgent(&self) -> bool {
        self.lifecycle_count > 0 || self.queued_bytes >= self.max_batch_bytes
    }

    pub fn push(&mut self, event: QueuedOutputEvent) -> QueuePushResult {
        let size = event.payload_len().saturating_add(self.event_overhead);
        let is_lifecycle = event.is_lifecycle();
        self.pending.push_back((event, size));
        self.queued_bytes = self.queued_bytes.saturating_add(size);
        if is_lifecycle {
            self.lifecycle_count = self.lifecycle_count.saturating_add(1);
        }
        // Mirror OutputProtocol.ts:199: a single oversized head snapshot is exempt.
        let head_size = self.pending.front().map_or(0, |(_, s)| *s);
        if self.queued_bytes.saturating_sub(head_size) > self.max_queue_bytes {
            self.clear();
            return QueuePushResult::Overflowed;
        }
        QueuePushResult::Enqueued { urgent: self.is_urgent() }
    }

    /// Takes at least the head event, plus additional FIFO events fitting within `max_batch_bytes`.
    pub fn drain_batch(&mut self) -> Option<Vec<QueuedOutputEvent>> {
        let (first, first_size) = self.pending.pop_front()?;
        if first.is_lifecycle() {
            self.lifecycle_count = self.lifecycle_count.saturating_sub(1);
        }
        let mut batch_bytes = first_size;
        let mut batch = vec![first];
        while let Some((_, next_size)) = self.pending.front() {
            if batch_bytes.saturating_add(*next_size) > self.max_batch_bytes {
                break;
            }
            if let Some((event, sz)) = self.pending.pop_front() {
                if event.is_lifecycle() {
                    self.lifecycle_count = self.lifecycle_count.saturating_sub(1);
                }
                batch_bytes = batch_bytes.saturating_add(sz);
                batch.push(event);
            }
        }
        self.queued_bytes = self.queued_bytes.saturating_sub(batch_bytes);
        Some(batch)
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.queued_bytes = 0;
        self.lifecycle_count = 0;
    }
}
