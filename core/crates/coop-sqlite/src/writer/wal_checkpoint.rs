//! Checkpoint passively after 16 MiB at idle, or 128 MiB under sustained load.
//! A failed checkpoint retries on the next write burst. Truncate after quiet.
//! Only the writer releases queued work. No lock spans SQLite I/O.

use parking_lot::{Condvar, Mutex};
use rusqlite::{Connection, OpenFlags, ffi};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const CHECKPOINT_BYTES: usize = 16 * 1024 * 1024;
const HIGH_WATER_BYTES: usize = 128 * 1024 * 1024;

#[derive(Default)]
struct State {
    outstanding: usize,
    bytes: usize,
    drained: bool,
    retry_bytes: usize,
    truncate: bool,
    closed: bool,
}

impl State {
    fn due(&self) -> bool {
        !self.closed
            && ((self.bytes >= CHECKPOINT_BYTES
                && self.bytes.saturating_add(self.retry_bytes) >= HIGH_WATER_BYTES)
                || (self.drained
                    && self.outstanding == 0
                    && (self.truncate
                        || self.bytes >= CHECKPOINT_BYTES
                        || (self.retry_bytes > 0 && self.bytes > 0))))
    }
}

struct Request {
    truncate: bool,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct CheckpointGate {
    state: Mutex<State>,
    wake: Condvar,
    #[cfg(test)]
    completed: Mutex<Option<std::sync::mpsc::Sender<bool>>>,
}

impl CheckpointGate {
    // Count before sending, including producers waiting for channel capacity.
    pub(super) fn submitted(&self) {
        let mut state = self.state.lock();
        state.outstanding += 1;
        state.truncate = false;
    }

    pub(super) fn submission_failed(&self) {
        self.state.lock().outstanding -= 1;
        self.wake.notify_one();
    }

    pub(super) fn close(&self) {
        self.state.lock().closed = true;
        self.wake.notify_one();
    }

    fn wait_until_due(&self) -> bool {
        let mut state = self.state.lock();
        while !state.closed && !state.due() {
            self.wake.wait(&mut state);
        }
        !state.closed
    }

    #[cfg(test)]
    fn claim(&self) -> bool {
        self.claim_request().is_some()
    }

    fn claim_request(&self) -> Option<Request> {
        let mut state = self.state.lock();
        if !state.due() {
            return None;
        }
        // A busy reader can leave frames behind. Only new writes rearm us.
        let bytes = std::mem::take(&mut state.bytes).saturating_add(state.retry_bytes);
        Some(Request {
            truncate: std::mem::take(&mut state.truncate),
            bytes,
        })
    }

    fn run(&self, path: &str) {
        while self.wait_until_due() {
            let db = open_checkpoint_connection(path);
            // Opening the connection can race a new burst of submissions.
            let Some(request) = self.claim_request() else {
                continue;
            };
            let completed = match db {
                Ok(db) if request.truncate => db
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .is_ok_and(|busy| busy == 0),
                Ok(db) => super::passive_checkpoint(&db),
                Err(err) => {
                    tracing::warn!(error = %err, "could not open checkpoint connection");
                    false
                }
            };
            // Keep retry debt separate from bytes published while SQLite was
            // running. Never spin on a pinned reader or discard a racing write.
            self.state.lock().retry_bytes = if completed { 0 } else { request.bytes };
            if !completed {
                tracing::debug!(truncate = request.truncate, "checkpoint incomplete");
            }
            #[cfg(test)]
            if let Some(reply) = self.completed.lock().as_ref() {
                #[cfg(windows)]
                tests::check_worker_stack();
                let _ = reply.send(completed);
            }
        }
    }
}

pub(super) struct WalCheckpoint {
    gate: Arc<CheckpointGate>,
    worker: Option<JoinHandle<()>>,
    page_size: usize,
    received: usize,
}

impl WalCheckpoint {
    pub(super) fn new(db: &Connection, gate: Arc<CheckpointGate>) -> Self {
        let page_size = db
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap_or(4096);
        take_page_writes(db);
        Self {
            gate,
            worker: None,
            page_size,
            received: 0,
        }
    }

    pub(super) fn received(&mut self) {
        self.received += 1;
    }

    pub(super) fn committed(&mut self, db: &Connection, estimate: usize) {
        let written = take_page_writes(db).saturating_mul(self.page_size);
        self.publish(db, estimate.max(written), false);
    }

    pub(super) fn truncated(&mut self, db: &Connection) {
        take_page_writes(db);
        let mut state = self.gate.state.lock();
        state.bytes = 0;
        state.retry_bytes = 0;
        state.truncate = false;
    }

    pub(super) fn quiet(&mut self, db: &Connection) {
        {
            let mut state = self.gate.state.lock();
            if state.outstanding == 0 {
                state.truncate = true;
            }
        }
        self.idle(db);
    }

    // Release the entire burst only after local batches, maintenance, the channel
    // and deferred indexes have drained. A racing submit blocks the idle path.
    pub(super) fn idle(&mut self, db: &Connection) {
        // Index builds can write pages after the last group commit.
        let index_bytes = take_page_writes(db).saturating_mul(self.page_size);
        self.publish(db, index_bytes, true);
    }

    fn publish(&mut self, db: &Connection, bytes: usize, drained: bool) {
        {
            let mut state = self.gate.state.lock();
            if drained {
                state.outstanding -= std::mem::take(&mut self.received);
            }
            state.drained = drained;
            state.bytes = state.bytes.saturating_add(bytes);
            if !state.due() {
                return;
            }
        }
        if self.worker.is_some() {
            self.gate.wake.notify_one();
            return;
        }
        let Some(path) = db.path().filter(|path| !path.is_empty()) else {
            return;
        };
        let path = path.to_owned();
        let gate = Arc::clone(&self.gate);
        match thread::Builder::new()
            .name("coop-sqlite-checkpoint".into())
            .stack_size(super::SQLITE_THREAD_STACK_BYTES)
            .spawn(move || gate.run(&path))
        {
            Ok(worker) => self.worker = Some(worker),
            Err(err) => tracing::warn!(error = %err, "could not start checkpoint worker"),
        }
    }
}

impl Drop for WalCheckpoint {
    fn drop(&mut self) {
        self.gate.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn open_checkpoint_connection(path: &str) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA checkpoint_fullfsync=ON")?;
    db.query_row("PRAGMA schema_version", [], |_| Ok(()))?;
    Ok(db)
}

// Unsized writes and index builds also generate WAL frames. CACHE_WRITE counts
// pages written since reset, independent of SQLite's reuse of a large WAL file.
fn take_page_writes(db: &Connection) -> usize {
    let mut pages = 0;
    let mut high = 0;
    // SAFETY: the writer exclusively owns this live connection and SQLite only
    // writes to the two local integers for the duration of this call.
    let rc = unsafe {
        ffi::sqlite3_db_status(
            db.handle(),
            ffi::SQLITE_DBSTATUS_CACHE_WRITE,
            &mut pages,
            &mut high,
            1,
        )
    };
    if rc == ffi::SQLITE_OK {
        usize::try_from(pages).unwrap_or_default()
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::writer::{DeferredIndexPolicy, Writer, configure, pending, rejected};
    use std::{fs, path::PathBuf, sync::mpsc};

    #[cfg(windows)]
    pub(super) fn check_worker_stack() {
        unsafe extern "system" {
            fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
        }
        let (mut low, mut high) = (0, 0);
        // SAFETY: both outputs point to distinct, writable ULONG_PTR values.
        unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
        assert!(
            high - low >= 8 * 1024 * 1024,
            "stack bounds {low:#x}..{high:#x}"
        );
    }

    #[test]
    fn only_drained_work_can_claim_each_budget_once() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        let gate = Arc::new(CheckpointGate::default());
        let mut wal = WalCheckpoint::new(&db, Arc::clone(&gate));
        gate.submitted();
        wal.received();
        wal.committed(&db, CHECKPOINT_BYTES - 1);
        wal.idle(&db);
        assert!(!gate.claim());

        gate.submitted();
        wal.received();
        wal.committed(&db, 1);
        gate.submitted();
        wal.idle(&db);
        assert!(!gate.claim());
        wal.received();
        wal.idle(&db);
        assert!(gate.state.lock().due());
        gate.submitted();
        assert!(!gate.claim());
        wal.received();
        wal.idle(&db);
        assert!(gate.claim());
        wal.idle(&db);
        assert!(!gate.claim());

        wal.committed(&db, usize::MAX);
        wal.committed(&db, 1);
        wal.idle(&db);
        assert!(gate.claim());
        assert_eq!(gate.state.lock().bytes, 0);
        wal.committed(&db, CHECKPOINT_BYTES);
        wal.idle(&db);
        gate.close();
        assert!(!gate.claim());
        Ok(())
    }

    #[test]
    fn high_water_while_busy_consumes_only_one_budget() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        let gate = Arc::new(CheckpointGate::default());
        let mut wal = WalCheckpoint::new(&db, Arc::clone(&gate));
        gate.submitted();
        wal.received();
        wal.committed(&db, 128 * 1024 * 1024 - 1);
        assert!(!gate.claim());
        wal.committed(&db, 1);
        assert!(gate.claim());
        assert!(!gate.claim());
        assert_eq!(gate.state.lock().outstanding, 1);
        wal.committed(&db, CHECKPOINT_BYTES);
        assert!(!gate.claim());
        wal.idle(&db);
        assert!(gate.claim());
        wal.committed(&db, HIGH_WATER_BYTES);
        wal.truncated(&db);
        assert!(!gate.claim());
        gate.close();
        wal.committed(&db, HIGH_WATER_BYTES);
        assert!(!gate.claim());
        Ok(())
    }

    #[test]
    fn high_water_offloads_even_with_deferred_indexes_and_busy_reader()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("coop-high-wal-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let dir = TestDir(dir);
        let path = dir.0.join("test.sqlite");
        let mut db = Connection::open(&path)?;
        configure(&db)?;
        crate::migrations::apply(&mut db, true)?;
        db.execute_batch("CREATE TABLE probe(x); INSERT INTO probe VALUES(1)")?;
        let reader = Connection::open(&path)?;
        reader.execute_batch("BEGIN; SELECT * FROM probe")?;
        let writer = Writer::start(
            db,
            true,
            DeferredIndexPolicy {
                startup_delay: Duration::from_secs(3600),
                ..Default::default()
            },
        )?;
        let (reply, completed) = mpsc::channel();
        *writer.checkpoint.completed.lock() = Some(reply);
        writer.submit_sized(HIGH_WATER_BYTES, |tx| {
            tx.execute_batch("INSERT INTO probe VALUES(2)")?;
            Ok(())
        })?;
        assert!(!completed.recv_timeout(Duration::from_secs(5))?);
        assert!(writer.deferred_indexes_remaining() > 0);
        assert_eq!(writer.checkpoint.state.lock().bytes, 0);
        assert!(writer.checkpoint.state.lock().retry_bytes >= HIGH_WATER_BYTES);
        reader.execute_batch("ROLLBACK")?;
        writer.shutdown()?;
        assert!(completed.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn rolled_back_savepoints_do_not_contribute_estimates() -> Result<(), crate::SqliteError> {
        let mut db = Connection::open_in_memory()?;
        let mut tx = db.transaction()?;
        let (mut job, _) = pending(CHECKPOINT_BYTES, |_| Err::<(), _>(rejected("rollback")));
        assert_eq!(job.run(&mut tx)?, 0);
        tx.commit()?;
        Ok(())
    }

    struct TestDir(PathBuf);

    #[test]
    fn pinned_truncate_retries_after_a_single_write_without_polling()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("coop-quiet-wal-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let dir = TestDir(dir);
        let path = dir.0.join("test.sqlite");
        let db = Connection::open(&path)?;
        configure(&db)?;
        db.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(1)")?;
        let reader = Connection::open(&path)?;
        reader.execute_batch("BEGIN; SELECT * FROM t")?;
        let gate = Arc::new(CheckpointGate::default());
        let (reply, completed) = mpsc::channel();
        *gate.completed.lock() = Some(reply);
        let mut wal = WalCheckpoint::new(&db, Arc::clone(&gate));
        db.execute_batch("INSERT INTO t VALUES(2)")?;
        wal.quiet(&db);
        let timeout = Duration::from_secs(5);
        assert!(!completed.recv_timeout(timeout)?);
        assert!(gate.state.lock().retry_bytes > 0);
        assert!(!gate.state.lock().due());
        reader.execute_batch("ROLLBACK")?;
        db.execute_batch("INSERT INTO t VALUES(3)")?;
        wal.committed(&db, 1);
        wal.idle(&db);
        assert!(completed.recv_timeout(timeout)?);
        assert_eq!(gate.state.lock().retry_bytes, 0);
        wal.quiet(&db);
        assert!(completed.recv_timeout(timeout)?);
        assert_eq!(fs::metadata(dir.0.join("test.sqlite-wal"))?.len(), 0);
        assert!(!gate.state.lock().due());
        Ok(())
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn indexes_gate_passive_checkpoint_and_reader_does_not_rearm_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("coop-idle-wal-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let dir = TestDir(dir);
        let path = dir.0.join("test.sqlite");
        let mut db = Connection::open(&path)?;
        configure(&db)?;
        crate::migrations::apply(&mut db, true)?;
        db.execute_batch("CREATE TABLE probe(x); INSERT INTO probe VALUES(1)")?;
        let reader = Connection::open(&path)?;
        reader.execute_batch("BEGIN; SELECT * FROM probe")?;
        let writer = Writer::start(
            db,
            true,
            DeferredIndexPolicy {
                startup_delay: Duration::from_secs(3600),
                ..Default::default()
            },
        )?;
        let (reply, completed) = mpsc::channel();
        *writer.checkpoint.completed.lock() = Some(reply);
        writer.submit_sized(CHECKPOINT_BYTES / 2, |tx| {
            #[cfg(windows)]
            check_worker_stack();
            tx.execute_batch("INSERT INTO probe VALUES(2)")?;
            Ok(())
        })?;
        writer.submit(|tx| {
            tx.execute_batch("INSERT INTO probe VALUES(zeroblob(8388608))")?;
            Ok(())
        })?;
        assert!(writer.deferred_indexes_remaining() > 0);
        assert!(writer.checkpoint.state.lock().outstanding > 0);
        assert!(writer.flush_deferred_indexes()? > 0);
        assert!(!completed.recv_timeout(Duration::from_secs(5))?);
        assert_eq!(writer.deferred_indexes_remaining(), 0);
        assert_eq!(writer.checkpoint.state.lock().bytes, 0);
        reader.execute_batch("ROLLBACK")?;
        writer.submit(|tx| {
            tx.execute_batch("INSERT INTO probe VALUES(zeroblob(16777216))")?;
            Ok(())
        })?;
        assert!(completed.recv_timeout(Duration::from_secs(5))?);
        writer.shutdown()?;
        assert!(completed.try_recv().is_err());
        Ok(())
    }
}
