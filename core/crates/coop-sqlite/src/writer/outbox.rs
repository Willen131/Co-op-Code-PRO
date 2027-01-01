//! One bounded page per quiet period. Match the orchestrator's seven-day,
//! 500-row budget without importing the runtime into the SQLite kernel.
use rusqlite::{Connection, Result, params};

const PER_STATUS: usize = 250;

// Pin the partial index so an incomplete migration cannot turn this into a
// table scan. Seek past protected records even when many share a timestamp.
const PAGE: &str = "
    SELECT rowid, completed_at, created_at, effect_id
      FROM orchestration_v2_effect_outbox INDEXED BY idx_outbox_settled_prune_cover
     WHERE status IN ('succeeded','cancelled') AND status = ?1
       AND (completed_at, created_at, effect_id) > (?2, ?3, ?4)
       AND completed_at <= ?5
     ORDER BY completed_at, created_at, effect_id
     LIMIT ?6";

// BootRecoveryFence relies on monotonically increasing rowids. Keep the tail,
// all restart continuations (only runtime knows their sources), unknown types
// and threads with live work. A pending detach can depend on a succeeded start.
// NOT INDEXED forces point lookups by rowid instead of walking both status ranges.
const DELETE: &str = "
    DELETE FROM orchestration_v2_effect_outbox AS job NOT INDEXED
     WHERE rowid IN (SELECT value FROM json_each(?1))
       AND rowid < (SELECT max(rowid) FROM orchestration_v2_effect_outbox)
       AND status IN ('succeeded','cancelled')
       AND lease_owner IS NULL AND lease_expires_at IS NULL
       AND effect_type IN (
          'provider-session.detach', 'provider-thread.rollback', 'checkpoint.capture',
          'scheduled-tasks.cleanup', 'terminal.cleanup', 'preview.cleanup',
          'attachment.cleanup', 'thread-title.generate', 'delegated-tasks.stop',
          'provider-session.apply-model-selection', 'provider-session.apply-runtime-policy',
          'provider-session.apply-thread-title', 'provider-turn.start', 'provider-turn.interrupt',
          'provider-turn.steer', 'provider-turn.restart', 'runtime-request.respond')
       AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_effect_outbox AS live
           WHERE live.thread_id = job.thread_id AND live.status IN ('pending','running'))
       AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_runs AS run
           WHERE run.thread_id = job.thread_id
             AND run.status IN ('queued','preparing','starting','running','waiting'))";

#[derive(Default)]
struct Cursor {
    completed: String,
    created: String,
    effect: String,
}

#[derive(Default)]
pub(super) struct Pruner {
    cursors: [Cursor; 2],
}

impl Pruner {
    pub(super) fn batch(&mut self, db: &mut Connection) -> Result<usize> {
        let cutoff: String = db.query_row(
            "SELECT CAST(unixepoch('now','-7 days') * 1000 AS TEXT)",
            [],
            |row| row.get(0),
        )?;
        self.prune(db, &cutoff)
    }

    fn prune(&mut self, db: &mut Connection, cutoff: &str) -> Result<usize> {
        let tx = db.transaction()?;
        let mut ids = Vec::<i64>::new();
        let mut next = [Cursor::default(), Cursor::default()];
        {
            let mut page = tx.prepare_cached(PAGE)?;
            for (i, status) in ["succeeded", "cancelled"].into_iter().enumerate() {
                let cursor = &self.cursors[i];
                let mut rows = page.query(params![
                    status,
                    cursor.completed,
                    cursor.created,
                    cursor.effect,
                    cutoff,
                    PER_STATUS
                ])?;
                let mut seen = 0;
                while let Some(row) = rows.next()? {
                    seen += 1;
                    let completed = row.get_ref(1)?.as_str()?;
                    // The runtime writes decimal Unix milliseconds. Never guess
                    // settlement from creation time or an ambiguous legacy value.
                    if completed.len() == 13 && completed.bytes().all(|b| b.is_ascii_digit()) {
                        ids.push(row.get(0)?);
                    }
                    if seen == PER_STATUS {
                        next[i] = Cursor {
                            completed: completed.to_owned(),
                            created: row.get(2)?,
                            effect: row.get(3)?,
                        };
                    }
                }
            }
        }
        let deleted = if ids.is_empty() {
            0
        } else {
            let json = serde_json::to_string(&ids)
                .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
            tx.execute(DELETE, [json])?
        };
        tx.commit()?;
        self.cursors = next;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUTOFF: &str = "1700000000000";

    fn database() -> std::result::Result<Connection, crate::SqliteError> {
        let mut db = Connection::open_in_memory()?;
        crate::migrations::apply(&mut db, false)?;
        Ok(db)
    }

    #[test]
    fn only_expired_unleased_and_unreferenced_rows_are_removed()
    -> std::result::Result<(), crate::SqliteError> {
        let mut db = database()?;
        db.execute_batch(
            "
            WITH cases(id, status, kind, stamp) AS (VALUES
              ('old', 'succeeded', 'terminal.cleanup', '1699999999999'),
              ('cutoff', 'cancelled', 'checkpoint.capture', '1700000000000'),
              ('young', 'succeeded', 'thread-title.generate', '1700000000001'),
              ('bad', 'succeeded', 'thread-title.generate', '169999999999x'),
              ('missing', 'cancelled', 'terminal.cleanup', NULL),
              ('failed', 'failed', 'terminal.cleanup', '1600000000000'),
              ('running', 'running', 'terminal.cleanup', '1600000000000'),
              ('continued', 'succeeded', 'provider-runtime.continue', '1600000000000'),
              ('unknown', 'succeeded', 'future.effect', '1600000000000'),
              ('leased', 'cancelled', 'preview.cleanup', '1600000000000'),
              ('expiring', 'succeeded', 'preview.cleanup', '1600000000000'),
              ('start', 'succeeded', 'provider-turn.start', '1600000000000'),
              ('detach', 'pending', 'provider-session.detach', NULL),
              ('active', 'succeeded', 'provider-turn.start', '1600000000000'),
              ('tail', 'succeeded', 'terminal.cleanup', '1600000000000'))
            INSERT INTO orchestration_v2_effect_outbox
              (effect_id, command_id, thread_id, effect_type, payload_json, status, available_at,
               created_at, updated_at, completed_at, lease_owner, lease_expires_at)
            SELECT id, id, CASE WHEN id='detach' THEN 'start' ELSE id END, kind, '{}', status,
                   '0', '1500000000000', '0', stamp, CASE WHEN id='leased' THEN 'worker' END,
                   CASE WHEN id='expiring' THEN '1700000000001' END FROM cases;
            INSERT INTO orchestration_v2_projection_runs
             (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)
             VALUES ('run', 'active', 1, 'test', 'waiting', '0', '{}');
            INSERT INTO orchestration_command_receipts
             (command_id, aggregate_kind, aggregate_id, accepted_at, result_sequence, status)
             VALUES ('old', 'thread', 'old', '0', 1, 'accepted');",
        )?;
        let mut prune = Pruner::default();
        assert_eq!(prune.prune(&mut db, CUTOFF)?, 2);
        assert_eq!(prune.prune(&mut db, CUTOFF)?, 0);
        let remaining: i64 = db.query_row(
            "SELECT count(*) FROM orchestration_v2_effect_outbox WHERE effect_id NOT IN ('old','cutoff')",
            [], |row| row.get(0))?;
        assert_eq!(remaining, 13);
        assert!(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id='old')",
            [],
            |row| row.get::<_, bool>(0)
        )?);
        Ok(())
    }

    #[test]
    fn tied_timestamps_advance_past_protected_pages_and_rollback_keeps_cursor()
    -> std::result::Result<(), crate::SqliteError> {
        let mut db = database()?;
        db.execute_batch(
            "
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<501),
              states(s) AS (VALUES('succeeded'),('cancelled'))
            INSERT INTO orchestration_v2_effect_outbox
              (effect_id, command_id, thread_id, effect_type, payload_json, status, available_at,
               created_at, updated_at, completed_at)
            SELECT printf('%s-%04d',s,i), 'cmd', 't',
                   CASE WHEN i<=250 THEN 'provider-runtime.continue' ELSE 'preview.cleanup' END,
                   '{}', s, '0', '0', '0', '1600000000000' FROM n CROSS JOIN states;
            CREATE TRIGGER fail_prune BEFORE DELETE ON orchestration_v2_effect_outbox
            BEGIN SELECT RAISE(ABORT,'stop'); END;",
        )?;
        let mut prune = Pruner::default();
        assert_eq!(prune.prune(&mut db, CUTOFF)?, 0);
        assert!(prune.prune(&mut db, CUTOFF).is_err());
        db.execute_batch("DROP TRIGGER fail_prune")?;
        assert_eq!(prune.prune(&mut db, CUTOFF)?, 500);
        assert_eq!(prune.prune(&mut db, CUTOFF)?, 1);
        assert_eq!(prune.prune(&mut db, CUTOFF)?, 0);
        Ok(())
    }

    #[test]
    fn pruning_seeks_the_covering_index_and_deletes_by_rowid()
    -> std::result::Result<(), crate::SqliteError> {
        let db = database()?;
        for (sql, args, expected) in [
            (
                PAGE,
                params!["succeeded", "", "", "", CUTOFF, PER_STATUS],
                "SEARCH orchestration_v2_effect_outbox USING COVERING INDEX idx_outbox_settled_prune_cover",
            ),
            (
                DELETE,
                params!["[1]"],
                "SEARCH job USING INTEGER PRIMARY KEY",
            ),
        ] {
            let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let plan = stmt
                .query_map(args, |row| row.get::<_, String>(3))?
                .collect::<Result<Vec<_>>>()?;
            assert!(plan.iter().any(|line| line.contains(expected)), "{plan:?}");
            assert!(
                !plan.iter().any(|line| line.contains("TEMP B-TREE")
                    || line.starts_with("SCAN ") && !line.contains("json_each")),
                "{plan:?}"
            );
        }
        Ok(())
    }
}
