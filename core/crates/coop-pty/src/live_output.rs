//! Bounded backpressure output reservation shared between the PTY reader and subscribers.

use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use parking_lot::{Condvar, Mutex};

use crate::window::{EVENT_OVERHEAD_BYTES, MAX_PENDING_BYTES, MAX_PENDING_CHUNKS, OutputFlowWindow};

// Equal reservations let subscribers release shared chunks in any order.
pub(crate) const READER_BUFFER_BYTES: usize =
    MAX_PENDING_BYTES / MAX_PENDING_CHUNKS - EVENT_OVERHEAD_BYTES;
// Bound reader wait so a stuck subscriber cannot freeze history or fill the PTY pipe.
pub(crate) const OUTPUT_RESERVE_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) enum ReserveOutcome {
    Chunk(Bytes),
    TimedOut,
    Closed,
}

#[derive(Default)]
pub(crate) struct LiveOutput {
    pub(crate) activity: OnceLock<tokio::sync::watch::Receiver<crate::ActivityStatus>>,
    window: Mutex<OutputFlowWindow>,
    available: Condvar,
}

struct OutputChunk(Box<[u8]>, Arc<LiveOutput>);

impl AsRef<[u8]> for OutputChunk {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for OutputChunk {
    fn drop(&mut self) {
        self.1.window.lock().ack_one();
        self.1.available.notify_one();
    }
}

impl LiveOutput {
    pub(crate) fn close(&self, alive: &AtomicBool) {
        let _window = self.window.lock();
        alive.store(false, Ordering::Release);
        self.available.notify_all();
    }

    pub(crate) fn reserve_with_timeout(
        self: &Arc<Self>,
        raw: &[u8],
        alive: &AtomicBool,
        timeout: Duration,
    ) -> ReserveOutcome {
        let mut window = self.window.lock();
        let deadline = Instant::now() + timeout;
        while !window.can_emit() && alive.load(Ordering::Acquire) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return ReserveOutcome::TimedOut;
            }
            let result = self.available.wait_for(&mut window, remaining);
            if result.timed_out() {
                if !alive.load(Ordering::Acquire) {
                    return ReserveOutcome::Closed;
                }
                if !window.can_emit() {
                    return ReserveOutcome::TimedOut;
                }
                break;
            }
        }
        if !alive.load(Ordering::Acquire) {
            return ReserveOutcome::Closed;
        }
        window.record_sent(READER_BUFFER_BYTES);
        drop(window);
        ReserveOutcome::Chunk(Bytes::from_owner(OutputChunk(raw.into(), Arc::clone(self))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::broadcast;

    #[test]
    fn live_output_holds_credit_until_last_subscriber_releases_chunk() {
        let output = Arc::new(LiveOutput::default());
        let alive = AtomicBool::new(true);
        let (tx, mut first) = broadcast::channel(MAX_PENDING_CHUNKS);
        let mut second = tx.subscribe();
        for _ in 0..MAX_PENDING_CHUNKS {
            let ReserveOutcome::Chunk(chunk) =
                output.reserve_with_timeout(b"data", &alive, OUTPUT_RESERVE_TIMEOUT)
            else {
                panic!("live session should accept a chunk");
            };
            assert_eq!(tx.send(chunk).ok(), Some(2));
        }
        assert_eq!(output.window.lock().pending_bytes(), MAX_PENDING_BYTES);
        let held = first.try_recv().ok();
        assert!(held.is_some());
        assert!(second.try_recv().is_ok());
        assert!(!output.window.lock().can_emit());
        // A stalled subscriber must time out instead of blocking the reader indefinitely.
        assert!(matches!(
            output.reserve_with_timeout(b"stalled", &alive, Duration::from_millis(20)),
            ReserveOutcome::TimedOut
        ));
        assert_eq!(output.window.lock().pending_bytes(), MAX_PENDING_BYTES);
        drop(held);
        assert!(output.window.lock().can_emit());
        drop(first);
        drop(second);
        assert_eq!(output.window.lock().pending_chunks(), 0);
        output.close(&alive);
        assert!(matches!(
            output.reserve_with_timeout(b"closed", &alive, OUTPUT_RESERVE_TIMEOUT),
            ReserveOutcome::Closed
        ));
    }
}
