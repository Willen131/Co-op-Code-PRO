//! The pending flag and the selected rollback image are durable before migration.
//! Schema, data, event identity, version and clearing pending then commit together.
//! SQLite rolls back an interrupted transaction before our first read. Never replay
//! a possibly stale backup over that recovered database on automatic startup.
use super::{
    Progress, Schema, SqliteError, Staging, Takeover, backup_path, check_space, copy_pages,
    inspect, logical_size, manifest, manifest_path, read_manifest, readonly, snapshot, staging,
    verify,
};
use crate::home_resolution::{home_exists, regular_file_exists};
use crate::owner_lock::{OwnerLockError, SqliteOwnerLock};
use crate::{BackupSnapshot, event_log, migrations, validate_migration_ledger};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::fs;
use std::path::{Path, PathBuf};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const CREATE: &str = "CREATE TABLE IF NOT EXISTS coop_upgrade (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    version TEXT NOT NULL,
    pending INTEGER NOT NULL CHECK(pending IN (0,1)),
    slot INTEGER CHECK(slot IN (0,1,2)),
    receipt BLOB,
    CHECK((slot IS NULL) = (receipt IS NULL))
)";

fn invalid(reason: &str) -> SqliteError {
    SqliteError::BackupIntegrityFailed {
        reason: reason.into(),
    }
}

fn identity(path: &Path) -> Result<String, SqliteError> {
    fs::canonicalize(path)?
        .into_os_string()
        .into_string()
        .map_err(|_| invalid("upgrade requires a UTF-8 database path"))
}

// Only these fixed sibling paths are selectable. Slot zero is the immutable
// first takeover image. Never replace the slot referenced by the live receipt.
fn image(path: &Path, slot: i64) -> Result<PathBuf, SqliteError> {
    let suffix = match slot {
        0 => return Ok(backup_path(path)),
        1 => ".upgrade-1.bak",
        2 => ".upgrade-2.bak",
        _ => return Err(invalid("unknown upgrade backup slot")),
    };
    let mut filename = path.as_os_str().to_owned();
    filename.push(suffix);
    Ok(filename.into())
}

fn check_image(path: &Path) -> Result<bool, SqliteError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        if regular_file_exists(Path::new(&name))? {
            return Err(invalid("upgrade backup has unexpected SQLite sidecars"));
        }
    }
    Ok(regular_file_exists(path)?)
}

// A source path and watermarks alone cannot distinguish consecutive upgrades
// with unchanged sequences. Pair each new slot with a random generation ID.
fn generation(db: &Connection, owner: &str) -> Result<String, SqliteError> {
    Ok(db.query_row(
        "SELECT generation FROM coop_upgrade_image WHERE source=?1 AND length(generation)=32",
        [owner],
        |row| row.get(0),
    )?)
}

fn image_receipt(db: &Connection, snapshot: &BackupSnapshot) -> Result<Vec<u8>, SqliteError> {
    let mut bytes = manifest(snapshot, false);
    bytes.extend_from_slice(generation(db, &snapshot.source_identity)?.as_bytes());
    staging::check_manifest_size(&bytes)?;
    Ok(bytes)
}

fn capture(
    path: &Path,
    size: u64,
    takeover: &Takeover,
    previous: Option<i64>,
    progress: &Progress,
) -> Result<(i64, Vec<u8>), SqliteError> {
    if takeover.fresh
        && let Some(receipt) = &takeover.receipt
    {
        return Ok((0, manifest(receipt.original(), false)));
    }
    let slot = if previous == Some(1) { 2 } else { 1 };
    let destination = image(path, slot)?;
    let replace = check_image(&destination)?;
    let source = readonly(path)?;
    let tx = source.unchecked_transaction()?;
    let original = snapshot(&tx, &identity(path)?)?;
    if replace {
        // An unrelated file at our reserved name must never be replaced.
        generation(&readonly(&destination)?, &original.source_identity)?;
    }
    check_space(path, logical_size(&tx, size)?)?;
    let stage = Staging::new(path)?;
    let bytes = {
        let mut target = Connection::open(&stage.0)?;
        copy_pages(&tx, &mut target, takeover.large, progress)?;
        target.execute_batch(
            "PRAGMA journal_mode=DELETE;
            CREATE TABLE coop_upgrade_image(source TEXT PRIMARY KEY, generation TEXT NOT NULL)",
        )?;
        target.execute(
            "INSERT INTO coop_upgrade_image VALUES(?1,lower(hex(randomblob(16))))",
            [&original.source_identity],
        )?;
        image_receipt(&target, &original)?
    };
    verify(
        &original,
        &inspect(&stage.0, &original.source_identity, true, progress)?,
    )?;
    if replace {
        stage.replace(&destination)?;
    } else {
        stage.publish(&destination)?;
    }
    Ok((slot, bytes))
}

fn recover(db: &mut Connection) -> Result<(), SqliteError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    event_log::rotate(&tx)?;
    tx.execute("UPDATE coop_upgrade SET pending=0 WHERE singleton=1", [])?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn migrate(
    path: &Path,
    db: &mut Connection,
    size: Option<u64>,
    takeover: &Takeover,
    progress: &Progress,
) -> Result<(), SqliteError> {
    let (version, interrupted, previous) = if db.table_exists("coop_upgrade")? {
        db.query_row(
            "SELECT version,pending,slot FROM coop_upgrade WHERE singleton=1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get(2)?)),
        )?
    } else {
        (String::new(), false, None)
    };
    let pending = migrations::pending_count(&migrations::history(db)?)? != 0;
    let zero_copy = size.is_some() && takeover.receipt.is_none();
    if zero_copy && pending {
        return Err(invalid(
            "migration ledger changed during zero-copy takeover",
        ));
    }
    let upgrading = version != VERSION || pending;
    if upgrading || interrupted {
        db.pragma_update(None, "synchronous", "FULL")?;
    }
    if interrupted {
        recover(db)?;
    }
    if let Some(bytes) = size.filter(|_| upgrading) {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (slot, receipt) = capture(path, bytes, takeover, previous, progress)?;
        tx.execute_batch(CREATE)?;
        tx.execute(
            "INSERT OR REPLACE INTO coop_upgrade(singleton,version,pending,slot,receipt)
             VALUES(1,?1,1,?2,?3)",
            (&version, slot, receipt),
        )?;
        tx.commit()?;
    }

    let result = apply(db, takeover, upgrading, size.is_none());
    if let Err(error) = result {
        if upgrading && size.is_some() {
            recover(db).map_err(|recovery| SqliteError::WriteRejected {
                reason: format!("upgrade failed ({error}), recovery pending ({recovery})"),
            })?;
        }
        return Err(error);
    }
    if upgrading || interrupted {
        db.pragma_update(None, "synchronous", "NORMAL")?;
    }
    Ok(())
}

fn apply(
    db: &mut Connection,
    takeover: &Takeover,
    upgrading: bool,
    new: bool,
) -> Result<(), SqliteError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = tx.total_changes();
    migrations::apply_in_transaction(&tx, takeover.large)?;
    if tx.total_changes() != before {
        tx.execute_batch("ANALYZE sqlite_schema")?;
    }
    event_log::initialize(&tx)?;
    if new {
        tx.execute_batch(CREATE)?;
        tx.execute(
            "INSERT INTO coop_upgrade(singleton,version,pending) VALUES(1,?1,0)",
            [VERSION],
        )?;
    } else if upgrading {
        tx.execute(
            "UPDATE coop_upgrade SET version=?1,pending=0 WHERE singleton=1",
            [VERSION],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Restore the last pre-upgrade database offline. Discards all subsequent writes.
/// Pass the selected home directory, after releasing the server and kernel locks.
pub fn restore_upgrade_backup(home: &Path) -> Result<(), SqliteError> {
    let home = std::path::absolute(home)?;
    let dir = home.join("userdata");
    let path = dir.join("statev2.sqlite");
    if !home_exists(&home)? || !regular_file_exists(&path)? {
        return Err(invalid("missing database for upgrade rollback"));
    }
    let _owner = SqliteOwnerLock::acquire(&dir).map_err(|error| match error {
        OwnerLockError::AlreadyOwned { pid, .. } => {
            SqliteError::ServerOwnsDatabase { owner_pid: pid }
        }
        other => SqliteError::WriteRejected {
            reason: other.to_string(),
        },
    })?;
    let _guard = super::acquire(&path)?;
    crate::maintenance::checked_database_size(&path)?;
    let mut live = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let (slot, receipt) = if live.table_exists("coop_upgrade")? {
        live.query_row(
            "SELECT slot,receipt FROM coop_upgrade WHERE singleton=1 AND slot IS NOT NULL
             AND length(receipt) <= ?1",
            [staging::MAX_MANIFEST_BYTES],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => invalid("no valid upgrade backup receipt"),
            other => other.into(),
        })?
    } else {
        // Earlier releases only wrote a physical pre-Rust image and its manifest.
        (
            0,
            read_manifest(&manifest_path(&backup_path(&path)))?
                .ok_or_else(|| invalid("missing legacy backup manifest"))?,
        )
    };
    let source_path = image(&path, slot)?;
    if !check_image(&source_path)? {
        return Err(invalid("missing upgrade backup"));
    }
    if slot == 0 && read_manifest(&manifest_path(&source_path))?.as_ref() != Some(&receipt) {
        return Err(invalid("legacy backup receipt changed"));
    }
    let progress = Progress::default();
    let source = readonly(&source_path)?;
    let size = logical_size(&source, source_path.metadata()?.len())?;
    check_space(&path, size.saturating_mul(2))?;
    // Restore privately so a crash cannot expose old cursors with the new data.
    // SQLite's backup transaction publishes the rotated image through the live
    // pager, including when the destination still has uncheckpointed WAL frames.
    let stage = Staging::new(&path)?;
    {
        let mut target = Connection::open(&stage.0)?;
        copy_pages(&source, &mut target, true, &progress)?;
        target.execute_batch("PRAGMA journal_mode=DELETE")?;
    }
    let checks = inspect(&stage.0, &identity(&path)?, true, &progress)?;
    validate_migration_ledger(&checks.snapshot.ledger)?;
    verify(&checks.snapshot, &checks)?;
    let restored = Connection::open(&stage.0)?;
    let expected = if slot == 0 {
        manifest(&checks.snapshot, false)
    } else {
        image_receipt(&restored, &checks.snapshot)?
    };
    if receipt != expected {
        return Err(invalid(
            "upgrade backup does not match the owned database receipt",
        ));
    }
    if slot != 0 {
        restored.execute_batch("DROP TABLE coop_upgrade_image")?;
    }
    event_log::rotate(&restored)?;
    // The older image may reference a slot since overwritten by another upgrade.
    restored.execute_batch(CREATE)?;
    restored.execute(
        "INSERT INTO coop_upgrade(singleton,version,pending,slot,receipt) VALUES(1,'',0,?1,?2)
         ON CONFLICT(singleton) DO UPDATE SET pending=0,slot=excluded.slot,receipt=excluded.receipt",
        (slot, receipt))?;
    live.pragma_update(None, "synchronous", "FULL")?;
    copy_pages(&restored, &mut live, true, &progress)
}
