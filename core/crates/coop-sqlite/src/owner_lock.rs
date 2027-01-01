//! Coordinate state directory ownership with the legacy Electron server.
//! An exclusive SQLite transaction owns the directory for the lock lifetime.

use parking_lot::Mutex;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) const OWNER_DB: &str = "server-owner.sqlite";

#[derive(Debug, thiserror::Error)]
pub enum OwnerLockError {
    #[error(
        "state directory already owned at {lock_path:?} (pid {pid:?}, port {port:?}, version {version:?})"
    )]
    AlreadyOwned {
        lock_path: PathBuf,
        pid: Option<u32>,
        port: Option<u16>,
        version: Option<String>,
    },
    #[error("cannot create state directory: {0}")]
    Directory(#[from] std::io::Error),
    #[error("cannot lock {lock_path:?}: {source}")]
    Sqlite {
        lock_path: PathBuf,
        source: rusqlite::Error,
    },
}

#[derive(Debug)]
pub struct SqliteOwnerLock(Mutex<Connection>);

impl SqliteOwnerLock {
    pub fn acquire(state_dir: &Path) -> Result<Self, OwnerLockError> {
        fs::create_dir_all(state_dir)?;
        let lock_path = state_dir.join(OWNER_DB);
        Self::begin(&lock_path, OpenFlags::SQLITE_OPEN_CREATE).map_err(|source| {
            if !contended(&source) {
                return OwnerLockError::Sqlite { lock_path, source };
            }
            let runtime = fs::read(state_dir.join("server-runtime.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(Value::Null);
            OwnerLockError::AlreadyOwned {
                lock_path,
                pid: runtime["pid"].as_u64().and_then(|n| n.try_into().ok()),
                port: runtime["port"].as_u64().and_then(|n| n.try_into().ok()),
                version: runtime["serverVersion"].as_str().map(str::to_owned),
            }
        })
    }

    fn begin(path: &Path, flags: OpenFlags) -> rusqlite::Result<Self> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | flags)?;
        db.execute_batch("PRAGMA busy_timeout=0; BEGIN EXCLUSIVE")?;
        Ok(Self(Mutex::new(db)))
    }
}

impl Drop for SqliteOwnerLock {
    fn drop(&mut self) {
        let _ = self.0.get_mut().execute_batch("ROLLBACK");
    }
}

fn contended(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

pub fn is_state_dir_owned(state_dir: &Path) -> bool {
    SqliteOwnerLock::begin(&state_dir.join(OWNER_DB), OpenFlags::empty())
        .is_err_and(|error| contended(&error))
}

#[path = "profile_migration.rs"]
mod profiles;
pub use profiles::{has_real_user_data, preferred_home, probe_db_has_user_data};

fn read_sqlite_header_fingerprint(path: &Path) -> std::io::Result<Option<(u64, [u8; 100])>> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len < 100 {
        return Ok(None);
    }
    let mut header = [0u8; 100];
    file.read_exact(&mut header)?;
    Ok(Some((len, header)))
}

fn has_any_wal_or_journal_sidecar(path: &Path) -> std::io::Result<bool> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        if Path::new(&name).try_exists()? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn open_standard_readonly(path: &Path) -> Result<Connection, crate::SqliteError> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

// A profile probe must not start a write transaction on the owner's database.
// An exclusive owner blocks even a schema read. Treat other read failures as
// busy too, so an uncertain probe never opts into immutable SQLite access.
fn owner_may_be_active(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return true;
    };
    let lock_path = parent.join(OWNER_DB);
    if matches!(lock_path.try_exists(), Ok(false)) {
        return false;
    }
    Connection::open_with_flags(lock_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|db| {
            db.busy_timeout(Duration::ZERO)?;
            db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
        })
        .is_err()
}

pub(crate) fn open_profile_readonly(path: &Path) -> Result<Connection, crate::SqliteError> {
    let parent_owned = owner_may_be_active(path);
    // Only consider immutable=1 for an unowned, quiescent, cleanly checkpointed WAL file
    // with zero sidecars (-wal/-shm/-journal). Never bypass SQLite locking when a server
    // owns the state directory or any sidecar is present.
    let pre_fingerprint = if !parent_owned && !has_any_wal_or_journal_sidecar(path)? {
        read_sqlite_header_fingerprint(path)?.filter(|(_, header)| header[18..20] == [2, 2])
    } else {
        None
    };
    let Some(before) = pre_fingerprint else {
        return open_standard_readonly(path);
    };
    let path_str = path
        .to_str()
        .ok_or_else(|| rusqlite::Error::InvalidPath(path.into()))?;
    #[cfg(windows)]
    let path_str = path_str
        .strip_prefix(r"\\?\")
        .unwrap_or(path_str)
        .replace('\\', "/");
    let escaped = path_str
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    let uri = format!("file:{escaped}?mode=ro&immutable=1");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    let db = Connection::open_with_flags(uri, flags)?;
    // Close the TOCTOU window: re-check ownership, sidecars, and header change counter
    // after opening immutable=1. Fall back to locked READ_ONLY if a writer appeared.
    let writer_appeared = owner_may_be_active(path)
        || has_any_wal_or_journal_sidecar(path)?
        || read_sqlite_header_fingerprint(path)? != Some(before);
    if writer_appeared {
        drop(db);
        return open_standard_readonly(path);
    }
    Ok(db)
}

#[cfg(test)]
#[test]
fn open_profile_readonly_disables_immutable_when_owner_lock_or_shm_is_present()
-> Result<(), Box<dyn std::error::Error>> {
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let dir = std::env::temp_dir().join(format!(
        "coop-owner-readonly-wal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::create_dir(&dir)?;
    let _fixture = Fixture(dir.clone());
    let path = dir.join("statev2.sqlite");
    {
        let setup = Connection::open(&path)?;
        setup.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE items(id INTEGER PRIMARY KEY); INSERT INTO items VALUES(1);",
        )?;
    }
    // No -wal or -shm exist after clean close, yet an active owner lock must block immutable=1
    // so subsequent concurrent writes remain visible to the read-only connection.
    assert!(!dir.join("statev2.sqlite-wal").try_exists()?);
    assert!(!dir.join("statev2.sqlite-shm").try_exists()?);
    let owner = SqliteOwnerLock::acquire(&dir)?;
    let reader = open_profile_readonly(&path)?;
    assert_eq!(
        reader.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))?,
        1
    );
    let writer = Connection::open(&path)?;
    writer.execute("INSERT INTO items VALUES(2)", [])?;
    assert_eq!(
        reader.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))?,
        2
    );
    // query_only=ON rejects accidental writes through the read-only handle.
    assert!(reader.execute("INSERT INTO items VALUES(3)", []).is_err());
    drop((reader, writer, owner));
    Ok(())
}
