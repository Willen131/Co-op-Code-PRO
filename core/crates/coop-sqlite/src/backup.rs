//! Gate first takeover and reuse of a verified pre-Rust snapshot
//! Online Backup before migrations, original source watermarks

use crate::{MigrationLedgerEntry, SqliteError, validate_migration_ledger};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const LARGE_DB_FAST_TAKEOVER_BYTES: u64 = 256 * 1024 * 1024;
const ZERO_COPY: &str = "zero-copy-compatible";

#[derive(Debug, Clone, Copy)]
pub struct TakeoverOptions {
    pub large_db_bytes: u64,
}

impl Default for TakeoverOptions {
    fn default() -> Self {
        Self {
            large_db_bytes: LARGE_DB_FAST_TAKEOVER_BYTES,
        }
    }
}

/// Observed under exclusive server ownership with all legacy writers stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSnapshot {
    pub source_identity: String,
    /// Ordered by migration_id, preserving names and creation timestamps.
    pub ledger: Vec<MigrationLedgerEntry>,
    /// Include all applicable event, receipt and projection watermarks.
    /// Use zero for an empty sequence.
    pub sequences: BTreeMap<String, i64>,
}

pub struct BackupChecks {
    pub snapshot: BackupSnapshot,
    /// All result rows of PRAGMA integrity_check.
    pub integrity_check: Vec<String>,
    /// Number of rows returned by PRAGMA foreign_key_check.
    pub foreign_key_violations: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreRustBackupReceipt {
    destination: PathBuf,
    original: BackupSnapshot,
}

impl PreRustBackupReceipt {
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    pub fn original(&self) -> &BackupSnapshot {
        &self.original
    }
}

/// The only supported transfer is SQLite Online Backup, including for a
/// source without a visible WAL. Never copy or hard-link the main file.
pub struct BackupPolicy {
    destination: PathBuf,
    original: BackupSnapshot,
}

impl BackupPolicy {
    /// For reuse, load the trusted pre-takeover manifest, not the current
    /// live watermarks. Check its identity against the owned database.
    pub fn prepare(
        source: &Path,
        source_identity: &str,
        original: BackupSnapshot,
    ) -> Result<Self, SqliteError> {
        validate_migration_ledger(&original.ledger)?;
        if source_identity.is_empty() || original.source_identity != source_identity {
            return Err(SqliteError::BackupIntegrityFailed {
                reason: "source identity does not match the owned database".into(),
            });
        }
        if original.sequences.is_empty() {
            return Err(SqliteError::BackupIntegrityFailed {
                reason: "missing sequence watermarks".into(),
            });
        }
        Ok(Self {
            destination: backup_path(source),
            original,
        })
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }

    pub fn reuse_existing(
        self,
        checks: &BackupChecks,
    ) -> Result<PreRustBackupReceipt, SqliteError> {
        verify(&self.original, checks)?;
        Ok(PreRustBackupReceipt {
            destination: self.destination,
            original: self.original,
        })
    }

    /// The adapter must close the private same-directory Online Backup
    /// before inspection. Publish must sync and install without replacing
    /// an existing file. On collision verify the existing receipt separately.
    pub fn finish_online_backup(
        self,
        checks: &BackupChecks,
        publish: impl FnOnce(&Path) -> Result<(), SqliteError>,
    ) -> Result<PreRustBackupReceipt, SqliteError> {
        let receipt = self.reuse_existing(checks)?;
        publish(receipt.destination())?;
        Ok(receipt)
    }
}

fn backup_path(source: &Path) -> PathBuf {
    let mut path = source.as_os_str().to_owned();
    path.push(".pre-rust.bak");
    path.into()
}

fn verify(original: &BackupSnapshot, checks: &BackupChecks) -> Result<(), SqliteError> {
    let reason = if checks.integrity_check != ["ok"] {
        "integrity_check did not return exactly one ok row"
    } else if checks.foreign_key_violations != 0 {
        "foreign_key_check reported violations"
    } else if original.source_identity != checks.snapshot.source_identity {
        "source identity mismatch"
    } else if original.ledger != checks.snapshot.ledger {
        "migration ledger mismatch"
    } else if original.sequences != checks.snapshot.sequences {
        "sequence watermark mismatch"
    } else {
        return Ok(());
    };
    Err(SqliteError::BackupIntegrityFailed {
        reason: reason.into(),
    })
}

use crate::migrations::Schema;
use rusqlite::{Connection, OpenFlags, backup::Backup};
use std::fs;
use std::io::ErrorKind;
use std::time::{Duration, Instant};

mod ownership;
pub(crate) use ownership::{DatabaseOwnership, acquire};
mod space;
pub(crate) use space::available_space;

mod staging;
mod upgrade;
use crate::open_progress::Progress;
pub(crate) use staging::cleanup_interrupted;
use staging::{Staging, manifest_path, read_manifest, write_manifest};
pub(crate) use upgrade::migrate;
pub use upgrade::restore_upgrade_backup;

fn readonly(path: &Path) -> Result<Connection, SqliteError> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

pub(crate) fn import(db: &Path, legacy: &Path, progress: &Progress) -> Result<(), SqliteError> {
    progress.wal_detected(legacy, LARGE_DB_FAST_TAKEOVER_BYTES);
    let source = crate::owner_lock::open_profile_readonly(legacy)?;
    progress.watch(&source, "sqlite_import");
    let size = logical_size(&source, fs::metadata(legacy)?.len())?;
    check_space(db, size)?;
    if size >= LARGE_DB_FAST_TAKEOVER_BYTES {
        progress.advanced("sqlite_import");
    }
    let staging = Staging::new(db)?;
    source.execute_batch("PRAGMA auto_vacuum=INCREMENTAL")?;
    let filename = staging
        .0
        .to_str()
        .ok_or_else(|| SqliteError::WriteRejected {
            reason: "VACUUM INTO requires a UTF-8 path".into(),
        })?;
    source.execute("VACUUM INTO ?1", [filename])?;
    drop(source);
    // A rejected snapshot must not mask a repaired V1 on the next startup.
    let staged = readonly(&staging.0)?;
    validate_migration_ledger(&crate::migrations::history(&staged)?)?;
    drop(staged);
    match staging.publish(db) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        result => Ok(result?),
    }
}

const WATERMARKS: [(&str, &str); 5] = [
    ("orchestration_events", "sequence"),
    ("orchestration_command_receipts", "result_sequence"),
    ("orchestration_v2_events", "sequence"),
    ("orchestration_v2_command_receipts", "result_sequence"),
    ("orchestration_v2_projection_metadata", "last_sequence"),
];

fn snapshot(conn: &Connection, identity: &str) -> Result<BackupSnapshot, SqliteError> {
    snapshot_with_ledger(conn, identity, crate::migrations::history(conn)?)
}

fn snapshot_with_ledger(
    conn: &Connection,
    identity: &str,
    ledger: Vec<MigrationLedgerEntry>,
) -> Result<BackupSnapshot, SqliteError> {
    let mut sequences = BTreeMap::new();
    for (table, column) in WATERMARKS {
        let value = if conn.table_exists(table)? {
            conn.query_row(
                &format!("SELECT coalesce(max({column}),0) FROM {table}"),
                [],
                |r| r.get(0),
            )?
        } else {
            0
        };
        sequences.insert(table.to_owned(), value);
    }
    Ok(BackupSnapshot {
        source_identity: identity.to_owned(),
        ledger,
        sequences,
    })
}

fn inspect(
    path: &Path,
    identity: &str,
    full_integrity: bool,
    progress: &Progress,
) -> Result<BackupChecks, SqliteError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.len() == 0 || !metadata.is_file() {
        return Err(SqliteError::BackupIntegrityFailed {
            reason: "missing or empty backup file".into(),
        });
    }
    let conn = readonly(path)?;
    if metadata.len() >= LARGE_DB_FAST_TAKEOVER_BYTES {
        progress.advanced("sqlite_verify");
    }
    progress.watch(&conn, "sqlite_verify");
    let (integrity_check, foreign_key_violations) = if full_integrity {
        let integrity = conn
            .prepare("PRAGMA integrity_check")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let fk_violations =
            conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        (integrity, fk_violations)
    } else {
        // Fast clean-open check; escalate to full integrity+FK verification on any anomaly.
        let quick: Vec<String> = conn
            .prepare("PRAGMA quick_check(1)")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if quick == ["ok"] {
            (quick, 0)
        } else {
            let integrity = conn
                .prepare("PRAGMA integrity_check")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let fk_violations =
                conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get(0)
                })?;
            (integrity, fk_violations)
        }
    };
    Ok(BackupChecks {
        snapshot: snapshot(&conn, identity)?,
        integrity_check,
        foreign_key_violations,
    })
}

fn ledger_rows(ledger: &[MigrationLedgerEntry]) -> Vec<(i64, &str, &str)> {
    ledger
        .iter()
        .map(|row| (row.migration_id, row.name.as_str(), row.created_at.as_str()))
        .collect()
}

fn manifest(snapshot: &BackupSnapshot, zero_copy: bool) -> Vec<u8> {
    let mut value = serde_json::json!({
        "source":snapshot.source_identity,
        "ledger":ledger_rows(&snapshot.ledger),
        "sequences":snapshot.sequences
    });
    if zero_copy {
        value["mode"] = ZERO_COPY.into();
    }
    value.to_string().into_bytes()
}

fn compatible_manifest(
    sidecar: &Path,
    identity: &str,
    ledger: &[MigrationLedgerEntry],
) -> Result<bool, SqliteError> {
    let Some(bytes) = read_manifest(sidecar)? else {
        return Ok(false);
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(false);
    };
    Ok(value["mode"] == ZERO_COPY
        && value["source"] == identity
        && value["ledger"] == serde_json::json!(ledger_rows(ledger))
        && WATERMARKS
            .iter()
            .all(|(name, _)| value["sequences"][name].is_i64()))
}

#[derive(Default)]
pub(crate) struct Takeover {
    pub receipt: Option<PreRustBackupReceipt>,
    pub large: bool,
    fresh: bool,
}

pub(crate) fn takeover(
    db: &Path,
    main_bytes: u64,
    options: TakeoverOptions,
    progress: &Progress,
) -> Result<Takeover, SqliteError> {
    let identity = fs::canonicalize(db)?.to_string_lossy().into_owned();
    if main_bytes >= options.large_db_bytes {
        progress.advanced("sqlite_snapshot");
    }
    progress.wal_detected(db, options.large_db_bytes);
    let source = readonly(db)?;
    progress.watch(&source, "sqlite_snapshot");
    let size = logical_size(&source, main_bytes)?;
    let large = size >= options.large_db_bytes;
    let destination = backup_path(db);
    let sidecar = manifest_path(&destination);
    if large && !destination.try_exists()? {
        // SQLite caps the mapping at its build limit and falls back to ordinary page reads.
        source.pragma_update(None, "mmap_size", size)?;
        let tx = source.unchecked_transaction()?;
        let ledger = crate::migrations::history(&tx)?;
        if crate::migrations::pending_count(&ledger)? == 0 {
            if !compatible_manifest(&sidecar, &identity, &ledger)? {
                progress.advanced("sqlite_quick_check");
                progress.watch(&tx, "sqlite_quick_check");
                let check: String = tx.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
                if check != "ok" {
                    return Err(SqliteError::BackupIntegrityFailed {
                        reason: format!("quick_check failed: {check}"),
                    });
                }
                let verified = snapshot_with_ledger(&tx, &identity, ledger)?;
                write_manifest(&sidecar, &verified, true)?;
            }
            return Ok(Takeover {
                large,
                ..Takeover::default()
            });
        }
    }
    if destination.try_exists()? {
        let bytes = read_manifest(&sidecar)?;
        let checks = inspect(&destination, &identity, bytes.is_none(), progress)?;
        if let Some(bytes) = bytes {
            if bytes != manifest(&checks.snapshot, false) {
                return Err(SqliteError::BackupIntegrityFailed {
                    reason: "original source, ledger or sequence manifest differs from backup"
                        .into(),
                });
            }
            // Validate the live migration ledger, but don't rescan live watermarks:
            // the immutable receipt describes the original pre-migration state.
            validate_migration_ledger(&crate::migrations::history(&source)?)?;
            let receipt = BackupPolicy::prepare(db, &identity, checks.snapshot.clone())?
                .reuse_existing(&checks)?;
            return Ok(Takeover {
                receipt: Some(receipt),
                large,
                fresh: false,
            });
        }
        // A missing receipt is recoverable only before any live migration.
        let plan = BackupPolicy::prepare(db, &identity, snapshot(&source, &identity)?)?;
        let receipt = plan.reuse_existing(&checks)?;
        write_manifest(&sidecar, receipt.original(), false)?;
        return Ok(Takeover {
            receipt: Some(receipt),
            large,
            fresh: false,
        });
    }
    let plan = BackupPolicy::prepare(db, &identity, snapshot(&source, &identity)?)?;
    check_space(db, size)?;
    let staging = Staging::new(plan.destination())?;
    {
        let mut target = Connection::open(&staging.0)?;
        copy_pages(&source, &mut target, large, progress)?;
        target.execute_batch("PRAGMA journal_mode=DELETE")?;
    }
    let checks = inspect(&staging.0, &identity, true, progress)?;
    let receipt = plan.finish_online_backup(&checks, |destination| {
        // Publish manifest first so an old zero-copy marker cannot be paired
        // with a new physical backup after interruption. Both are synced
        // before entering migrations, and an orphan manifest alone is ignored.
        write_manifest(&sidecar, &checks.snapshot, false)?;
        Ok(staging.publish(destination)?)
    })?;
    Ok(Takeover {
        receipt: Some(receipt),
        large,
        fresh: true,
    })
}

fn copy_pages(
    source: &Connection,
    target: &mut Connection,
    large: bool,
    progress: &Progress,
) -> Result<(), SqliteError> {
    use rusqlite::backup::StepResult;
    let backup = Backup::new(source, target)?;
    let pages = if large { 4096 } else { 256 };
    let busy_limit = Duration::from_millis(crate::SqlitePragmas::BUSY_TIMEOUT_MS.into());
    let mut high_water = 0;
    let mut stalled = None;
    loop {
        match backup.step(pages)? {
            StepResult::Done => return Ok(()),
            StepResult::More => {
                let state = backup.progress();
                let copied = state.pagecount - state.remaining;
                if copied > high_water {
                    high_water = copied;
                    progress.advanced("sqlite_backup");
                    stalled = None;
                    if !large {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    continue;
                }
            }
            StepResult::Busy | StepResult::Locked => {}
            _ => return Err(SqliteError::Busy),
        }
        // Busy and restarted steps must neither spin nor renew the deadline.
        if stalled.get_or_insert_with(Instant::now).elapsed() >= busy_limit {
            return Err(SqliteError::Busy);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn logical_size(source: &Connection, size: u64) -> Result<u64, SqliteError> {
    // A dirty WAL can make the logical backup larger than the current main file.
    let pages: u64 = source.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let page_size: u64 = source.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    Ok(size.max(pages.saturating_mul(page_size)))
}

fn check_space(db: &Path, bytes: u64) -> Result<(), SqliteError> {
    let required = bytes.saturating_add(bytes.div_ceil(4));
    let directory = db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let available = available_space(&fs::canonicalize(directory)?)?;
    if available < required {
        return Err(SqliteError::WriteRejected {
            reason: format!("backup requires {required} free bytes, only {available} available"),
        });
    }
    Ok(())
}
