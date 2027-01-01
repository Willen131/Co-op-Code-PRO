//! Each lane has fixed worker slots and a separate cap on unfinished effects.
use std::sync::Arc;
use std::time::Duration;

use coop_primitives::OutboxLane;
use tokio::sync::{Mutex, Notify, Semaphore};

pub(super) struct Lane {
    pub kind: OutboxLane,
    pub soft: usize,
    pub hard: usize,
    pub slot_wait: Duration,
    pub wake: Notify,
    pub permits: Arc<Semaphore>,
    pub claim: Mutex<()>,
}

impl Lane {
    pub(super) fn new(kind: OutboxLane, soft: usize, hard: usize, slot_wait: Duration) -> Self {
        Self {
            kind,
            soft: soft.min(hard),
            hard,
            slot_wait,
            wake: Notify::new(),
            permits: Arc::new(Semaphore::new(hard)),
            claim: Mutex::new(()),
        }
    }

    fn provider(kind: OutboxLane, name: &str, soft: usize, hard: usize, wait_ms: usize) -> Self {
        let value = |suffix: &str, default: usize, max: usize| {
            std::env::var(format!("COOP_EFFECT_{name}_{suffix}"))
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|n| (1..=max).contains(n))
                .unwrap_or(default)
        };
        // A provider pool always reserves one Primary slot for foreground work.
        let minimum = if kind == OutboxLane::Primary { 2 } else { 1 };
        Self::new(
            kind,
            value("SOFT", soft, 1024),
            value("HARD", hard, 1024).max(minimum),
            Duration::from_millis(value("SLOT_WAIT_MS", wait_ms, 86_400_000) as u64),
        )
    }

    pub(super) fn notify(&self, count: usize) {
        for _ in 0..count.min(self.soft) {
            self.wake.notify_one();
        }
    }
}

// Keep Primary and Control first for compatibility with existing worker IDs.
pub(super) fn providers() -> [Lane; 4] {
    use OutboxLane::*;
    [
        Lane::provider(Primary, "PRIMARY", 20, 64, 10_000),
        Lane::provider(Control, "CONTROL", 8, 16, 30_000),
        Lane::provider(TitleGeneration, "TITLE_GENERATION", 3, 3, 30_000),
        Lane::provider(Housekeeping, "HOUSEKEEPING", 4, 8, 30_000),
    ]
}

pub(super) fn fixed(concurrency: usize) -> [Lane; 4] {
    use OutboxLane::*;
    let fixed = |lane, count| Lane::new(lane, count, count, Duration::from_secs(30));
    let background = concurrency.saturating_sub(1).max(1);
    [
        fixed(Primary, concurrency.max(1)),
        fixed(Control, 1),
        fixed(TitleGeneration, background),
        fixed(Housekeeping, background),
    ]
}
