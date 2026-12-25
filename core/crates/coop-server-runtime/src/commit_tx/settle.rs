//! Recheck queue ownership and dispose automatic wakeups in the settlement transaction.
use crate::event_sink::{
    CommitCommandInput,
    command::{decide, reject},
};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{CommandEnvelope, ThreadProjection};
use coop_sqlite::SqliteError;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};
use std::collections::HashSet;

#[cfg(test)]
#[path = "settle/tests.rs"]
mod tests;

fn parse(raw: &str) -> Result<Value, SqliteError> {
    serde_json::from_str(raw).map_err(reject)
}

fn emit(input: &mut CommitCommandInput, kind: &str, p: Value, run: &Value, node: &Value) {
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:settle:{}", input.command_id, input.events.len()),
            thread_id: input.aggregate_id.clone(),
            run_id: run.as_str().map(str::to_owned),
            node_id: node.as_str().map(str::to_owned),
            driver: p["driver"].as_str().map(str::to_owned),
            provider_instance_id: p["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: input.occurred_at.clone(),
        },
        event_type: kind.into(),
        payload: p,
    });
}

fn dispose_cohort(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    parent: &str,
) -> Result<(), SqliteError> {
    let raw:Option<String>=tx.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
        (&input.aggregate_id,parent),|r|r.get(0)).optional()?;
    let Some(raw) = raw else { return Ok(()) };
    let mut run = parse(&raw)?;
    if run["id"] != parent || run["status"] == "queued" {
        return Err(reject("invalid completion parent"));
    }
    let mut tasks = tx.prepare(
        "SELECT subagent_id,payload_json FROM orchestration_v2_projection_subagents
         WHERE thread_id=?1 AND run_id=?2 AND origin='app_owned' ORDER BY subagent_id",
    )?;
    let mut rows = tasks.query((&input.aggregate_id, parent))?;
    let mut row = rows.next()?;
    if run["delegatedCompletion"].is_null() && row.is_none() {
        return Ok(());
    }
    let next = run["delegatedCompletion"]["nextGeneration"]
        .as_u64()
        .unwrap_or(1);
    run["delegatedCompletion"] =
        json!({"disposition":"disposed","nextGeneration":next,"delivery":null});
    let root = run["rootNodeId"].clone();
    let run_id = json!(parent);
    emit(input, "run.updated", run, &run_id, &root);
    while let Some(task_row) = row {
        let id: String = task_row.get(0)?;
        let mut task = parse(&task_row.get::<_, String>(1)?)?;
        if task["id"] != id || task["runId"] != parent || task["origin"] != "app_owned" {
            return Err(reject("inconsistent delegated completion"));
        }
        if !matches!(
            task["completionDelivery"]["state"].as_str(),
            Some("acknowledged" | "delivered" | "disposed")
        ) {
            task["completionDelivery"] = json!({"state":"disposed","observedByRunId":null});
            task["updatedAt"] = json!(input.occurred_at);
            emit(input, "subagent.updated", task, &run_id, &json!(id));
        }
        row = rows.next()?;
    }
    Ok(())
}

fn cancel_queue(tx: &Transaction<'_>, input: &mut CommitCommandInput) -> Result<(), SqliteError> {
    let mut stmt = tx.prepare(
        "SELECT r.run_id,r.payload_json,m.payload_json,n.payload_json,a.payload_json
         FROM orchestration_v2_projection_runs r
         LEFT JOIN orchestration_v2_projection_messages m ON m.thread_id=r.thread_id
           AND m.message_id=json_extract(r.payload_json,'$.userMessageId') AND m.role='user'
         LEFT JOIN orchestration_v2_projection_nodes n ON n.thread_id=r.thread_id
           AND n.run_id=r.run_id AND n.node_id=json_extract(r.payload_json,'$.rootNodeId')
         LEFT JOIN orchestration_v2_projection_run_attempts a ON a.thread_id=r.thread_id
           AND a.run_id=r.run_id AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
         WHERE r.thread_id=?1 AND r.status='queued' ORDER BY r.ordinal",
    )?;
    let mut rows = stmt.query([&input.aggregate_id])?;
    let mut disposed = HashSet::new();
    while let Some(row) = rows.next()? {
        let mut run = parse(&row.get::<_, String>(1)?)?;
        let raw = row
            .get::<_, Option<String>>(2)?
            .ok_or_else(|| reject("missing queued message"))?;
        let message = parse(&raw)?;
        if run["status"] != "queued"
            || run["id"] != row.get::<_, String>(0)?
            || message["id"] != run["userMessageId"]
            || message["role"] != "user"
        {
            return Err(reject("invalid queue projection"));
        }
        if message["createdBy"].as_str().is_none_or(|v| v == "user")
            && ["scheduledTaskId", "notification", "delegatedCompletion"]
                .iter()
                .all(|k| message[k].is_null())
        {
            return Err(reject(
                "send or remove queued user messages before settling",
            ));
        }
        if let Some(parent) = message["delegatedCompletion"]["parentRunId"].as_str()
            && disposed.insert(parent.to_owned())
        {
            dispose_cohort(tx, input, parent)?;
        }
        let id = run["id"].clone();
        let root = run["rootNodeId"].clone();
        let attempt = run["activeAttemptId"].clone();
        let now = json!(input.occurred_at);
        run["status"] = json!("cancelled");
        run["completedAt"] = now.clone();
        run["queuePosition"] = Value::Null;
        emit(input, "run.updated", run, &id, &root);
        if let Some(raw) = row.get::<_, Option<String>>(3)? {
            let mut node = parse(&raw)?;
            if node["id"] != root {
                return Err(reject("invalid queued root node"));
            }
            if let Some(raw) = row.get::<_, Option<String>>(4)? {
                let mut p = parse(&raw)?;
                if p["id"] != attempt {
                    return Err(reject("invalid queued attempt"));
                }
                p["status"] = json!("cancelled");
                p["completedAt"] = now.clone();
                emit(input, "run-attempt.updated", p, &id, &root);
            }
            node["status"] = json!("cancelled");
            node["completedAt"] = now;
            emit(input, "node.updated", node, &id, &root);
        }
    }
    Ok(())
}

fn close_links(tx: &Transaction<'_>, input: &mut CommitCommandInput) -> Result<(), SqliteError> {
    let mut stmt = tx.prepare(
        "SELECT turn_item_id,payload_json FROM orchestration_v2_projection_turn_items
         WHERE thread_id=?1 AND type='link_request' AND status='waiting'
         AND json_extract(payload_json,'$.linkStatus')='pending' ORDER BY ordinal",
    )?;
    let mut rows = stmt.query([&input.aggregate_id])?;
    while let Some(row) = rows.next()? {
        let mut item = parse(&row.get::<_, String>(1)?)?;
        if item["id"] != row.get::<_, String>(0)? {
            return Err(reject("invalid link request"));
        }
        item["status"] = json!("cancelled");
        item["linkStatus"] = json!("cancelled");
        item["completedAt"] = json!(input.occurred_at);
        item["updatedAt"] = json!(input.occurred_at);
        let run = item["runId"].clone();
        let node = item["nodeId"].clone();
        emit(input, "turn-item.updated", item, &run, &node);
    }
    Ok(())
}

pub(in crate::event_sink) fn apply(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: CommandEnvelope,
    state: &ThreadProjection,
    thread: &Value,
) -> Result<(), SqliteError> {
    decide(input, cmd.clone(), state, thread)?;
    let settlement = std::mem::take(&mut input.events);
    let mut stmt = tx.prepare(
        "SELECT runtime_request_id,kind,json_extract(payload_json,'$.responseCapability.type')
         FROM orchestration_v2_projection_runtime_requests
         WHERE thread_id=?1 AND status='pending' ORDER BY runtime_request_id",
    )?;
    let mut rows = stmt.query([&cmd.thread_id])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? != "user_input"
            || row.get::<_, Option<String>>(2)?.as_deref() != Some("message")
        {
            return Err(reject(
                "answer pending approvals and questions before settling",
            ));
        }
        let mut dismiss = cmd.clone();
        dismiss.command.command_type = "thread.user-input.dismiss".into();
        dismiss.command.fields.clear();
        dismiss
            .command
            .fields
            .insert("requestId".into(), json!(row.get::<_, String>(0)?));
        super::delegation::apply(tx, input, &dismiss, state, thread)?;
    }
    cancel_queue(tx, input)?;
    input.events.extend(settlement);
    close_links(tx, input)?;
    super::branch::detach(tx, input, None, None, Some("Thread settled."))
}
