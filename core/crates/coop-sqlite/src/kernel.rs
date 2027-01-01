//! Coordinate database ownership, migration, read pools and serialized writes.
use crate::{
    PreRustBackupReceipt, SavepointUnit, SqliteError, backup,
    maintenance::checked_database_size,
    open_progress::{Progress, Recovery},
    reader_pool::ReaderPool,
    writer::{self, DeferredIndexPolicy, Writer},
};
use parking_lot::{Mutex, RwLock};
use rusqlite::{Connection, Transaction};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct SqliteKernel {
    writer: Writer,
    readers: ReaderPool,
    maintenance: RwLock<()>,
    receipt: Option<PreRustBackupReceipt>,
    closing: AtomicBool,
    ownership: Mutex<Option<backup::DatabaseOwnership>>,
    recovery: Recovery,
}

impl SqliteKernel {
    pub fn open(db_path: &Path) -> Result<Self, SqliteError> {
        Self::open_with_options(db_path, backup::TakeoverOptions::default())
    }

    /// Observe actual startup work. The callback must not reenter SQLite.
    pub fn open_with_progress(
        db_path: &Path,
        report: impl Fn(&'static str) + Send + Sync + 'static,
    ) -> Result<Self, SqliteError> {
        Self::open_profile(
            db_path,
            backup::TakeoverOptions::default(),
            DeferredIndexPolicy::default(),
            Progress::new(report),
        )
    }

    /// Observe VM work on reads and writes submitted by the boot recovery closure.
    pub fn with_recovery_progress<T>(
        &self,
        report: impl Fn(&'static str) + Send + Sync + 'static,
        recover: impl FnOnce() -> T,
    ) -> T {
        self.recovery.scope(Progress::new(report), recover)
    }

    pub fn open_with_options(
        db_path: &Path,
        options: backup::TakeoverOptions,
    ) -> Result<Self, SqliteError> {
        Self::open_with_deferred_index_policy(db_path, options, DeferredIndexPolicy::default())
    }

    pub fn open_with_deferred_index_policy(
        db_path: &Path,
        options: backup::TakeoverOptions,
        index_policy: DeferredIndexPolicy,
    ) -> Result<Self, SqliteError> {
        Self::open_profile(db_path, options, index_policy, Progress::default())
    }

    fn open_profile(
        db_path: &Path,
        options: backup::TakeoverOptions,
        index_policy: DeferredIndexPolicy,
        progress: Progress,
    ) -> Result<Self, SqliteError> {
        let legacy = (db_path.file_name() == Some("statev2.sqlite".as_ref()))
            .then(|| db_path.with_file_name("state.sqlite"));
        Self::open_inner(db_path, legacy.as_deref(), options, index_policy, progress)
    }

    pub fn open_with_v1_fallback(
        db_path: &Path,
        legacy_v1_path: Option<&Path>,
    ) -> Result<Self, SqliteError> {
        Self::open_inner(
            db_path,
            legacy_v1_path,
            backup::TakeoverOptions::default(),
            DeferredIndexPolicy::default(),
            Progress::default(),
        )
    }

    fn open_inner(
        db_path: &Path,
        legacy_v1_path: Option<&Path>,
        options: backup::TakeoverOptions,
        index_policy: DeferredIndexPolicy,
        progress: Progress,
    ) -> Result<Self, SqliteError> {
        // Reject damaged files without creating a lock, then recheck under ownership.
        checked_database_size(db_path)?;
        let ownership = backup::acquire(db_path)?;
        let mut size = checked_database_size(db_path)?;
        if let Err(error) = backup::cleanup_interrupted(db_path) {
            tracing::warn!(%error, "could not remove all abandoned SQLite staging files");
        }
        if size.is_none()
            && let Some(legacy) = legacy_v1_path
            && checked_database_size(legacy)?.is_some()
        {
            backup::import(db_path, legacy, &progress)?;
            size = checked_database_size(db_path)?;
        }
        let takeover = if let Some(bytes) = size {
            backup::takeover(db_path, bytes, options, &progress)?
        } else {
            backup::Takeover::default()
        };
        let mut db = Connection::open(db_path)?;
        if takeover.large && takeover.receipt.is_some() {
            progress.advanced("sqlite_migration");
        }
        if size.is_some() {
            progress.watch(&db, "sqlite_migration");
        }
        writer::configure(&db)?;
        backup::migrate(db_path, &mut db, size, &takeover, &progress)?;
        progress.detach(&db);
        let readers = ReaderPool::open(db_path)?;
        Ok(Self {
            writer: Writer::start(db, takeover.large, index_policy)?,
            readers,
            maintenance: RwLock::new(()),
            receipt: takeover.receipt,
            closing: AtomicBool::new(false),
            ownership: Mutex::new(Some(ownership)),
            recovery: Recovery::default(),
        })
    }

    /// Only physical backups have a receipt. New and zero-copy databases return None.
    pub fn backup_receipt(&self) -> Option<&PreRustBackupReceipt> {
        self.receipt.as_ref()
    }

    pub fn deferred_indexes_remaining(&self) -> usize {
        self.writer.deferred_indexes_remaining()
    }

    /// A process-local cache key for projection_projects. Sample it before
    /// loading a fresh snapshot and recheck it before serving cached grants.
    pub fn project_generation(&self) -> u64 {
        self.writer.project_generation()
    }

    pub fn flush_deferred_indexes(&self) -> Result<usize, SqliteError> {
        self.admit()?;
        self.writer.flush_deferred_indexes()
    }

    /// Finish the startup write burst before advertising the server as ready.
    /// Large databases keep their existing interruptible index scheduler.
    pub fn finish_startup(&self) -> Result<(), SqliteError> {
        self.admit()?;
        self.writer.finish_startup()
    }

    fn admit(&self) -> Result<(), SqliteError> {
        if self.closing.load(Ordering::Acquire) {
            Err(SqliteError::ShuttingDown)
        } else {
            Ok(())
        }
    }

    pub fn submit_write<T, F>(&self, job: F) -> Result<T, SqliteError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, SqliteError> + Send + 'static,
        T: Send + 'static,
    {
        self.submit_write_sized(0, job)
    }

    pub fn submit_write_sized<T, F>(&self, estimated_bytes: usize, job: F) -> Result<T, SqliteError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, SqliteError> + Send + 'static,
        T: Send + 'static,
    {
        self.admit()?;
        if let Some(progress) = self.recovery.current() {
            return self
                .writer
                .submit_sized(estimated_bytes, move |tx| progress.observe(tx, || job(tx)));
        }
        self.writer.submit_sized(estimated_bytes, job)
    }

    pub fn submit_savepoint_batch(
        &self,
        units: Vec<SavepointUnit>,
    ) -> Result<Vec<Result<(), SqliteError>>, SqliteError> {
        self.admit()?;
        self.writer.batch(units)
    }

    pub fn read<T, F>(&self, query: F) -> Result<T, SqliteError>
    where
        F: FnOnce(&Connection) -> Result<T, SqliteError> + Send,
    {
        self.admit()?;
        let _guard = self.maintenance.read_recursive();
        if let Some(progress) = self.recovery.current() {
            return self.readers.read(|db| progress.observe(db, || query(db)));
        }
        self.readers.read(query)
    }

    /// Incremental reclaim keeps rowids stable and can run with live WAL readers.
    /// Only legacy conversion needs exclusive access while it rebuilds FTS.
    pub fn reclaim_database_space(&self) -> Result<u32, SqliteError> {
        let (mode, free) = self.read(|db| {
            let stat = |sql| db.query_row(sql, [], |r| r.get::<_, u32>(0));
            Ok((stat("PRAGMA auto_vacuum")?, stat("PRAGMA freelist_count")?))
        })?;
        if mode == 2 {
            // Cap the request at its starting snapshot. Let queued writes run
            // between batches instead of chasing newly freed pages forever.
            let mut reclaimed = 0;
            while reclaimed < free {
                let pages = self.incremental_vacuum(free - reclaimed)?;
                if pages == 0 {
                    break;
                }
                reclaimed += pages;
            }
            return Ok(reclaimed);
        }
        let _guard = self.maintenance.try_write().ok_or(SqliteError::Busy)?;
        self.writer.compact()
    }

    pub fn incremental_vacuum(&self, max_pages: u32) -> Result<u32, SqliteError> {
        self.submit_write(move |tx| Ok(crate::maintenance::incremental(tx, max_pages)?))
    }

    pub fn shutdown(&self) -> Result<(), SqliteError> {
        if self.writer.is_current() || self.readers.is_current() {
            return Err(SqliteError::WriteRejected {
                reason: "shutdown from SQLite callback".into(),
            });
        }
        self.closing.store(true, Ordering::Release);
        let mut ownership = self.ownership.lock();
        let result = self.writer.shutdown();
        self.readers.close();
        ownership.take();
        result
    }
}

impl Drop for SqliteKernel {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
