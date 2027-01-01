//! Request ownership is evaluated in the same writer transaction as the run transition.
use super::{CommitCommandInput, command::reject, delegation::request_node};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_sqlite::SqliteError;
use rusqlite::Connection;
use serde_json::{Value, json};

const TERMINAL: &str = "('completed','interrupted','failed','cancelled','rolled_back')";
const EPHEMERAL: &str =
    "json_extract(q.payload_json,'$.responseCapability.type') IN ('live','local_approval')";
const OWNERS: &str = "FROM orchestration_v2_projection_runtime_requests q
    LEFT JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
    LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=q.thread_id AND r.run_id=n.run_id";

// A Direct approval can legitimately have no run. A non-null reference to a
// missing run, on the other hand, can never receive a live reply.
fn orphan_filter() -> String {
    format!(
        "{EPHEMERAL} AND (r.status IN {TERMINAL}
        OR (r.run_id IS NULL AND NOT EXISTS (
            SELECT 1 FROM orchestration_v2_projection_threads t
            WHERE t.thread_id=q.thread_id AND t.deleted_at IS NULL AND t.archived_at IS NULL
              AND n.run_id IS NULL AND n.node_id GLOB 'direct-node:?*'
              AND n.status IN ('preparing','starting','running','waiting','compacting')
              AND json_extract(t.payload_json,'$.modelSelection.model')='gemini-direct')))"
    )
}

pub(in crate::event_sink) fn orphan_threads(local: bool) -> String {
    let scope = if local {
        "q.thread_id=?1"
    } else {
        "q.thread_id>=''"
    };
    format!(
        "SELECT DISTINCT q.thread_id {OWNERS} WHERE q.status='pending' AND {scope} AND {}",
        orphan_filter()
    )
}

fn emit(
    input: &mut CommitCommandInput,
    tid: &str,
    run: Option<&str>,
    node: &str,
    kind: &str,
    payload: Value,
) {
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:expire:{}", input.command_id, input.events.len()),
            thread_id: tid.into(),
            run_id: run.map(str::to_owned),
            node_id: Some(node.into()),
            driver: payload["driver"].as_str().map(str::to_owned),
            provider_instance_id: payload["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: input.occurred_at.clone(),
        },
        event_type: kind.into(),
        payload,
    });
}

fn expire(
    db: &Connection,
    input: &mut CommitCommandInput,
    tid: &str,
    filter: &str,
    run: Option<&str>,
) -> Result<(), SqliteError> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT q.runtime_request_id,q.node_id,n.run_id,q.payload_json,n.payload_json
         {OWNERS} WHERE q.thread_id=?1 AND q.status='pending' AND ({filter})"
    ))?;
    let mut rows = if let Some(run) = run {
        stmt.query((tid, run))?
    } else {
        stmt.query([tid])?
    };
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let node: String = row.get(1)?;
        let rid: Option<String> = row.get(2)?;
        if input.events.iter().any(|e| {
            e.event_type == "runtime-request.updated"
                && e.base.thread_id == tid
                && e.payload["id"] == id
                && e.payload["status"] != "pending"
        }) {
            continue;
        }
        let mut req: Value = serde_json::from_str(&row.get::<_, String>(3)?).map_err(reject)?;
        req["status"] = json!("expired");
        req["resolvedAt"] = json!(input.occurred_at);
        emit(
            input,
            tid,
            rid.as_deref(),
            &node,
            "runtime-request.updated",
            req,
        );
        if let Some(raw) = row.get::<_, Option<String>>(4)? {
            let mut p: Value = serde_json::from_str(&raw).map_err(reject)?;
            if request_node(&p, &id) {
                p["status"] = json!("cancelled");
                p["completedAt"] = json!(input.occurred_at);
                emit(input, tid, rid.as_deref(), &node, "node.updated", p);
            }
        }
        let mut items = db.prepare_cached(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
            WHERE thread_id=?1 AND node_id=?2 AND type IN ('approval_request','user_input_request')
            AND json_extract(payload_json,'$.requestId')=?3",
        )?;
        for item in items.query_map((tid, &node, &id), |r| r.get::<_, String>(0))? {
            let mut p: Value = serde_json::from_str(&item?).map_err(reject)?;
            p["status"] = json!("cancelled");
            p["updatedAt"] = json!(input.occurred_at);
            p["completedAt"] = json!(input.occurred_at);
            emit(input, tid, rid.as_deref(), &node, "turn-item.updated", p);
        }
    }
    Ok(())
}

pub(in crate::event_sink) fn orphans(
    db: &Connection,
    input: &mut CommitCommandInput,
) -> Result<(), SqliteError> {
    expire(
        db,
        input,
        &input.aggregate_id.clone(),
        &orphan_filter(),
        None,
    )
}

// A final provider batch may introduce a request that the projection query
// cannot yet see. Close its own card before any event in that batch is published.
fn close_staged(input: &mut CommitCommandInput, tid: &str, rid: &str, rollback: bool) {
    for index in 0..input.events.len() {
        let event = &input.events[index];
        if event.event_type != "runtime-request.updated"
            || event.base.thread_id != tid
            || event.base.run_id.as_deref() != Some(rid)
            || event.payload["status"] != "pending"
            || !(rollback
                || matches!(
                    event.payload["responseCapability"]["type"].as_str(),
                    Some("live" | "local_approval")
                ))
        {
            continue;
        }
        let (Some(id), Some(node)) = (
            event.payload["id"].as_str(),
            event.payload["nodeId"].as_str(),
        ) else {
            continue;
        };
        if input.events[index + 1..].iter().any(|e| {
            e.event_type == "runtime-request.updated"
                && e.base.thread_id == tid
                && e.payload["id"] == id
        }) {
            continue;
        }
        let (id, node) = (id.to_owned(), node.to_owned());
        input.events[index].payload["status"] = json!("expired");
        input.events[index].payload["resolvedAt"] = json!(input.occurred_at);
        for card in input
            .events
            .iter_mut()
            .filter(|e| e.base.thread_id == tid && e.base.run_id.as_deref() == Some(rid))
        {
            let p = &mut card.payload;
            match card.event_type.as_str() {
                "node.updated" if p["id"] == node && request_node(p, &id) => {}
                "turn-item.updated"
                    if p["nodeId"] == node
                        && p["requestId"] == id
                        && matches!(
                            p["type"].as_str(),
                            Some("approval_request" | "user_input_request")
                        ) =>
                {
                    p["updatedAt"] = json!(input.occurred_at);
                }
                _ => continue,
            }
            p["status"] = json!("cancelled");
            p["completedAt"] = json!(input.occurred_at);
        }
    }
}

pub(super) fn settle(db: &Connection, input: &mut CommitCommandInput) -> Result<(), SqliteError> {
    if input.command_type == "message.dispatch"
        && input.events.iter().any(|e| {
            e.event_type == "message.updated"
                && e.base.thread_id == input.aggregate_id
                && e.payload["role"] == "user"
                && e.payload["createdBy"] == "user"
                && e.payload["id"]
                    .as_str()
                    .is_some_and(|id| !id.starts_with("async-answer:"))
        })
    {
        let filter = format!(
            "r.status IN {TERMINAL} AND q.kind='user_input'
            AND json_extract(q.payload_json,'$.responseCapability.type')='message'"
        );
        expire(db, input, &input.aggregate_id.clone(), &filter, None)?;
    }
    for i in 0..input.events.len() {
        let event = &input.events[i];
        if event.event_type != "run.updated" {
            continue;
        }
        let filter = match event.payload["status"].as_str() {
            Some("rolled_back") => "n.run_id=?2".to_owned(),
            Some("completed" | "failed" | "cancelled" | "interrupted") => {
                format!("n.run_id=?2 AND {EPHEMERAL}")
            }
            _ => continue,
        };
        let Some(run) = event.payload["id"].as_str().map(str::to_owned) else {
            continue;
        };
        let tid = event.base.thread_id.clone();
        let rollback = event.payload["status"] == "rolled_back";
        expire(db, input, &tid, &filter, Some(&run))?;
        close_staged(input, &tid, &run, rollback);
    }
    Ok(())
}
