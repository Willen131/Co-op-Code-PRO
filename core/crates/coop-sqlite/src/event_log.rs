//! Resume cursors belong to a single durable history, even across normal restarts.
use rusqlite::Connection;

const CREATE: &str = "CREATE TABLE IF NOT EXISTS orchestration_event_log_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    event_log_id TEXT NOT NULL CHECK(length(event_log_id) = 32)
)";

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(CREATE)?;
    // Keep normal startup read-only when the identity is already present.
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_event_log_identity WHERE singleton=1)",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        rotate(db)?;
    }
    Ok(())
}

/// A restored copy can have exactly the same sequence as the history it replaces.
pub(crate) fn rotate(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(CREATE)?;
    db.execute(
        "INSERT OR REPLACE INTO orchestration_event_log_identity
        (singleton, event_log_id) VALUES (1, lower(hex(randomblob(16))))",
        [],
    )?;
    Ok(())
}

pub fn event_log_id(db: &Connection) -> rusqlite::Result<String> {
    db.prepare_cached(
        "SELECT event_log_id FROM orchestration_event_log_identity WHERE singleton=1",
    )?
    .query_row([], |row| row.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_open_preserves_identity_while_restoration_forks_it() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        let original = event_log_id(&db)?;
        assert_eq!(original.len(), 32);
        let before = db.total_changes();
        initialize(&db)?;
        assert_eq!(before, db.total_changes());
        assert_eq!(event_log_id(&db)?, original);
        rotate(&db)?;
        assert_ne!(event_log_id(&db)?, original);
        Ok(())
    }
}
