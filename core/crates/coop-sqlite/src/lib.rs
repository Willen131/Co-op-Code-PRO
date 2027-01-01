//! WAL single-writer SQLite kernel, migrations, online backup and reader pool
//! Depends only on L0; never coupled to another L1 crate, HTTP/WS or GUI

pub mod backup;
mod baseline;
pub mod batch;
pub mod config;
pub mod error;
mod event_log;
/// Shared desktop and headless home selection. Only preparation pins an adopted directory.
pub mod home_resolution;
mod kernel;
#[cfg(test)]
mod kernel_tests;
pub mod ledger;
pub mod legacy_leveldb;
mod maintenance;
mod migrations;
mod open_progress;
pub mod owner_lock;
mod reader_pool;
pub mod traits;
mod writer;

pub use home_resolution::{
    HOME_POINTER_FILE, HomeEnvSnapshot, HomeResolution, HomeSource, LEGACY_DIR_NAMES,
    has_real_user_data, preferred_home, prepare_default_home_from, read_home_pointer,
    resolve_default_home_dir, resolve_default_home_dir_from, write_home_pointer_atomic,
};
pub use kernel::SqliteKernel;
pub use writer::{DeferredIndexPolicy, SavepointUnit};

pub use backup::{
    BackupChecks, BackupPolicy, BackupSnapshot, PreRustBackupReceipt, restore_upgrade_backup,
};
pub use baseline::{BASELINE_107_MIGRATIONS, BASELINE_108_MIGRATIONS};
pub use batch::{GroupCommitPolicy, PostCommitHook, SavepointOutcome, WriteJob, WriteUnit};
pub use config::SqlitePragmas;
pub use error::SqliteError;
pub use event_log::event_log_id;
pub use ledger::{
    MigrationLedgerEntry, PreviewPlan, reconcile_v2_preview_plan, validate_migration_ledger,
};
pub use traits::{SqliteReadPoolPort, SqliteWriterPort};

#[cfg(test)]
mod tests {
    use super::SqliteError;

    #[test]
    fn corruption_preserves_extended_codes_and_distinguishes_busy() {
        for code in [11, 26, 11 | (1 << 8)] {
            assert!(matches!(
                SqliteError::from_sqlite_code(code, ""),
                SqliteError::CorruptDatabase { sqlite_code, recovery_hint }
                    if sqlite_code == code && !recovery_hint.is_empty()
            ));
        }
        assert_eq!(SqliteError::from_sqlite_code(517, ""), SqliteError::Busy);
        assert!(matches!(
            SqliteError::from_sqlite_code(19, "constraint"),
            SqliteError::QueryFailed {
                sqlite_code: 19,
                ..
            }
        ));
    }

    #[test]
    fn error_enum_formats_its_message() {
        let error = SqliteError::WriteRejected {
            reason: String::from("database is locked"),
        };
        assert_eq!(
            error.to_string(),
            "write batch rejected: database is locked"
        );
        assert!(format!("{error:?}").contains("WriteRejected"));
    }
}
