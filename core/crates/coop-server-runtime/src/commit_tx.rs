//! Represent the write guard and post-transaction replay or publish result.
use super::*;

#[path = "commit_tx/queue.rs"]
pub(crate) mod queue;
#[path = "commit_tx/links.rs"]
pub(crate) mod links;
#[path = "commit_tx/settle.rs"]
pub(crate) mod settle;
#[path = "commit_tx/rollback.rs"]
pub(crate) mod rollback;
#[path = "commit_tx/branch.rs"]
pub(crate) mod branch;
#[path = "commit_tx/delegation.rs"]
pub(crate) mod delegation;
#[path = "commit_tx/delivery.rs"]
pub(crate) mod delivery;
#[path="commit_tx/import.rs"]
pub(crate) mod import;

pub(super) struct WaitingWriterGuard<'a> {
    pub(super) counter: &'a std::sync::atomic::AtomicUsize,
}

impl Drop for WaitingWriterGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) enum CommitTxOutput {
    Replayed(EventSequence),
    Committed {
        result_sequence: EventSequence,
        events: Vec<SequencedEvent>,
        cancelled_effect_ids: Vec<String>,
        enqueued_effects: usize,
    },
}
