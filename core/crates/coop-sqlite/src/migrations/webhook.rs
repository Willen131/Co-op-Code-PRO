use super::Schema;
use rusqlite::Transaction;

// SQLite cannot add an FK to an existing column. Move the old tables aside
// before applying tables.sql so fresh and upgraded databases share one DDL.
pub(super) fn prepare_rebuild(tx: &Transaction<'_>) -> rusqlite::Result<Vec<&'static str>> {
    let mut rebuild = Vec::new();
    for table in [
        "scheduled_task_webhook_deliveries",
        "scheduled_task_webhook_relay_deliveries",
    ] {
        if tx.table_exists(table)? {
            tx.execute_batch(&format!("ALTER TABLE {table} RENAME TO {table}_pre108"))?;
            rebuild.push(table);
        }
    }
    Ok(rebuild)
}

pub(super) fn restore_deliveries(tx: &Transaction<'_>, table: &str) -> rusqlite::Result<()> {
    // Retention uses rowid to break timestamp ties. Copy by column name so
    // legacy column order cannot shuffle values.
    let columns = match table {
        "scheduled_task_webhook_deliveries" => {
            "rowid, delivery_id, task_id, received_at, method, query, headers_json, body,
             body_bytes, body_truncated, outcome, signature_verified, missing_fields_json,
             rendered_prompt, error"
        }
        _ => "rowid, relay_delivery_id, task_id, seen_at",
    };
    let copied = tx.execute(
        &format!(
            "INSERT INTO {table} ({columns})
             SELECT {columns} FROM {table}_pre108 d
             WHERE EXISTS (SELECT 1 FROM scheduled_tasks WHERE task_id = d.task_id)"
        ),
        [],
    )?;
    let total: usize = tx.query_row(&format!("SELECT count(*) FROM {table}_pre108"), [], |r| {
        r.get(0)
    })?;
    if copied < total {
        // Keep historical orphans recoverable without attaching them to a
        // future task that happens to reuse the same ID.
        tx.execute_batch(&format!(
            "CREATE TABLE {table}_orphans_108 AS
             SELECT d.rowid AS original_rowid, d.* FROM {table}_pre108 d
             WHERE NOT EXISTS (SELECT 1 FROM scheduled_tasks WHERE task_id = d.task_id)"
        ))?;
    }
    // indexes.sql recreates the delivery indexes on the new tables.
    tx.execute_batch(&format!("DROP TABLE {table}_pre108"))
}
