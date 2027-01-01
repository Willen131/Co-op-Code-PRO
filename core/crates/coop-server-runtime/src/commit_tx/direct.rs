//! Serialize direct-worker activity with ordinary desktop messages and approval decisions.
use super::CommitCommandInput;
use coop_contracts::OrchestrationDomainEvent;
use coop_sqlite::SqliteError;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

pub(crate) fn prepare(db: &Connection, input: &mut CommitCommandInput) -> Result<(), SqliteError> {
    let tid = &input.aggregate_id;
    if !input
        .events
        .iter()
        .any(|ev| ev.event_type == "thread.created")
    {
        let run = input
            .events
            .first()
            .and_then(|ev| ev.base.run_id.as_deref());
        let live: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
             WHERE thread_id=?1 AND run_id=?2 AND status='running')",
            (tid, run),
            |r| r.get(0),
        )?;
        if !live {
            return Err(SqliteError::WriteRejected {
                reason: "Direct session has ended".into(),
            });
        }
    }
    let mut ordinal: i64 = db.query_row(
        "SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",
        [tid], |r| r.get(0),
    )?;
    for ev in &mut input.events {
        if ev.event_type != "turn-item.updated" {
            continue;
        }
        let existing: Option<i64> = db.query_row(
            "SELECT ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND turn_item_id=?2",
            (tid, ev.payload["id"].as_str()), |r| r.get(0),
        ).optional()?;
        ev.payload["ordinal"] = json!(existing.unwrap_or_else(|| {
            let next = ordinal;
            ordinal += 1;
            next
        }));
    }
    let Some(terminal) = input.events.iter().find(|ev| {
        ev.event_type == "run.updated"
            && matches!(ev.payload["status"].as_str(), Some("completed" | "failed"))
    }) else {
        return Ok(());
    };
    let mut base = terminal.base.clone();
    let status = terminal.payload["status"]
        .as_str()
        .unwrap_or("failed")
        .to_string();
    let mut stmt=db.prepare(
        "SELECT q.payload_json,i.payload_json FROM orchestration_v2_projection_runtime_requests q
         JOIN orchestration_v2_projection_turn_items i ON i.thread_id=q.thread_id AND i.node_id=q.node_id
         AND i.type='approval_request' AND json_extract(i.payload_json,'$.requestId')=q.runtime_request_id
         WHERE q.thread_id=?1 AND q.node_id=?2 AND q.status='pending'")?;
    let mut rows = stmt.query((tid, base.node_id.as_deref()))?;
    while let Some(row) = rows.next()? {
        let decode = |index: usize| -> Result<Value, SqliteError> {
            let raw: String = row.get(index)?;
            serde_json::from_str(&raw).map_err(|e| SqliteError::WriteRejected {
                reason: e.to_string(),
            })
        };
        let mut req = decode(0)?;
        let mut card = decode(1)?;
        req["status"] = json!("expired");
        req["resolvedAt"] = json!(input.occurred_at);
        card["status"] = json!("cancelled");
        card["updatedAt"] = json!(input.occurred_at);
        card["completedAt"] = json!(input.occurred_at);
        for (ty, payload) in [
            ("runtime-request.updated", req),
            ("turn-item.updated", card),
        ] {
            base.id = format!("{}:{}", input.command_id, input.events.len());
            input.events.push(OrchestrationDomainEvent {
                base: base.clone(),
                event_type: ty.into(),
                payload,
            });
        }
    }
    if let Some(run) = base.run_id {
        super::super::recovery::settle_direct_plan(db, input, &run, &status)?;
    }
    Ok(())
}
