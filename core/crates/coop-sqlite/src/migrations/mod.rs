//! The DDL is the pinned post-108 sqlite_schema. Apply pending data changes
//! and publish their Effect identities in the same transaction.
mod backfill;
mod citations;
mod columns;
mod images;
mod legacy;
mod settlements;
mod webhook;

use crate::{
    BASELINE_108_MIGRATIONS as BASELINE, MigrationLedgerEntry, SqliteError,
    validate_migration_ledger,
};
use rusqlite::{Connection, Transaction};
use std::collections::{HashSet, VecDeque};

pub(crate) fn pending_count(ledger: &[MigrationLedgerEntry]) -> Result<usize, SqliteError> {
    validate_migration_ledger(ledger)?;
    Ok(BASELINE.len() - ledger.len())
}

pub(crate) fn covering_indexes(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(include_str!("indexes_covering.sql"))
}

pub(crate) fn covering_index_statements() -> Vec<(String, String)> {
    let stripped = include_str!("indexes_covering.sql")
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    stripped
        .split(';')
        .filter_map(|chunk| {
            let sql = chunk.trim();
            if sql.is_empty() {
                return None;
            }
            let normalized = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            let rest = normalized
                .strip_prefix("CREATE INDEX IF NOT EXISTS ")
                .or_else(|| normalized.strip_prefix("CREATE UNIQUE INDEX IF NOT EXISTS "))?;
            let name_len = rest.find(|c: char| c.is_ascii_whitespace() || c == '(')?;
            Some((rest[..name_len].to_owned(), sql.to_owned()))
        })
        .collect()
}

pub(crate) fn missing_covering_indexes(
    db: &Connection,
) -> rusqlite::Result<VecDeque<(String, String)>> {
    let mut stmt = db.prepare("SELECT name FROM sqlite_schema WHERE type = 'index'")?;
    let existing: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(covering_index_statements()
        .into_iter()
        .filter(|(name, _)| !existing.contains(name.as_str()))
        .collect())
}

pub(crate) fn history(db: &Connection) -> Result<Vec<MigrationLedgerEntry>, SqliteError> {
    if !db.table_exists("effect_sql_migrations")? {
        return Ok(Vec::new());
    }
    let timestamp = if db.column_exists("effect_sql_migrations", "created_at")? {
        "CAST(created_at AS TEXT)"
    } else {
        "''"
    };
    let mut stmt = db.prepare(&format!(
        "SELECT migration_id, name, {timestamp} FROM effect_sql_migrations ORDER BY migration_id"
    ))?;
    Ok(stmt
        .query_map([], |row| {
            Ok(MigrationLedgerEntry {
                migration_id: row.get(0)?,
                name: row.get(1)?,
                created_at: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
pub(crate) fn apply(db: &mut Connection, defer_covering: bool) -> Result<(), SqliteError> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    apply_in_transaction(&tx, defer_covering)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn apply_in_transaction(
    tx: &Transaction<'_>,
    defer_covering: bool,
) -> Result<(), SqliteError> {
    let ledger = history(tx)?;
    let preview = validate_migration_ledger(&ledger)?;
    if ledger.len() == BASELINE.len() {
        if !defer_covering {
            covering_indexes(tx)?;
        }
        return Ok(());
    }
    let mut version = ledger.last().map_or(0, |r| r.migration_id);
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS effect_sql_migrations (
        migration_id integer PRIMARY KEY NOT NULL,
        created_at datetime NOT NULL DEFAULT current_timestamp,
        name VARCHAR(255) NOT NULL
    )",
    )?;
    if preview.is_none() {
        legacy::upgrade(tx, version)?;
    }
    let has_counts = tx.table_exists("orchestration_v2_projection_thread_item_counts")?;
    let rebuild = if version < 108 {
        webhook::prepare_rebuild(tx)?
    } else {
        Vec::new()
    };
    tx.execute_batch(include_str!("tables.sql"))?;
    for table in rebuild {
        webhook::restore_deliveries(tx, table)?;
    }
    if version < 107 {
        for &(table, definition) in columns::ADDITIONS {
            if let Some((name, _)) = definition.split_once(' ')
                && !tx.column_exists(table, name)?
            {
                tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {definition}"))?;
            }
        }
    }
    if let Some(plan) = preview {
        for (from, to) in plan.moves {
            tx.execute(
                "UPDATE effect_sql_migrations SET migration_id=?2 WHERE migration_id=?1",
                (from, to),
            )?;
            version = version.max(to);
        }
        for &(id, name) in plan.execute {
            record(tx, id, name)?;
        }
    }
    if version < 55 {
        tx.execute_batch(include_str!("foundation.sql"))?;
        tx.execute_batch(include_str!("events.sql"))?;
    }
    if version < 64 {
        legacy::links(tx, version)?;
    }
    if version < 66 {
        settlements::migrate(tx)?;
    }
    for &(id, sql) in backfill::STEPS {
        if version < id {
            tx.execute_batch(sql)?;
        }
    }
    tx.execute_batch(include_str!("indexes.sql"))?;
    if !defer_covering {
        covering_indexes(tx)?;
    }
    if version < 102 || !has_counts {
        tx.execute_batch("DELETE FROM orchestration_v2_projection_turn_item_counts;
            INSERT INTO orchestration_v2_projection_turn_item_counts(thread_id, run_key, item_count)
            SELECT thread_id, COALESCE(run_id,''), COUNT(*) FROM orchestration_v2_projection_turn_items
            GROUP BY thread_id, COALESCE(run_id,'');
            DELETE FROM orchestration_v2_projection_thread_item_counts;
            INSERT INTO orchestration_v2_projection_thread_item_counts(thread_id, item_count)
            SELECT thread_id, SUM(item_count) FROM orchestration_v2_projection_turn_item_counts
            WHERE run_key='' OR EXISTS (SELECT 1 FROM orchestration_v2_projection_runs WHERE run_id=run_key)
            GROUP BY thread_id;")?;
    }
    tx.execute_batch(include_str!("counts.sql"))?;
    if version < 81 {
        citations::migrate(tx)?;
    }
    search(tx, version)?;
    if version < 107 {
        images::migrate(tx)?;
    }
    for &(id, name) in BASELINE {
        if id > version {
            record(tx, id, name)?;
        }
    }
    Ok(())
}

fn record(db: &Connection, id: i64, name: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO effect_sql_migrations(migration_id,name) VALUES (?1,?2)",
        (id, name),
    )?;
    Ok(())
}

fn search(db: &Connection, version: i64) -> rusqlite::Result<()> {
    let existing = db.table_exists("orchestration_v2_message_search")?;
    if !existing && let Err(error) = db.execute_batch(include_str!("search.sql")) {
        if error.sqlite_error().is_some_and(|e| e.extended_code == 1)
            && (error.to_string().contains("tokenizer")
                || error.to_string().contains("no such module: fts5"))
        {
            return Ok(());
        }
        return Err(error);
    }
    if version < 81 || !existing {
        db.execute_batch("DROP TRIGGER IF EXISTS orchestration_v2_message_search_insert;
            DROP TRIGGER IF EXISTS orchestration_v2_message_search_update;
            DROP TRIGGER IF EXISTS orchestration_v2_message_search_delete;
            INSERT INTO orchestration_v2_message_search(orchestration_v2_message_search) VALUES ('delete-all')")?;
        db.execute_batch(include_str!("refill.sql"))?;
    }
    db.execute_batch(include_str!("search_triggers.sql"))
}

pub(crate) trait Schema {
    fn table_exists(&self, name: &str) -> rusqlite::Result<bool>;
    fn column_exists(&self, table: &str, column: &str) -> rusqlite::Result<bool>;
}

impl Schema for Connection {
    fn table_exists(&self, name: &str) -> rusqlite::Result<bool> {
        self.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [name],
            |row| row.get(0),
        )
    }

    fn column_exists(&self, table: &str, column: &str) -> rusqlite::Result<bool> {
        self.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            (table, column),
            |row| row.get(0),
        )
    }
}
