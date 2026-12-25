//! @layer L1
//! @purpose Isolate owned writer jobs and pinned read snapshots from the SQLite driver
//! @invariants One writer per owned database and no read-to-write upgrade
//! @public-surface SqliteWriterPort, SqliteReadPoolPort

use crate::{SavepointOutcome, SqliteError, WriteUnit};

/// The implementation owns the home lock from preflight through shutdown.
/// A competing opener must return ServerOwnsDatabase before backup or migration.
pub trait SqliteWriterPort: Send + Sync {
    /// Restricted writer view including reads on the same connection.
    type Writer;

    /// Submit to a bounded FIFO. Run on the sole writer under BEGIN IMMEDIATE
    /// with one savepoint per unit. On rollback discard staged hooks, cache
    /// changes and watermarks. Outer commit failure fails every unit.
    ///
    /// After COMMIT run successful hooks in commit and unit order before
    /// releasing the serializer or reporting success. A caller disappearing
    /// after work starts must not interrupt commit, rollback or publication.
    fn submit<T: Send + 'static>(
        &self,
        unit: WriteUnit<Self::Writer, T>,
    ) -> Result<SavepointOutcome<T>, SqliteError>;

    /// Close admission with ShuttingDown, settle accepted jobs, and release
    /// ownership only after snapshots and connections have closed.
    fn shutdown(&self) -> Result<(), SqliteError>;
}

pub trait SqliteReadPoolPort: Send + Sync {
    /// Read-only view with no access to transaction control.
    type Snapshot;

    /// Pin one snapshot for the full callback. Fallback to the writer is
    /// allowed only before BEGIN. A lost snapshot fails without replay.
    fn read<T: Send + 'static>(
        &self,
        query: impl FnOnce(&Self::Snapshot) -> Result<T, SqliteError> + Send + 'static,
    ) -> Result<T, SqliteError>;
}
