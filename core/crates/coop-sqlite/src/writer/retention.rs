//! One keyset page per quiet period. Bound both the number of headers visited
//! and the bytes fetched, even when every row on a page is protected.
use rusqlite::{Connection, OptionalExtension, Result, Transaction};
use serde_json::Value;

#[cfg(test)]
mod tests;

const PAGE: usize = 128;
const BYTE_LIMIT: usize = 4 * 1024 * 1024;
const OUTPUT_LIMIT: usize = 64 * 1024;

// Protect the latest version of each stream (the sink uses MAX + 1), command
// receipts and outbox dependencies. Never discard structural events, rollback
// markers, or events whose projected tool and settled run cannot be verified.
const EVENTS: &str = "
    SELECT sequence, octet_length(payload_json), stream_id,
           application_event_version=2 AND aggregate_kind='thread'
           AND event_type IN ('turn-item.updated','turn_item.updated')
           AND (CASE WHEN length(occurred_at)=13 AND occurred_at NOT GLOB '*[^0-9]*'
                     THEN CAST(occurred_at AS INTEGER)/1000
                     WHEN occurred_at GLOB '????-??-??*' THEN unixepoch(occurred_at) END)
               < unixepoch('now','-90 days')
      FROM orchestration_events WHERE sequence>?1 ORDER BY sequence LIMIT ?2";

const DELETE_EVENT: &str = "
    DELETE FROM orchestration_events AS e WHERE sequence=?1
       AND EXISTS (SELECT 1 FROM orchestration_events newer
           WHERE newer.aggregate_kind='thread' AND newer.stream_id=e.stream_id
             AND newer.stream_version>e.stream_version AND newer.sequence>e.sequence)
       AND NOT EXISTS (SELECT 1 FROM orchestration_command_receipts WHERE result_sequence=e.sequence)
       AND NOT EXISTS (SELECT 1 FROM orchestration_v2_effect_outbox WHERE command_id=e.command_id)";

const ITEMS: &str = "
    SELECT rowid, octet_length(payload_json), thread_id, turn_item_id, type
      FROM orchestration_v2_projection_turn_items
     WHERE rowid>?1 AND rowid<=?2 ORDER BY rowid LIMIT ?3";

const ELIGIBLE: &str = "
    SELECT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_turn_items i
        JOIN orchestration_v2_projection_runs r ON r.run_id=i.run_id AND r.thread_id=i.thread_id
        JOIN orchestration_v2_projection_threads t ON t.thread_id=i.thread_id
         WHERE i.turn_item_id=?1 AND i.thread_id=?2 AND i.rowid<=?3 AND i.type=?4
           AND i.type IN ('command_execution','dynamic_tool') AND i.status='completed'
           AND r.status='completed'
           AND (CASE WHEN length(i.updated_at)=13 AND i.updated_at NOT GLOB '*[^0-9]*'
                     THEN CAST(i.updated_at AS INTEGER)/1000
                     WHEN i.updated_at GLOB '????-??-??*' THEN unixepoch(i.updated_at) END)
               < unixepoch('now','-90 days')
           AND CASE WHEN json_valid(t.payload_json) THEN
               json_extract(t.payload_json,'$.forkedFrom') IS NULL ELSE 0 END
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runs
               WHERE thread_id=i.thread_id AND status IN
               ('queued','pending','preparing','starting','running','waiting','compacting','releasing','interrupting'))
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_run_attempts
               WHERE thread_id=i.thread_id AND status IN
               ('pending','preparing','starting','running','waiting','compacting','releasing','interrupting'))
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_provider_turns
               WHERE provider_turn_id=i.provider_turn_id AND status<>'completed')
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runtime_requests
               WHERE thread_id=i.thread_id AND status='pending')
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items
               INDEXED BY orchestration_v2_projection_turn_items_active_ordinal_idx
               WHERE thread_id=i.thread_id AND status IN ('pending','running','waiting'))
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_effect_outbox
               WHERE thread_id=i.thread_id AND status IN ('pending','running'))
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_context_transfers
               WHERE source_thread_id=i.thread_id)
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_threads INDEXED BY idx_v2_threads_fork_source
               WHERE CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.forkedFrom.threadId') IS NOT NULL ELSE 0 END
                 AND json_extract(payload_json,'$.forkedFrom.threadId')=?2)
    )";

#[derive(Default)]
pub(super) struct StepRetention {
    event: i64,
    item: i64,
}

impl StepRetention {
    pub(super) fn batch(&mut self, db: &mut Connection) -> Result<()> {
        let tx = db.transaction()?;
        let Some(indexed) = tx
            .query_row(
                "SELECT last_rowid FROM orchestration_v2_skill_usage_backfill WHERE source='turn_items'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(());
        };
        let event = prune_events(&tx, self.event, indexed)?;
        let item = slim_items(&tx, self.item, indexed)?;
        tx.commit()?;
        self.event = event;
        self.item = item;
        Ok(())
    }
}

fn prune_events(tx: &Transaction<'_>, after: i64, indexed: i64) -> Result<i64> {
    let mut scan = tx.prepare_cached(EVENTS)?;
    let mut rows = scan.query((after, PAGE))?;
    let mut remaining = BYTE_LIMIT;
    let mut next = 0;
    let mut remove = Vec::new();
    let mut eligible = tx.prepare_cached(ELIGIBLE)?;
    let mut fetch =
        tx.prepare_cached("SELECT payload_json FROM orchestration_events WHERE sequence=?1")?;
    for _ in 0..PAGE {
        let Some(row) = rows.next()? else {
            next = 0;
            break;
        };
        let size: usize = row.get(1)?;
        let candidate = row.get::<_, Option<bool>>(3)?.unwrap_or(false) && size <= BYTE_LIMIT;
        if candidate && size > remaining {
            break;
        }
        next = row.get(0)?;
        if !candidate {
            continue;
        }
        remaining -= size;
        let thread = row.get_ref(2)?.as_str()?;
        let payload: String = fetch.query_row([next], |r| r.get(0))?;
        let Ok(item) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        if let (Some(id), Some(kind)) = (item["id"].as_str(), item["type"].as_str())
            && eligible.query_row((id, thread, indexed, kind), |r| r.get::<_, bool>(0))?
        {
            remove.push(next);
        }
    }
    drop(rows);
    let mut deleted = None;
    let mut delete = tx.prepare_cached(DELETE_EVENT)?;
    for seq in remove {
        if delete.execute([seq])? == 1 {
            deleted = Some(seq);
        }
    }
    if let Some(seq) = deleted {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_metadata
             (projection_name,schema_version,last_sequence,updated_at)
             VALUES ('event-log-deleted-through',2,?1,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(projection_name) DO UPDATE SET
               last_sequence=max(last_sequence,excluded.last_sequence),updated_at=excluded.updated_at", [seq])?;
    }
    Ok(next)
}

fn slim_items(tx: &Transaction<'_>, after: i64, indexed: i64) -> Result<i64> {
    let mut scan = tx.prepare_cached(ITEMS)?;
    let mut rows = scan.query((after, indexed, PAGE))?;
    let mut remaining = BYTE_LIMIT;
    let mut next = 0;
    let mut eligible = tx.prepare_cached(ELIGIBLE)?;
    let mut selected = Vec::new();
    for _ in 0..PAGE {
        let Some(row) = rows.next()? else {
            next = 0;
            break;
        };
        let size: usize = row.get(1)?;
        if (OUTPUT_LIMIT..=BYTE_LIMIT).contains(&size)
            && eligible.query_row(
                (
                    row.get_ref(3)?.as_str()?,
                    row.get_ref(2)?.as_str()?,
                    indexed,
                    row.get_ref(4)?.as_str()?,
                ),
                |r| r.get::<_, bool>(0),
            )?
        {
            if size > remaining {
                break;
            }
            remaining -= size;
            selected.push(row.get::<_, i64>(0)?);
        }
        next = row.get(0)?;
    }
    drop(rows);
    let mut fetch = tx.prepare_cached(
        "SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE rowid=?1",
    )?;
    let mut update = tx.prepare_cached(
        "UPDATE orchestration_v2_projection_turn_items SET payload_json=?2 WHERE rowid=?1",
    )?;
    for id in selected {
        let payload: String = fetch.query_row([id], |r| r.get(0))?;
        let Ok(mut item) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        let Some(output) = item.get_mut("output") else {
            continue;
        };
        let mut changed = trim_text(output);
        if let Some(parts) = output.get_mut("content").and_then(Value::as_array_mut) {
            for part in parts {
                if part["type"] == "text"
                    && let Some(text) = part.get_mut("text")
                {
                    changed |= trim_text(text);
                }
            }
        }
        if changed {
            update.execute((id, item.to_string()))?;
        }
    }
    Ok(next)
}

// Keep both the invocation context and the result tail. Preserve structured
// fields, including served image blocks, and never synthesize outputOmitted.
fn trim_text(value: &mut Value) -> bool {
    let Value::String(text) = value else {
        return false;
    };
    if text.len() <= OUTPUT_LIMIT {
        return false;
    }
    let start = text.floor_char_boundary(8192);
    let end = text.ceil_char_boundary(text.len() - 8192);
    text.replace_range(start..end, "\n[…]\n");
    true
}
