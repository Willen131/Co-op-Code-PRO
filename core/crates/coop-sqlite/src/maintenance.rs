//! Read-only startup checks, online page reclamation and legacy conversion.
use crate::{SqliteError, SqlitePragmas, backup, migrations::Schema};
use rusqlite::Connection;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

fn file_size(path: &Path) -> Result<Option<u64>, SqliteError> {
    let entry = match fs::symlink_metadata(path) {
        Ok(entry) => entry,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !entry.is_symlink() {
        return Ok(Some(entry.len()));
    }
    match fs::metadata(path) {
        Ok(target) => Ok(Some(target.len())),
        Err(error) if error.kind() == ErrorKind::NotFound => Err(SqliteError::CorruptDatabase {
            sqlite_code: rusqlite::ffi::SQLITE_CORRUPT,
            recovery_hint: format!(
                "Dangling symlink at {}. Preserve the database and sidecars and \
                 restore the missing target before reopening.",
                path.display()
            ),
        }),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn checked_database_size(path: &Path) -> Result<Option<u64>, SqliteError> {
    let main = file_size(path)?;
    check_sidecars(path, main)?;
    // The Unix SQLite VFS resolves the main symlink before deriving sidecar names.
    #[cfg(unix)]
    if path.is_symlink() {
        check_sidecars(&path.canonicalize()?, main)?;
    }
    Ok(main)
}

fn check_sidecars(path: &Path, main: Option<u64>) -> Result<(), SqliteError> {
    let sidecar_size = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        file_size(Path::new(&name))
    };
    let wal = sidecar_size("-wal")?;
    sidecar_size("-shm")?;
    if main.unwrap_or(0) == 0 && wal.unwrap_or(0) > 0 {
        return Err(SqliteError::CorruptDatabase {
            sqlite_code: rusqlite::ffi::SQLITE_CORRUPT,
            recovery_hint: format!(
                "Missing or empty database {} with a non-empty WAL. Stop all writers, \
                 preserve the database, -wal and -shm files, and recover the matching \
                 database from a verified backup.",
                path.display()
            ),
        });
    }
    Ok(())
}

pub(crate) fn incremental(db: &Connection, max_pages: u32) -> rusqlite::Result<u32> {
    let limit = max_pages.min(SqlitePragmas::INCREMENTAL_VACUUM_MAX_PAGES);
    if limit == 0 || db.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, u32>(0))? != 2 {
        return Ok(0);
    }
    let pages = || db.query_row("PRAGMA freelist_count", [], |r| r.get::<_, u32>(0));
    let before = pages()?;
    if before == 0 {
        return Ok(0);
    }
    // Each step emits a row. Stopping after the first row frees just one page.
    let mut stmt = db.prepare(&format!("PRAGMA incremental_vacuum({limit})"))?;
    let mut rows = stmt.query([])?;
    while rows.next()?.is_some() {}
    Ok(before.saturating_sub(pages()?))
}

fn refuse(reason: &str) -> SqliteError {
    SqliteError::WriteRejected {
        reason: reason.into(),
    }
}

pub(crate) fn compact(db: &mut Connection) -> Result<u32, SqliteError> {
    let mode: u32 = db.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if mode != 0 {
        return Err(refuse("database already shrinks automatically"));
    }
    let size: u64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let count: u64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let free: u32 = db.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    let path =
        Path::new(db.path().ok_or_else(|| refuse("missing database path"))?).canonicalize()?;
    let parent = path
        .parent()
        .ok_or_else(|| refuse("missing database directory"))?;
    let needed = count
        .saturating_sub(u64::from(free))
        .saturating_mul(size)
        .saturating_mul(22)
        .div_ceil(10);
    if backup::available_space(parent)? < needed {
        return Err(refuse("not enough free space for VACUUM"));
    }
    let search = db.table_exists("orchestration_v2_message_search")?;
    // Full VACUUM may reorder both source tables. Restart the idempotent
    // backfill before conversion so even an interrupted rebuild is safe.
    db.execute("DELETE FROM orchestration_v2_skill_usage_backfill", [])?;
    db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; VACUUM")?;
    if search {
        let tx = db.transaction()?;
        tx.execute_batch("INSERT INTO orchestration_v2_message_search(orchestration_v2_message_search) VALUES ('delete-all')")?;
        tx.execute_batch(include_str!("migrations/refill.sql"))?;
        tx.commit()?;
    }
    let busy: bool = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    if busy {
        return Err(SqliteError::Busy);
    }
    Ok(free)
}
