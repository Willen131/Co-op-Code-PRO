//! @layer L1
//! @purpose WAL single-writer SQLite kernel, migrations, online backup and reader pool
//! @invariants Depends only on L0; never coupled to another L1 crate, HTTP/WS or GUI
//! @public-surface SqliteKernel, SqliteWriterPort, SqliteReadPoolPort, GroupCommitPolicy, BackupPolicy, validate_migration_ledger, SqliteError

pub mod backup;
mod baseline;
pub mod batch;
pub mod config;
pub mod error;
mod kernel;
mod maintenance;
#[cfg(test)]
mod kernel_tests;
pub mod ledger;
pub mod legacy_leveldb;
mod migrations;
pub mod owner_lock;
mod reader_pool;
pub mod traits;
mod writer;

pub use kernel::SqliteKernel;
pub use writer::SavepointUnit;

pub use backup::{BackupChecks, BackupPolicy, BackupSnapshot, PreRustBackupReceipt};
pub use baseline::BASELINE_107_MIGRATIONS;
pub use batch::{GroupCommitPolicy, PostCommitHook, SavepointOutcome, WriteJob, WriteUnit};
pub use config::SqlitePragmas;
pub use error::SqliteError;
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
