//! Queue mutations preserve run identity, execution state and holds.
use std::collections::HashMap;

use coop_contracts::OrchestrationDomainEvent;
use serde_json::{Value, json};

use super::make_effect;
use super::{build_outcome, check_runtime_mode_ceiling, make_event};
use crate::OutboxEffectType;
use crate::{CommandEnvelope, DecisionOutcome, OrchestratorError, ThreadProjection};

#[path = "queue_commands/prepared.rs"]
mod prepared;
#[path = "queue_commands/start.rs"]
mod start;

pub(super) fn handles(ty: &str) -> bool {
    matches!(
        ty,
        "queued-run.edit"
            | "queued-run.reorder"
            | "queued-run.start"
            | "queue.resume"
            | "queued-message.promote-to-steer"
            | "prepared-run.release"
            | "prepared-run.retry"
            | "prepared-run.fail"
            | "prepared-run.progress"
    )
}

#[cfg(test)]
#[path = "queue_commands/tests.rs"]
mod tests;

fn invalid(reason: &str) -> OrchestratorError {
    OrchestratorError::InvalidState {
        message: reason.into(),
    }
}

fn event(
    cmd: &CommandEnvelope,
    index: usize,
    run: &Value,
    ty: &str,
    payload: Value,
) -> OrchestrationDomainEvent {
    let mut ev = make_event(cmd, index, ty, payload);
    ev.base.run_id = run["id"].as_str().map(str::to_owned);
    ev.base.node_id = run["rootNodeId"].as_str().map(str::to_owned);
    ev.base.provider_instance_id = run["providerInstanceId"].as_str().map(str::to_owned);
    ev
}

pub(super) fn decide(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<DecisionOutcome, OrchestratorError> {
    check_runtime_mode_ceiling(state, cmd)?;
    // Releasing also clears holds on sibling entries. Require persisted
    // read-only authority for every affected entry, never a command flag.
    let read_only_start = || {
        let mut queued = state.runs.iter().filter(|r| r["status"] == "queued").peekable();
        matches!(cmd.command.command_type.as_str(), "queue.resume" | "queued-run.start")
            && state.thread.runtime_mode == coop_primitives::RuntimeMode::ApprovalRequired
            && state.thread.interaction_mode == coop_primitives::InteractionMode::Plan
            && queued.peek().is_some()
            && queued.all(|r| r["presetReadOnly"] == true)
    };
    let protected_queue = state.runs.iter().any(|r| r["status"] == "queued" && r["presetReadOnly"] == true);
    if cmd.parent_read_only
        || (state.thread.is_read_only() && !read_only_start())
        || (protected_queue && !state.thread.is_read_only())
    {
        return Err(OrchestratorError::ReadOnlyThreadViolation {
            thread_id: cmd.thread_id.clone(),
            command_type: cmd.command.command_type.clone(),
        });
    }
    if state.thread.archived_at.is_some() {
        return Err(invalid("thread is archived"));
    }
    let ty = cmd.command.command_type.as_str();
    if ty.starts_with("prepared-run.") {
        return prepared::decide(state, cmd);
    }
    let messages: HashMap<_, _> = state
        .messages
        .iter()
        .filter_map(|m| Some((m["id"].as_str()?, m)))
        .collect();
    let mut queue = Vec::new();
    for run in state.runs.iter().filter(|r| r["status"] == "queued") {
        let message = run["userMessageId"]
            .as_str()
            .and_then(|id| messages.get(id).copied())
            .ok_or_else(|| invalid("missing queued message"))?;
        if run["threadId"] != cmd.thread_id
            || message["threadId"] != cmd.thread_id
            || !run["id"].is_string()
            || run["id"] != message["runId"]
            || message["role"] != "user"
            || message["nodeId"] != run["rootNodeId"]
            || run["rootNodeId"].is_null() != run["activeAttemptId"].is_null()
        {
            return Err(invalid("invalid queued run links"));
        }
        queue.push((run, message));
    }
    if matches!(
        ty,
        "queued-run.start" | "queue.resume" | "queued-message.promote-to-steer"
    ) {
        return start::decide(state, cmd, queue);
    }
    let id = cmd
        .command
        .fields
        .get("runId")
        .ok_or_else(|| invalid("missing run id"))?;
    let (run, message) = queue
        .iter()
        .copied()
        .find(|(r, _)| r["id"] == *id)
        .ok_or_else(|| invalid("run is not queued"))?;
    if message.get("delegatedCompletion").is_some() || message.get("notification").is_some() {
        return Err(invalid("automatic delivery cannot be changed"));
    }
    let events = if cmd.command.command_type == "queued-run.edit" {
        edit(state, cmd, run, message)?
    } else {
        reorder(cmd, queue)?
    };
    if events.is_empty() {
        return Err(invalid("queue is unchanged"));
    }
    Ok(build_outcome(state, cmd, events, vec![], vec![], vec![]))
}

fn edit(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
    run: &Value,
    message: &Value,
) -> Result<Vec<OrchestrationDomainEvent>, OrchestratorError> {
    let fields = &cmd.command.fields;
    let text = fields
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("missing edit text"))?;
    let whitespace = |c: char| c.is_whitespace() || c == '\u{feff}';
    let trimmed = text.trim_matches(whitespace);
    if trimmed.is_empty() {
        return Err(invalid("empty edit text"));
    }
    if message["context"].get("guest").is_some() {
        return Err(invalid("guest messages cannot be edited"));
    }
    let next_attachments = fields
        .get("attachments")
        .unwrap_or(&message["attachments"]);
    let next_context = fields.get("context").unwrap_or(&message["context"]);
    if next_context.get("guest").is_some() {
        return Err(invalid("guest messages cannot be edited"));
    }
    // This boundary lacks providers:manage and driver-specific goal capabilities.
    if next_attachments.as_array().is_none_or(Vec::is_empty)
        && (trimmed.eq_ignore_ascii_case("/logout")
            || trimmed.split(whitespace).next() == Some("/goal"))
    {
        return Err(invalid("provider command unavailable in queued edit"));
    }
    let mut items = state
        .turn_items
        .iter()
        .filter(|i| i["type"] == "user_message" && i["messageId"] == message["id"]);
    let item = items
        .next()
        .ok_or_else(|| invalid("missing queued turn item"))?;
    if items.next().is_some()
        || item["threadId"] != cmd.thread_id
        || item["runId"] != run["id"]
        || item["nodeId"] != run["rootNodeId"]
        || item["context"].get("guest").is_some()
        || item["attachments"] != message["attachments"]
        || item["context"] != message["context"]
    {
        return Err(invalid("inconsistent queued turn item"));
    }
    if message["text"] == text
        && item["text"] == text
        && &message["attachments"] == next_attachments
        && &message["context"] == next_context
    {
        return Err(invalid("queued text is unchanged"));
    }
    let update = |index, ty, record: &Value| {
        let mut payload = record.clone();
        payload["text"] = json!(text);
        if fields.contains_key("attachments") {
            payload["attachments"] = next_attachments.clone();
        }
        if fields.contains_key("context") {
            payload["context"] = next_context.clone();
        }
        payload["updatedAt"] = json!(cmd.occurred_at);
        event(cmd, index, run, ty, payload)
    };
    Ok(vec![
        update(0, "message.updated", message),
        update(1, "turn-item.updated", item),
    ])
}

fn reorder(
    cmd: &CommandEnvelope,
    mut queue: Vec<(&Value, &Value)>,
) -> Result<Vec<OrchestrationDomainEvent>, OrchestratorError> {
    let fields = &cmd.command.fields;
    let before = fields
        .get("beforeRunId")
        .ok_or_else(|| invalid("missing queue target"))?;
    queue.sort_by_key(|(run, message)| {
        let ordinal = run["ordinal"].as_i64().unwrap_or_default();
        (
            message.get("delegatedCompletion").is_none(),
            run["queuePosition"].as_i64().unwrap_or(ordinal),
            ordinal,
        )
    });
    let index = queue
        .iter()
        .position(|(r, _)| r["id"] == fields["runId"])
        .ok_or_else(|| invalid("run is not queued"))?;
    let moving = queue.remove(index);
    let target = if before.is_null() {
        queue.len()
    } else {
        queue
            .iter()
            .position(|(r, m)| {
                r["id"] == *before
                    && m.get("delegatedCompletion").is_none()
                    && m.get("notification").is_none()
            })
            .ok_or_else(|| invalid("invalid queue target"))?
    };
    queue.insert(target, moving);
    let mut events = Vec::new();
    for (index, (run, _)) in queue.into_iter().enumerate() {
        let position = index + 1;
        if run["queuePosition"] != position {
            let mut payload = run.clone();
            payload["queuePosition"] = json!(position);
            events.push(event(cmd, events.len(), run, "run.updated", payload));
        }
    }
    Ok(events)
}
