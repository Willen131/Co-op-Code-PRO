//! Read and parse outside the writer. Only matching hits and a progress
//! watermark pass through the single writer, in the same transaction.
use super::{Hits, SKILL_EXTRACTOR_VERSION, Usage, extract};
use coop_sqlite::{SqliteError, SqliteKernel};
use serde_json::Value;
use std::sync::Weak;

struct Record {
    thread: String,
    run: Option<String>,
    turn: Option<String>,
    at: String,
    source: String,
    hits: Hits,
}

const PAGE: usize = 64;
const PAGE_HITS: usize = 256;

#[cfg(test)]
mod tests;

// Store the version beside both cursors. Advance it with the reset, so an
// interrupted upgrade resumes at the last committed page. Keep existing hits
// because retention may already have removed their original input.
fn prepare_backfill(kernel: &SqliteKernel) -> Result<(), SqliteError> {
    kernel.submit_write(|tx| {
        let changed = tx.execute(
            "INSERT INTO orchestration_v2_skill_usage_backfill(source,last_rowid)
             VALUES('extractor_version',?1)
             ON CONFLICT(source) DO UPDATE SET last_rowid=excluded.last_rowid
             WHERE last_rowid < excluded.last_rowid",
            [SKILL_EXTRACTOR_VERSION],
        )?;
        if changed != 0 {
            tx.execute(
                "DELETE FROM orchestration_v2_skill_usage_backfill
                 WHERE source IN ('messages','turn_items')",
                [],
            )?;
        }
        Ok(())
    })
}

fn backfill_page(kernel: &SqliteKernel, messages: bool) -> Result<bool, SqliteError> {
    let (table, query) = if messages {
        ("messages", "SELECT rowid,thread_id,run_id,NULL,created_at,message_id,
                      CASE WHEN role='user' THEN payload_json END
                      FROM orchestration_v2_projection_messages WHERE rowid>?1 ORDER BY rowid LIMIT ?2")
    } else {
        ("turn_items", "SELECT rowid,thread_id,run_id,provider_turn_id,updated_at,turn_item_id,
                        CASE WHEN type IN ('dynamic_tool','command_execution','mcp_tool_call') THEN payload_json END
                        FROM orchestration_v2_projection_turn_items WHERE rowid>?1 ORDER BY rowid LIMIT ?2")
    };
    let (last, count, more, records) = kernel.read(|db| {
        let mut last = db.query_row(
            "SELECT COALESCE((SELECT last_rowid FROM orchestration_v2_skill_usage_backfill WHERE source=?1),0)",
            [table], |r| r.get::<_,i64>(0))?;
        let mut stmt = db.prepare_cached(query)?;
        let mut rows = stmt.query((last, PAGE))?;
        let mut records = Vec::new();
        let mut count = 0;
        let mut hit_count = 0;
        while let Some(row) = rows.next()? {
            last = row.get(0)?;
            count += 1;
            let Some(payload) = row.get::<_, Option<String>>(6)? else { continue };
            let Ok(item) = serde_json::from_str::<Value>(&payload) else { continue };
            let hits = extract(&item, messages);
            if hits.is_empty() { continue; }
            hit_count += hits.len();
            let id: String = row.get(5)?;
            records.push(Record {
                thread: row.get(1)?,
                run: row.get(2)?,
                turn: row.get(3)?,
                at: row.get(4)?,
                source: format!("{}:{id}", if messages { "message" } else { "item" }),
                hits,
            });
            if hit_count >= PAGE_HITS { break; }
        }
        Ok((last, count, count == PAGE || hit_count >= PAGE_HITS, records))
    })?;
    if count == 0 {
        return Ok(false);
    }
    kernel.submit_write(move |tx| {
        for record in records {
            Usage {
                thread: &record.thread,
                run: record.run.as_deref(),
                turn: record.turn.as_deref(),
                at: &record.at,
                source: record.source,
                provider: None,
            }
            .record(tx, record.hits)?;
        }
        tx.execute(
            "INSERT INTO orchestration_v2_skill_usage_backfill(source,last_rowid) VALUES(?1,?2)
             ON CONFLICT(source) DO UPDATE SET last_rowid=MAX(last_rowid,excluded.last_rowid)",
            (table, last),
        )?;
        Ok(more)
    })
}

pub fn start_backfill(kernel: Weak<SqliteKernel>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        let mut initialize = true;
        for messages in [false, true] {
            loop {
                let Some(db) = kernel.upgrade() else { return };
                let first = std::mem::take(&mut initialize);
                match tokio::task::spawn_blocking(move || {
                    if first {
                        prepare_backfill(&db)?;
                    }
                    backfill_page(&db, messages)
                })
                .await
                {
                    Ok(Ok(true)) => tokio::task::yield_now().await,
                    Ok(Ok(false)) => break,
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "skill usage backfill paused");
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "skill usage worker stopped");
                        return;
                    }
                }
            }
        }
    });
}
