//! @layer L1
//! @purpose Gate first takeover and reuse of a verified pre-Rust snapshot
//! @invariants Online Backup before migrations, original source watermarks
//! @public-surface BackupPolicy, BackupSnapshot, BackupChecks, PreRustBackupReceipt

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
use std::fs::{self, File};
use std::io::ErrorKind;
use std::time::Duration;

pub(crate) fn acquire(path: &Path) -> Result<File, SqliteError> {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".rust.lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => {
            Err(SqliteError::ServerOwnsDatabase { owner_pid: None })
        }
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

struct Staging(PathBuf);

impl Staging {
    fn new(destination: &Path) -> Result<Self, SqliteError> {
        for index in 0.. {
            let mut name = destination.as_os_str().to_owned();
            name.push(format!(".stage-{}-{index}", std::process::id()));
            let builder = &mut fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&name) {
                Ok(()) => return Ok(Self(PathBuf::from(name).join("snapshot.sqlite"))),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(SqliteError::Busy)
    }

    fn publish(&self, destination: &Path) -> Result<(), std::io::Error> {
        File::options().write(true).open(&self.0)?.sync_all()?;
        // A link installs the staged inode atomically without rename's replace-on-Unix race.
        fs::hard_link(&self.0, destination)?;
        #[cfg(unix)]
        if let Some(parent) = destination.parent().filter(|p| !p.as_os_str().is_empty()) {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn readonly(path: &Path) -> Result<Connection, SqliteError> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

pub(crate) fn import(db: &Path, legacy: &Path) -> Result<(), SqliteError> {
    let staging = Staging::new(db)?;
    let source = crate::owner_lock::open_profile_readonly(legacy)?;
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
        ledger: crate::migrations::history(conn)?,
        sequences,
    })
}

fn inspect(path: &Path, identity: &str, full_integrity: bool) -> Result<BackupChecks, SqliteError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.len() == 0 || !metadata.is_file() {
        return Err(SqliteError::BackupIntegrityFailed {
            reason: "missing or empty backup file".into(),
        });
    }
    let conn = readonly(path)?;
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
    if !sidecar.try_exists()? {
        return Ok(false);
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&fs::read(sidecar)?) else {
        return Ok(false);
    };
    Ok(value["mode"] == ZERO_COPY
        && value["source"] == identity
        && value["ledger"] == serde_json::json!(ledger_rows(ledger))
        && WATERMARKS
            .iter()
            .all(|(name, _)| value["sequences"][name].is_i64()))
}

pub(crate) fn takeover(
    db: &Path,
    options: TakeoverOptions,
) -> Result<Option<PreRustBackupReceipt>, SqliteError> {
    let identity = fs::canonicalize(db)?.to_string_lossy().into_owned();
    let source = readonly(db)?;
    let size = fs::metadata(db)?.len();
    let large = size >= options.large_db_bytes;
    let destination = backup_path(db);
    let mut sidecar = destination.as_os_str().to_owned();
    sidecar.push(".manifest.json");
    let sidecar = PathBuf::from(sidecar);
    if large && !destination.try_exists()? {
        // SQLite caps the mapping at its build limit and falls back to ordinary page reads.
        source.pragma_update(None, "mmap_size", size)?;
        let tx = source.unchecked_transaction()?;
        let ledger = crate::migrations::history(&tx)?;
        if crate::migrations::pending_count(&ledger)? == 0 {
            if !compatible_manifest(&sidecar, &identity, &ledger)? {
                let check: String = tx.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
                if check != "ok" {
                    return Err(SqliteError::BackupIntegrityFailed {
                        reason: format!("quick_check failed: {check}"),
                    });
                }
                write_manifest(&sidecar, &snapshot(&tx, &identity)?, true)?;
            }
            return Ok(None);
        }
    }
    let current = snapshot(&source, &identity)?;
    let plan = BackupPolicy::prepare(db, &identity, current)?;
    if plan.destination().try_exists()? {
        let sidecar_exists = sidecar.try_exists()?;
        // Full integrity scan only when recovering a missing manifest sidecar.
        let checks = inspect(plan.destination(), &identity, !sidecar_exists)?;
        if sidecar_exists {
            if fs::read(&sidecar)? != manifest(&checks.snapshot, false) {
                return Err(SqliteError::BackupIntegrityFailed {
                    reason: "original source, ledger or sequence manifest differs from backup"
                        .into(),
                });
            }
            return BackupPolicy::prepare(db, &identity, checks.snapshot.clone())?
                .reuse_existing(&checks)
                .map(Some);
        }
        // A crash between publication and manifest sync precedes any live migration.
        let receipt = plan.reuse_existing(&checks)?;
        write_manifest(&sidecar, receipt.original(), false)?;
        return Ok(Some(receipt));
    }
    let (pages, pause) = if large {
        check_space(db, &source, size)?;
        (4096, Duration::ZERO)
    } else {
        (256, Duration::from_millis(2))
    };
    let staging = Staging::new(plan.destination())?;
    {
        let mut target = Connection::open(&staging.0)?;
        Backup::new(&source, &mut target)?.run_to_completion(pages, pause, None)?;
        target.execute_batch("PRAGMA journal_mode=DELETE")?;
    }
    let checks = inspect(&staging.0, &identity, true)?;
    plan.finish_online_backup(&checks, |destination| {
        write_manifest(&sidecar, &checks.snapshot, false)?;
        Ok(staging.publish(destination)?)
    })
    .map(Some)
}

fn check_space(db: &Path, source: &Connection, size: u64) -> Result<(), SqliteError> {
    // A dirty WAL can make the logical backup larger than the current main file.
    let pages: u64 = source.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let page_size: u64 = source.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let bytes = size.max(pages.saturating_mul(page_size));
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

#[cfg(windows)]
pub(crate) fn available_space(directory: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            path: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let path: Vec<_> = directory.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    // SAFETY: the UTF-16 path is terminated, the output lives through the call, other outputs are optional.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, null_mut(), null_mut()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(available)
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub(crate) fn available_space(directory: &Path) -> std::io::Result<u64> {
    use std::ffi::{CString, c_char, c_int, c_ulong};
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Statvfs {
        f_bsize: c_ulong,
        f_frsize: c_ulong,
        f_blocks: u64,
        f_bfree: u64,
        f_bavail: u64,
        f_files: u64,
        f_ffree: u64,
        f_favail: u64,
        f_fsid: c_ulong,
        f_flag: c_ulong,
        f_namemax: c_ulong,
        _spare: [u64; 16],
    }

    unsafe extern "C" {
        fn statvfs(path: *const c_char, buf: *mut Statvfs) -> c_int;
    }

    let c_path = CString::new(directory.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "NUL byte in backup path"))?;
    let mut buf = std::mem::MaybeUninit::<Statvfs>::zeroed();
    // SAFETY: c_path is NUL-terminated and buf is writable and over-provisioned for statvfs.
    if unsafe { statvfs(c_path.as_ptr(), buf.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded and initialized all POSIX statvfs fields.
    let stat = unsafe { buf.assume_init() };
    let unit = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    Ok(stat.f_bavail.saturating_mul(unit))
}

#[cfg(target_os = "macos")]
pub(crate) fn available_space(directory: &Path) -> std::io::Result<u64> {
    use std::ffi::{CString, c_char, c_int, c_ulong};
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Statvfs {
        f_bsize: c_ulong,
        f_frsize: c_ulong,
        f_blocks: u32,
        f_bfree: u32,
        f_bavail: u32,
        f_files: u32,
        f_ffree: u32,
        f_favail: u32,
        f_fsid: c_ulong,
        f_flag: c_ulong,
        f_namemax: c_ulong,
        _spare: [u64; 8],
    }

    unsafe extern "C" {
        fn statvfs(path: *const c_char, buf: *mut Statvfs) -> c_int;
    }

    let c_path = CString::new(directory.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "NUL byte in backup path"))?;
    let mut buf = std::mem::MaybeUninit::<Statvfs>::zeroed();
    // SAFETY: c_path is NUL-terminated and buf is writable and matches Darwin struct statvfs.
    if unsafe { statvfs(c_path.as_ptr(), buf.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded and initialized all Darwin statvfs fields.
    let stat = unsafe { buf.assume_init() };
    let unit = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    Ok(u64::from(stat.f_bavail).saturating_mul(unit))
}

#[cfg(not(any(
    windows,
    all(target_os = "linux", target_pointer_width = "64"),
    target_os = "macos"
)))]
pub(crate) fn available_space(directory: &Path) -> std::io::Result<u64> {
    let output = std::process::Command::new("df")
        .env("LC_ALL", "C")
        .arg("-Pk")
        .arg(directory)
        .output()?;
    if output.status.success()
        && let Some(blocks) = String::from_utf8_lossy(&output.stdout)
            .lines()
            .nth(1)
            .and_then(|line| line.split_whitespace().nth(3))
            .and_then(|field| field.parse::<u64>().ok())
    {
        return Ok(blocks.saturating_mul(1024));
    }
    Err(std::io::Error::other(
        "cannot determine free disk space for backup",
    ))
}

fn write_manifest(
    path: &Path,
    snapshot: &BackupSnapshot,
    zero_copy: bool,
) -> Result<(), SqliteError> {
    let staging = Staging::new(path)?;
    fs::write(&staging.0, manifest(snapshot, zero_copy))?;
    if path.try_exists()? {
        File::options().write(true).open(&staging.0)?.sync_all()?;
        fs::rename(&staging.0, path)?;
    } else {
        staging.publish(path)?;
    }
    Ok(())
}
