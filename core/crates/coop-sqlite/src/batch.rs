//! @layer L1
//! @purpose Bound FIFO group commits and isolate each writer job
//! @invariants Barriers run alone and an oversized head can always progress
//! @public-surface WriteUnit, PostCommitHook, SavepointOutcome, GroupCommitPolicy

use crate::SqliteError;

/// Executed exactly once for a successful unit after COMMIT, in writer order,
/// while the serializer is still held. Must never re-enter the writer.
pub type PostCommitHook = Box<dyn FnOnce() + Send + 'static>;

/// The hook captures only publication work staged by this savepoint.
pub type WriteJob<W, T> =
    Box<dyn FnOnce(&mut W) -> Result<(T, Option<PostCommitHook>), SqliteError> + Send + 'static>;

pub struct WriteUnit<W, T> {
    pub estimated_bytes: usize,
    /// Ordinary commands, migrations and maintenance are barriers.
    pub barrier: bool,
    pub run: WriteJob<W, T>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SavepointOutcome<T> {
    Committed(T),
    RolledBack(SqliteError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupCommitPolicy {
    pub max_units: usize,
    pub max_bytes: usize,
    pub max_queued: usize,
    pub max_hold_ms: u64,
}

impl Default for GroupCommitPolicy {
    fn default() -> Self {
        Self {
            max_units: 64,
            max_bytes: 1_048_576,
            max_queued: 256,
            max_hold_ms: 100,
        }
    }
}

impl GroupCommitPolicy {
    pub fn can_enqueue(&self, waiting: usize) -> bool {
        waiting < self.max_queued
    }

    /// Size the ready prefix without waiting for additional jobs. Check the
    /// hold budget again between savepoints while draining that prefix.
    pub fn batch_len<W, T>(&self, ready: &[WriteUnit<W, T>]) -> usize {
        let mut bytes = 0usize;
        for (index, unit) in ready.iter().take(self.max_units).enumerate() {
            if unit.barrier {
                return index.max(1);
            }
            let Some(total) = bytes.checked_add(unit.estimated_bytes) else {
                return index;
            };
            if total > self.max_bytes {
                return index.max(1);
            }
            bytes = total;
        }
        ready.len().min(self.max_units)
    }

    pub fn hold_expired(&self, elapsed_ms: u64) -> bool {
        elapsed_ms >= self.max_hold_ms
    }
}
