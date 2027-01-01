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
    available: Vec<Reader>,
    active: Vec<ThreadId>,
    closed: bool,
}

struct Reader {
    db: Connection,
    configured: bool,
}

impl Reader {
    fn connection(&mut self) -> Result<&mut Connection, SqliteError> {
        if !self.configured {
            self.db
                .pragma_update(None, "cache_size", SqlitePragmas::CACHE_SIZE_KIB)?;
            self.db
                .pragma_update(None, "mmap_size", SqlitePragmas::MMAP_SIZE_BYTES)?;
            self.configured = true;
        }
        Ok(&mut self.db)
    }
}

struct Lease<'a> {
    pool: &'a ReaderPool,
    reader: Option<Reader>,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut state = self.pool.state.lock();
        if let Some(reader) = self.reader.take() {
            state.available.push(reader);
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
            state.available.push(Reader {
                db,
                configured: false,
            });
        }
        // Cache pragmas load the schema. Warm the first lease and leave the other
        // handles open on the same file until reads actually overlap.
        if let Some(first) = state.available.last_mut() {
            first.connection()?;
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
            reader: state.available.pop(),
        };
        state.active.push(id);
        drop(state);
        let reader = lease.reader.as_mut().ok_or(SqliteError::ShuttingDown)?;
        let db = reader.connection()?;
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
