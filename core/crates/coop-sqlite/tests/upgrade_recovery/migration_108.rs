use super::{Home, Result};
use coop_sqlite::SqliteKernel;
use rusqlite::Connection;

#[test]
fn online_reclaim_spans_batches_and_preserves_an_open_reader() -> Result {
    let home = Home::new()?;
    let kernel = SqliteKernel::open(&home.0.join("incremental.sqlite"))?;
    kernel.submit_write(|tx| {
        tx.execute_batch("CREATE TABLE ballast(x); INSERT INTO ballast VALUES(zeroblob(8388608)); DELETE FROM ballast")?;
        Ok(())
    })?;
    let reader = Connection::open(home.0.join("incremental.sqlite"))?;
    reader.execute_batch("BEGIN; SELECT * FROM ballast")?;
    let pages = || reader.query_row("PRAGMA freelist_count", [], |r| r.get::<_, u32>(0));
    let snapshot = pages()?;
    assert!(snapshot > coop_sqlite::SqlitePragmas::INCREMENTAL_VACUUM_MAX_PAGES);
    assert_eq!(kernel.reclaim_database_space()?, snapshot);
    assert_eq!(pages()?, snapshot);
    reader.execute_batch("ROLLBACK")?;
    assert_eq!(pages()?, 0);
    kernel.shutdown()?;
    Ok(())
}

#[test]
fn upgrades_webhooks_without_losing_history_and_keeps_usage_independent_of_items() -> Result {
    let home = Home::new()?;
    let db = Connection::open(home.db())?;
    db.execute_batch(
        "DELETE FROM effect_sql_migrations WHERE migration_id=108;
         DROP TABLE orchestration_v2_projection_skill_usages;
         DROP TABLE orchestration_v2_skill_usage_backfill;
         DROP TABLE scheduled_task_webhook_deliveries;
         DROP TABLE scheduled_task_webhook_relay_deliveries;
         CREATE TABLE scheduled_task_webhook_deliveries (
             delivery_id TEXT PRIMARY KEY, task_id TEXT NOT NULL, received_at TEXT NOT NULL,
             method TEXT NOT NULL, query TEXT NOT NULL, headers_json TEXT NOT NULL,
             body TEXT NOT NULL, body_bytes INTEGER NOT NULL, body_truncated INTEGER NOT NULL,
             outcome TEXT NOT NULL, signature_verified INTEGER NOT NULL,
             missing_fields_json TEXT NOT NULL, rendered_prompt TEXT, error TEXT);
         CREATE TABLE scheduled_task_webhook_relay_deliveries (
             relay_delivery_id TEXT PRIMARY KEY, task_id TEXT NOT NULL, seen_at TEXT NOT NULL);
         CREATE INDEX idx_scheduled_task_webhook_deliveries_task
             ON scheduled_task_webhook_deliveries(task_id, received_at);
         CREATE INDEX idx_scheduled_task_webhook_relay_deliveries_seen
             ON scheduled_task_webhook_relay_deliveries(seen_at);
         INSERT INTO scheduled_tasks (
             task_id,title,prompt,enabled,schedule_json,project_id,workspace_strategy_json,
             model_selection_json,runtime_mode,interaction_mode,created_by,creation_source,
             created_at,updated_at,last_run_status,run_count)
         VALUES ('active','name','prompt',1,'{}','project','{}','{}','full-access','default',
             'user','web','a','b','never',0);
         INSERT INTO scheduled_task_webhook_deliveries VALUES
             ('d','active','now','POST','','{}','payload',7,0,'accepted',1,'[]','text',NULL),
             ('o','gone','now','POST','','{}','old',3,0,'filtered',0,'[]',NULL,'error');
         UPDATE scheduled_task_webhook_deliveries SET rowid=42 WHERE delivery_id='d';
         INSERT INTO scheduled_task_webhook_relay_deliveries VALUES
             ('r','active','now'),('s','gone','past');",
    )?;
    drop(db);
    SqliteKernel::open(&home.db())?.shutdown()?;

    let db = Connection::open(home.db())?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    let scalar = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0));
    assert_eq!(scalar("SELECT count(*) FROM effect_sql_migrations")?, 108);
    assert_eq!(scalar("SELECT count(*) FROM pragma_foreign_key_check")?, 0);
    assert_eq!(
        scalar(
            "SELECT rowid FROM scheduled_task_webhook_deliveries
                WHERE delivery_id='d' AND body='payload' AND rendered_prompt='text'"
        )?,
        42
    );
    assert_eq!(
        scalar(
            "SELECT count(*) FROM scheduled_task_webhook_relay_deliveries
                WHERE relay_delivery_id='r' AND seen_at='now'"
        )?,
        1
    );
    assert_eq!(
        scalar(
            "SELECT count(*) FROM scheduled_task_webhook_deliveries_orphans_108
                WHERE delivery_id='o' AND body='old' AND error='error'"
        )?,
        1
    );
    assert_eq!(
        scalar(
            "SELECT count(*) FROM scheduled_task_webhook_relay_deliveries_orphans_108
                WHERE relay_delivery_id='s' AND seen_at='past'"
        )?,
        1
    );
    assert_eq!(
        scalar(
            "SELECT count(*) FROM sqlite_schema WHERE type='index' AND name IN (
                'idx_scheduled_task_webhook_deliveries_task',
                'idx_scheduled_task_webhook_relay_deliveries_seen',
                'idx_scheduled_task_webhook_relay_deliveries_task')"
        )?,
        3
    );
    db.execute_batch(
        "DELETE FROM scheduled_tasks WHERE task_id='active';
         INSERT INTO orchestration_v2_projection_skill_usages
             (thread_id,source_id,skill_key,used_at) VALUES ('t','item','tool','now');
         INSERT INTO orchestration_v2_skill_usage_backfill VALUES ('items',42);",
    )?;
    assert_eq!(
        scalar("SELECT count(*) FROM scheduled_task_webhook_deliveries")?,
        0
    );
    assert_eq!(
        scalar("SELECT count(*) FROM scheduled_task_webhook_relay_deliveries")?,
        0
    );
    drop(db);
    SqliteKernel::open(&home.db())?.shutdown()?;
    let db = Connection::open(home.db())?;
    assert_eq!(
        db.execute(
            "INSERT INTO orchestration_v2_projection_skill_usages
                (thread_id,source_id,skill_key,used_at) VALUES
                ('t','item','tool','later'),('t','item','other','later'),('u','item','tool','later')
             ON CONFLICT(thread_id,source_id,skill_key) DO NOTHING",
            [],
        )?,
        2
    );
    assert_eq!(
        db.query_row(
            "SELECT last_rowid FROM orchestration_v2_skill_usage_backfill
                      WHERE source='items'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        42
    );
    Ok(())
}
