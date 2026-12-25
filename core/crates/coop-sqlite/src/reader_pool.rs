use crate::{SqliteError, SqlitePragmas};
use parking_lot::{Condvar, Mutex};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::Path;
use std::thread::{self, ThreadId};
use std::time::Duration;

pub(crate) struct ReaderPool {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    available: Vec<Connection>,
    active: Vec<ThreadId>,
    closed: bool,
}

struct Lease<'a> {
    pool: &'a ReaderPool,
    db: Option<Connection>,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut state = self.pool.state.lock();
        if let Some(db) = self.db.take() {
            state.available.push(db);
        }
        state.active.retain(|id| *id != thread::current().id());
        self.pool.changed.notify_all();
    }
}

impl ReaderPool {
    pub fn open(path: &Path) -> Result<Self, SqliteError> {
        let mut state = State::default();
        for _ in 0..SqlitePragmas::READ_POOL_SIZE {
            let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db.busy_timeout(Duration::from_millis(SqlitePragmas::BUSY_TIMEOUT_MS.into()))?;
            db.execute_batch(
                "PRAGMA query_only=ON; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY",
            )?;
            db.pragma_update(None, "cache_size", SqlitePragmas::CACHE_SIZE_KIB)?;
            db.pragma_update(None, "mmap_size", SqlitePragmas::MMAP_SIZE_BYTES)?;
            state.available.push(db);
        }
        Ok(Self {
            state: Mutex::new(state),
            changed: Condvar::new(),
        })
    }

    pub fn is_current(&self) -> bool {
        self.state.lock().active.contains(&thread::current().id())
    }

    pub fn read<T>(
        &self,
        query: impl FnOnce(&Connection) -> Result<T, SqliteError>,
    ) -> Result<T, SqliteError> {
        let mut state = self.state.lock();
        let id = thread::current().id();
        if state.active.contains(&id) {
            return Err(SqliteError::WriteRejected {
                reason: "nested reader acquisition".into(),
            });
        }
        while !state.closed && state.available.is_empty() {
            self.changed.wait(&mut state);
        }
        if state.closed {
            return Err(SqliteError::ShuttingDown);
        }
        let mut lease = Lease {
            pool: self,
            db: state.available.pop(),
        };
        state.active.push(id);
        drop(state);
        let db = lease.db.as_mut().ok_or(SqliteError::ShuttingDown)?;
        let tx = db.transaction()?;
        // BEGIN DEFERRED alone does not establish the snapshot; rowid=1 avoids scanning sqlite_schema.
        {
            let mut pin = tx.prepare_cached("SELECT 1 FROM sqlite_schema WHERE rowid = 1")?;
            let _ = pin.query_row([], |_| Ok(())).optional()?;
        }
        let value = query(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        self.changed.notify_all();
        while !state.active.is_empty() {
            self.changed.wait(&mut state);
        }
        state.available.clear();
    }
}
