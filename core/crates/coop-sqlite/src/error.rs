//! @layer L1
//! @purpose Classify kernel failures without exposing a driver type
//! @invariants Preserve extended SQLite codes and never rebuild a corrupt database
//! @public-surface SqliteError

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SqliteError {
    #[error("SQLite is busy")]
    Busy,
    #[error("database corruption (SQLite {sqlite_code}): {recovery_hint}")]
    CorruptDatabase {
        sqlite_code: i32,
        recovery_hint: String,
    },
    #[error("server owns database (pid {owner_pid:?})")]
    ServerOwnsDatabase { owner_pid: Option<u32> },
    #[error("migration {migration_id}: expected {expected}, found {found:?}")]
    BadMigrationState {
        migration_id: i64,
        expected: String,
        found: Option<String>,
    },
    #[error("pre-Rust backup verification failed: {reason}")]
    BackupIntegrityFailed { reason: String },
    #[error("savepoint rolled back: {source}")]
    SavepointRolledBack { source: Box<SqliteError> },
    #[error("SQLite kernel is shutting down")]
    ShuttingDown,
    #[error("SQLite query failed ({sqlite_code}): {message}")]
    QueryFailed { sqlite_code: i32, message: String },
    #[error("write batch rejected: {reason}")]
    WriteRejected { reason: String },
}

impl SqliteError {
    pub fn from_sqlite_code(sqlite_code: i32, message: impl Into<String>) -> Self {
        match sqlite_code & 0xff {
            5 => Self::Busy,
            11 | 26 => Self::CorruptDatabase {
                sqlite_code,
                recovery_hint: "Stop all writers, preserve the database and sidecars, and verify a backup before recovery.".into(),
            },
            _ => Self::QueryFailed {
                sqlite_code,
                message: message.into(),
            },
        }
    }
}

impl From<rusqlite::Error> for SqliteError {
    fn from(error: rusqlite::Error) -> Self {
        let code = error.sqlite_error().map_or(0, |err| err.extended_code);
        Self::from_sqlite_code(code, error.to_string())
    }
}

impl From<std::io::Error> for SqliteError {
    fn from(error: std::io::Error) -> Self {
        Self::WriteRejected {
            reason: error.to_string(),
        }
    }
}
