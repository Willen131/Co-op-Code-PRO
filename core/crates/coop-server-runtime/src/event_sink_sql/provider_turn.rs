//! A terminal status can arrive after the last usage frame. Keep both meters
//! on the same turn without restoring unrelated fields from its old snapshot.
use super::{json_opt_i64, json_opt_str, json_str};
use coop_contracts::OrchestrationDomainEvent;
use coop_orchestrator::projection::reducer::merge_meter;
use coop_sqlite::SqliteError;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value;

fn merge_usage(previous: &mut Value, next: &mut Value, compacted: bool) {
    if previous["model"].is_string()
        && next["model"].is_string()
        && previous["model"] != next["model"]
    {
        return;
    }
    for field in ["tokenUsage", "turnTokenUsage"] {
        let Some(old) = previous.get_mut(field).filter(|v| v.is_object()) else {
            continue;
        };
        if next[field].is_null() {
            if compacted && field == "tokenUsage" {
                continue;
            }
            next[field] = old.take();
            continue;
        }
        merge_meter(old, &mut next[field], compacted && field == "tokenUsage");
    }
}

// Merge before the append so replay, live subscribers and SQLite see the same reading.
pub(crate) fn merge_prior(
    tx: &Transaction<'_>,
    event: &mut OrchestrationDomainEvent,
    compacted: bool,
) -> Result<(), SqliteError> {
    let mut lookup = tx.prepare_cached(
        "SELECT payload_json FROM orchestration_v2_projection_provider_turns
         WHERE provider_turn_id=?1 AND thread_id=?2",
    )?;
    let previous = lookup
        .query_row(
            (json_str(&event.payload, "id"), &event.base.thread_id),
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(raw) = previous {
        let mut prior: Value =
            serde_json::from_str(&raw).map_err(|err| SqliteError::WriteRejected {
                reason: err.to_string(),
            })?;
        merge_usage(&mut prior, &mut event.payload, compacted);
    }
    Ok(())
}

pub(crate) fn project(
    tx: &Transaction<'_>,
    event: &OrchestrationDomainEvent,
    encoded: &str,
) -> Result<(), SqliteError> {
    let p = &event.payload;
    let changed = tx.prepare_cached(
        "INSERT INTO orchestration_v2_projection_provider_turns
            (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,started_at,completed_at,payload_json)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(provider_turn_id) DO UPDATE SET status=excluded.status,
            completed_at=excluded.completed_at,payload_json=excluded.payload_json
         WHERE thread_id=excluded.thread_id AND provider_thread_id=excluded.provider_thread_id
           AND node_id=excluded.node_id AND run_attempt_id IS excluded.run_attempt_id",
    )?.execute((
        json_str(p, "id"), &event.base.thread_id, json_str(p, "providerThreadId"),
        json_str(p, "nodeId"), json_opt_str(p, "runAttemptId"), json_opt_i64(p, "ordinal"),
        json_str(p, "status"), json_opt_str(p, "startedAt"), json_opt_str(p, "completedAt"),
        encoded,
    ))?;
    if changed != 1 {
        return Err(SqliteError::WriteRejected {
            reason: "provider turn owner changed".into(),
        });
    }
    Ok(())
}
