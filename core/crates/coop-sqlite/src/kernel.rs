//! Coordinate database ownership, migration, read pools and serialized writes.
use crate::{
    PreRustBackupReceipt, SavepointUnit, SqliteError, SqlitePragmas, backup, migrations,
    reader_pool::ReaderPool,
    writer::{self, Writer},
};
use parking_lot::{Mutex,RwLock};
use rusqlite::{Connection, Transaction};
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct SqliteKernel {
    writer: Writer,
    readers: ReaderPool,
    maintenance: RwLock<()>,
    receipt: Option<PreRustBackupReceipt>,
    closing: AtomicBool,
    ownership: Mutex<Option<File>>,
}

impl SqliteKernel {
    pub fn open(db_path: &Path) -> Result<Self, SqliteError> {
        Self::open_with_options(db_path, backup::TakeoverOptions::default())
    }

    pub fn open_with_options(
        db_path: &Path,
        options: backup::TakeoverOptions,
    ) -> Result<Self, SqliteError> {
        let legacy = (db_path.file_name() == Some("statev2.sqlite".as_ref()))
            .then(|| db_path.with_file_name("state.sqlite"));
        Self::open_inner(db_path, legacy.as_deref(), options)
    }

    pub fn open_with_v1_fallback(
        db_path: &Path,
        legacy_v1_path: Option<&Path>,
    ) -> Result<Self, SqliteError> {
        Self::open_inner(db_path, legacy_v1_path, backup::TakeoverOptions::default())
    }

    fn open_inner(
        db_path: &Path,
        legacy_v1_path: Option<&Path>,
        options: backup::TakeoverOptions,
    ) -> Result<Self, SqliteError> {
        let ownership = backup::acquire(db_path)?;
        if !db_path.try_exists()?
            && let Some(legacy) = legacy_v1_path
            && legacy.try_exists()?
        {
            backup::import(db_path, legacy)?;
        }
        let existing = db_path.try_exists()?;
        let receipt = if existing {
            backup::takeover(db_path, options)?
        } else {
            None
        };
        let mut db = Connection::open(db_path)?;
        writer::configure(&db)?;
        let zero_copy = existing && receipt.is_none();
        if zero_copy {
            if migrations::pending_count(&migrations::history(&db)?)? != 0 {
                return Err(SqliteError::BackupIntegrityFailed {
                    reason: "migration ledger changed during zero-copy takeover".into(),
                });
            }
        } else {
            migrations::apply(&mut db)?;
        }
        let readers = ReaderPool::open(db_path)?;
        Ok(Self {
            writer: Writer::start(db, zero_copy)?,
            readers,
            maintenance: RwLock::new(()),
            receipt,
            closing: AtomicBool::new(false),
            ownership: Mutex::new(Some(ownership)),
        })
    }

    /// Only physical backups have a receipt. New and zero-copy databases return None.
    pub fn backup_receipt(&self) -> Option<&PreRustBackupReceipt> {
        self.receipt.as_ref()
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
        self.admit()?;
        self.writer.submit(job)
    }

    pub fn submit_write_sized<T, F>(&self, estimated_bytes: usize, job: F) -> Result<T, SqliteError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, SqliteError> + Send + 'static,
        T: Send + 'static,
    {
        self.admit()?;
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
        self.readers.read(query)
    }

    /// VACUUM may renumber rowids. No search reader may enter until FTS has been rebuilt.
    pub fn reclaim_database_space(&self) -> Result<u32,SqliteError>{
        self.admit()?;
        let _guard=self.maintenance.try_write().ok_or(SqliteError::Busy)?;
        self.writer.compact()
    }

    pub fn incremental_vacuum(&self, max_pages: u32) -> Result<u32, SqliteError> {
        self.submit_write(move |tx| {
            let limit = max_pages.min(SqlitePragmas::INCREMENTAL_VACUUM_MAX_PAGES);
            let pages = || tx.query_row("PRAGMA freelist_count", [], |r| r.get::<_, u32>(0));
            let before = pages()?;
            if limit == 0 || before == 0 {
                return Ok(0);
            }
            let mut stmt = tx.prepare(&format!("PRAGMA incremental_vacuum({limit})"))?;
            let mut rows = stmt.query([])?;
            while rows.next()?.is_some() {}
            Ok(before.saturating_sub(pages()?))
        })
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
