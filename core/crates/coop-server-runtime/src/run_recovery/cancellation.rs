//! Trusted cancellations bind the live run to its delegation edge inside the writer transaction.
use super::*;
use coop_context_diet::{THREAD_TAG_RELAY_NEEDED, THREAD_TAG_TOOL_BUDGET_WRAP};
use coop_contracts::InterruptSource;

pub(in crate::event_sink) fn validate_target(
    db: &Connection,
    thread: &str,
    fields: &Map<String, Value>,
) -> Result<(), SqliteError> {
    let Some(task) = fields.get("taskId") else {
        // A provider budget guard stops its own run; stop() checks the active id.
        return Ok(());
    };
    let linked: bool = db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_subagents s
            JOIN orchestration_v2_projection_threads p ON p.thread_id=s.thread_id
            JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id
            JOIN orchestration_v2_projection_runs r ON r.thread_id=c.thread_id
            WHERE s.subagent_id=?1 AND s.thread_id=?2 AND c.thread_id=?3 AND r.run_id=?4
              AND s.origin='app_owned' AND p.project_id=c.project_id AND c.thread_id<>p.thread_id
              AND p.deleted_at IS NULL AND c.deleted_at IS NULL
              AND p.archived_at IS NULL AND c.archived_at IS NULL
              AND json_extract(s.payload_json,'$.remoteChild') IS NULL
              AND json_extract(c.payload_json,'$.lineage.relationshipToParent')='subagent'
              AND json_extract(c.payload_json,'$.lineage.parentThreadId')=s.thread_id
              AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
              AND NOT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_runs other
                WHERE other.thread_id=c.thread_id
                  AND other.status NOT IN ('completed','failed','interrupted','cancelled','rolled_back')
                  AND json_extract(other.payload_json,'$.delegatedTaskId') IS NOT s.subagent_id))",
        (
            task.as_str(),
            fields.get("parentThreadId").and_then(Value::as_str),
            thread,
            fields.get("runId").and_then(Value::as_str),
        ),
        |row| row.get(0),
    )?;
    if !linked {
        return Err(reject("delegated run ownership changed"));
    }
    Ok(())
}

pub(in crate::event_sink) fn reason(fields: &Map<String, Value>) -> Option<String> {
    fields
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(2_000).collect())
}

pub(super) fn source(input: &CommitCommandInput, task_id: Option<&Value>) -> InterruptSource {
    // Only agent commands have passed validate_target. Never infer a parent from user input.
    match input.actor_kind.as_str() {
        "agent" if task_id.is_some() => InterruptSource::ParentCancel,
        "agent" => InterruptSource::BudgetGuard,
        "user" => InterruptSource::User,
        _ => InterruptSource::System,
    }
}

fn record_result(
    db: &Connection,
    input: &mut CommitCommandInput,
    run: &str,
    fields: &Map<String, Value>,
) -> Result<(), SqliteError> {
    let source = source(input, fields.get("taskId"));
    let reason = reason(fields);
    let event = input
        .events
        .iter_mut()
        .find(|e| e.event_type == "run.updated" && e.payload["id"] == run)
        .ok_or_else(|| reject("missing interrupted run"))?;
    if let Some(message) = &reason {
        event.payload["reason"] = json!(message);
    }
    let root = event.payload["rootNodeId"].clone();
    let provider = event.payload["providerThreadId"].clone();
    let message = reason.as_deref().unwrap_or_default();
    if let Some(existing) = input.events.iter_mut().find(|e| {
        e.event_type == "turn-item.updated"
            && e.base.run_id.as_deref() == Some(run)
            && e.payload["type"] == "run_interrupt_result"
    }) {
        let item = &mut existing.payload;
        item["interruptSource"] = json!(source);
        item["message"] = json!(message);
        item["status"] = json!("completed");
        return Ok(());
    }
    if source != InterruptSource::ParentCancel && reason.is_none() {
        return Ok(());
    }
    let ordinal: i64 = db.query_row(
        "SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items
         WHERE thread_id=?1",
        [&input.aggregate_id],
        |row| row.get(0),
    )?;
    let item = json!({
        "id":format!("interrupt:{}",input.command_id), "type":"run_interrupt_result",
        "interruptSource":source,
        "threadId":input.aggregate_id,"runId":run,"nodeId":root,
        "providerThreadId":provider,"providerTurnId":null,
        "nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"status":"completed",
        "title":null,"message":message,"startedAt":input.occurred_at,
        "completedAt":input.occurred_at,"updatedAt":input.occurred_at
    });
    emit(input, "turn-item.updated", run, item);
    Ok(())
}

pub(super) fn annotate(
    db: &Connection,
    input: &mut CommitCommandInput,
    run: &str,
    fields: &Map<String, Value>,
) -> Result<(), SqliteError> {
    record_result(db, input, run, fields)?;
    let Some(add) = fields.get("addTags").and_then(Value::as_array) else {
        return Ok(());
    };
    if add.is_empty() {
        return Ok(());
    }
    let raw: String = db.query_row(
        "SELECT coalesce(json_extract(payload_json,'$.tags'),'[]')
         FROM orchestration_v2_projection_threads WHERE thread_id=?1",
        [&input.aggregate_id],
        |row| row.get(0),
    )?;
    let mut tags: Vec<Value> = serde_json::from_str(&raw).map_err(reject)?;
    let before = tags.len();
    for tag in add {
        if matches!(
            tag.as_str(),
            Some(THREAD_TAG_RELAY_NEEDED | THREAD_TAG_TOOL_BUDGET_WRAP)
        ) && !tags.contains(tag)
        {
            tags.push(tag.clone());
        }
    }
    if before != tags.len() {
        let patch =
            json!({"threadId":input.aggregate_id, "tags":tags, "updatedAt":input.occurred_at});
        emit(input, "thread.tags-updated", "", patch);
    }
    Ok(())
}
