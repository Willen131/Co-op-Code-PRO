//! Negotiated pre-ready progress. No timer or task may extend the startup deadline.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::{ControlFrame, emit_control_frame};

// Repeated SQLite VM instructions can be much faster than the control pipe.
const REPORT_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Cursor {
    seq: u64,
    previous: Option<(&'static str, Instant)>,
}

impl Cursor {
    fn advance(&mut self, stage: &'static str, now: Instant) -> Option<u64> {
        if let Some((last, when)) = self.previous
            && stage == last
            && now.saturating_duration_since(when) < REPORT_INTERVAL
        {
            return None;
        }
        self.seq = self.seq.checked_add(1)?;
        self.previous = Some((stage, now));
        Some(self.seq)
    }
}

pub(super) struct Startup {
    negotiated: bool,
    cursor: Mutex<Cursor>,
}

impl Startup {
    pub(super) fn new(negotiated: bool) -> Arc<Self> {
        Arc::new(Self {
            negotiated,
            cursor: Mutex::default(),
        })
    }

    pub(super) fn stage(&self, stage: &'static str) {
        self.report(stage, false);
    }

    pub(super) fn sqlite(self: &Arc<Self>) -> impl Fn(&'static str) + Send + Sync + 'static {
        let startup = Arc::clone(self);
        move |stage| startup.report(stage, true)
    }

    fn report(&self, stage: &'static str, heavy: bool) {
        // Keep assignment and emission ordered even if a writer thread signals progress.
        let mut cursor = self.cursor.lock();
        let Some(seq) = cursor.advance(stage, Instant::now()) else {
            return;
        };
        tracing::info!(stage, seq, heavy, "server startup");
        if self.negotiated {
            emit_control_frame(&ControlFrame::StartupProgress {
                pid: std::process::id(),
                seq,
                stage: stage.to_owned(),
                heavy,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_work_is_rate_limited_but_transitions_are_immediate() {
        let start = Instant::now();
        let mut cursor = Cursor::default();
        assert_eq!(cursor.advance("backup", start), Some(1));
        assert_eq!(cursor.advance("backup", start + REPORT_INTERVAL / 2), None);
        let next = start + REPORT_INTERVAL;
        assert_eq!(cursor.advance("backup", next), Some(2));
        assert_eq!(cursor.advance("verify", next), Some(3));
        assert_eq!(cursor.advance("verify", next), None);
    }
}
