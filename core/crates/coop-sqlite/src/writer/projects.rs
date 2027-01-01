//! Invalidate project grants at the same boundary as the single writer's COMMIT.
use parking_lot::RwLock;
use rusqlite::{Connection, Transaction, functions::FunctionFlags};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Default)]
pub(super) struct ProjectChanges {
    dirty: Arc<AtomicBool>,
    generation: Arc<RwLock<u64>>,
}

impl ProjectChanges {
    pub(super) fn observe(db: &Connection) -> rusqlite::Result<Self> {
        let changes = Self::default();
        let dirty = Arc::clone(&changes.dirty);
        // Connection-local triggers also see bulk DELETE, with no per-row hook
        // on the high-volume event tables and no change to the on-disk schema.
        db.create_scalar_function(
            "coop_projects_changed",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
            move |_| {
                dirty.store(true, Ordering::Relaxed);
                Ok(0_i64)
            },
        )?;
        for verb in ["INSERT", "UPDATE", "DELETE"] {
            db.execute_batch(&format!(
                "CREATE TEMP TRIGGER coop_projects_{verb} AFTER {verb} ON main.projection_projects
                 BEGIN SELECT coop_projects_changed(); END;"
            ))?;
        }
        Ok(changes)
    }

    pub(super) fn generation(&self) -> u64 {
        *self.generation.read()
    }

    pub(super) fn commit(&self, tx: Transaction<'_>) -> rusqlite::Result<()> {
        // Only the writer sets/consumes dirty. A rolled-back savepoint can
        // cause an extra refresh, never a stale grant. Readers cannot see a
        // completed project commit paired with the previous generation.
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return tx.commit();
        }
        let mut generation = self.generation.write();
        tx.commit()?;
        *generation = generation.wrapping_add(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_project_writes_invalidate_grants_at_commit() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE projection_projects(root); CREATE TABLE events(data);")?;
        let changes = ProjectChanges::observe(&db)?;
        for (sql, before, after) in [
            ("INSERT INTO events VALUES (1)", 0, 0),
            ("INSERT INTO projection_projects VALUES ('a'), ('b')", 0, 1),
            ("UPDATE projection_projects SET root='c'", 1, 2),
            ("DELETE FROM projection_projects", 2, 3),
        ] {
            let tx = db.transaction()?;
            tx.execute(sql, [])?;
            assert_eq!(changes.generation(), before);
            changes.commit(tx)?;
            assert_eq!(changes.generation(), after);
        }
        Ok(())
    }
}
