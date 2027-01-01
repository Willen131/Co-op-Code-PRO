//! Command handlers for runs, queues, runtime requests, subagents, checkpoints, and internal records
//! Zero I/O; read-only guards; mode-ceiling refusals not recorded as rejected receipts

use serde_json::{Map, Value, json};

use crate::decider::handlers::{
    build_outcome, check_runtime_mode_ceiling, make_effect, make_event,
};
use crate::decider::{CommandEnvelope, DecisionOutcome, FollowUpTrigger};
use crate::error::OrchestratorError;
use crate::outbox::OutboxEffectType;
use crate::projection::ThreadProjection;

#[path = "message.rs"]
pub(super) mod message;

#[cfg(test)]
#[path = "handlers_requests_queue_tests.rs"]
mod queue_tests;

fn cancellable_run<'a>(
    state: &'a ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<&'a Value, OrchestratorError> {
    check_runtime_mode_ceiling(state, cmd)?;
    let invalid = |reason: &str| OrchestratorError::InvalidState {
        message: reason.into(),
    };
    let fields = &cmd.command.fields;
    let run_id = fields
        .get("runId")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("missing queued run id"))?;
    let run = state
        .runs
        .iter()
        .find(|r| r["id"] == run_id && r["threadId"] == cmd.thread_id)
        .ok_or_else(|| invalid("run not queued"))?;
    // A verified parent can stop its delegated work even on a read-only child.
    let lineage = &state.thread.lineage;
    let delegated = lineage.relationship_to_parent.as_deref() == Some("subagent")
        && lineage.parent_thread_id.as_deref().is_some_and(|parent| {
            fields.get("parentThreadId").and_then(Value::as_str) == Some(parent)
        })
        && run["delegatedTaskId"]
            .as_str()
            .is_some_and(|id| fields.get("taskId").and_then(Value::as_str) == Some(id));
    if cmd.parent_read_only || (state.thread.is_read_only() && !delegated) {
        return Err(OrchestratorError::ReadOnlyThreadViolation {
            thread_id: cmd.thread_id.clone(),
            command_type: cmd.command.command_type.clone(),
        });
    }
    if state.thread.archived_at.is_some() {
        return Err(invalid("thread is archived"));
    }
    if run["status"] != "queued"
        || !run["activeAttemptId"].is_null()
        || !run["rootNodeId"].is_null()
    {
        return Err(invalid("not a cancellable queued run"));
    }
    let message = run["userMessageId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .and_then(|id| state.messages.iter().find(|m| m["id"] == id))
        .ok_or_else(|| invalid("missing queued message"))?;
    if message["threadId"] != cmd.thread_id
        || message["runId"] != run_id
        || message["role"] != "user"
        || !message["nodeId"].is_null()
    {
        return Err(invalid("invalid queued run links"));
    }
    if message.get("delegatedCompletion").is_some() || message.get("notification").is_some() {
        return Err(invalid("automatic delivery cannot be changed"));
    }
    Ok(run)
}

pub(crate) fn decide_runs_and_queue(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<Option<DecisionOutcome>, OrchestratorError> {
    let f = &cmd.command.fields;
    let ty = cmd.command.command_type.as_str();
    let out = match ty {
        "message.dispatch" => {
            check_runtime_mode_ceiling(state, cmd)?;
            message::dispatch(state, cmd)
        }
        "notification.delivery.accept" => build_outcome(
            state, cmd, vec![make_event(cmd, 0, "message.updated", Value::Object(f.clone()))],
            Vec::new(), Vec::new(), vec![FollowUpTrigger::OfferDelegatedCompletionDeliveries],
        ),
        "queued-run.cancel" => {
            let mut run = cancellable_run(state, cmd)?.clone();
            run["status"] = json!("cancelled");
            run["completedAt"] = json!(cmd.occurred_at);
            run["queuePosition"] = Value::Null;
            let mut event = make_event(cmd, 0, "run.updated", run);
            event.base.provider_instance_id = event.payload["providerInstanceId"]
                .as_str()
                .map(str::to_owned);
            build_outcome(state, cmd, vec![event], Vec::new(), Vec::new(), Vec::new())
        }
        "run.interrupt" => build_outcome(
            state, cmd,
            vec![make_event(cmd, 0, "turn-item.updated", json!({ "id": format!("irq:{}", cmd.command_id), "type": "run_interrupt_request", "runId": f.get("runId").cloned().unwrap_or(Value::Null), "status": "pending" }))],
            vec![make_effect(cmd, 0, OutboxEffectType::ProviderTurnInterrupt, Value::Object(f.clone()))],
            Vec::new(), Vec::new(),
        ),
        _ => return Ok(None),
    };
    Ok(Some(out))
}

fn find_runtime_request<'a>(state: &'a ThreadProjection, fields: &Map<String, Value>) -> Option<&'a Value> {
    let req_id = fields.get("requestId").or_else(|| fields.get("id")).and_then(Value::as_str)?;
    state
        .runtime_requests
        .iter()
        .find(|r| r.get("id").and_then(Value::as_str) == Some(req_id))
}

pub(crate) fn decide_requests_subagents_and_internal(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<Option<DecisionOutcome>, OrchestratorError> {
    let f = &cmd.command.fields;
    let ty = cmd.command.command_type.as_str();
    let out = match ty {
        "runtime-request.respond" => {
            if let Some(req) = find_runtime_request(state, f)
                && req.get("status").and_then(Value::as_str) == Some("resolved")
            {
                return Ok(Some(build_outcome(state, cmd, Vec::new(), Vec::new(), Vec::new(), Vec::new())));
            }
            let mut payload = f.clone();
            payload.insert(String::from("status"), json!("resolved"));
            build_outcome(
                state, cmd, vec![make_event(cmd, 0, "runtime-request.updated", Value::Object(payload))],
                vec![make_effect(cmd, 0, OutboxEffectType::RuntimeRequestRespond, Value::Object(f.clone()))],
                Vec::new(), Vec::new(),
            )
        }
        "runtime-request.parent-respond" => {
            if state.thread.is_read_only() || cmd.parent_read_only {
                return Err(OrchestratorError::ReadOnlyThreadViolation {
                    thread_id: cmd.thread_id.clone(),
                    command_type: ty.to_owned(),
                });
            }
            let mut payload = f.clone();
            payload.insert(String::from("status"), json!("resolved"));
            build_outcome(
                state, cmd, vec![make_event(cmd, 0, "runtime-request.updated", Value::Object(payload))],
                vec![make_effect(cmd, 0, OutboxEffectType::RuntimeRequestRespond, Value::Object(f.clone()))],
                Vec::new(), Vec::new(),
            )
        }
        "runtime-request.parent-review.set" | "runtime-request.parent-review.takeover" => {
            if let Some(req) = find_runtime_request(state, f)
                && req.get("status").and_then(Value::as_str) == Some("resolved")
            {
                return Ok(Some(build_outcome(state, cmd, Vec::new(), Vec::new(), Vec::new(), Vec::new())));
            }
            build_outcome(state, cmd, vec![make_event(cmd, 0, "runtime-request.updated", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        "runtime-request.delivery.fail" | "thread.user-input.dismiss" => {
            build_outcome(state, cmd, vec![make_event(cmd, 0, "runtime-request.updated", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        "subagent.stop" => {
            let sub_id = f.get("subagentId").or_else(|| f.get("id")).and_then(Value::as_str);
            let active = sub_id.and_then(|sid| {
                state.subagents.iter().find(|s| {
                    s.get("id").and_then(Value::as_str) == Some(sid)
                        && matches!(s.get("status").and_then(Value::as_str), Some("pending" | "running" | "waiting"))
                })
            });
            if active.is_none() {
                return Ok(Some(build_outcome(state, cmd, Vec::new(), Vec::new(), Vec::new(), Vec::new())));
            }
            build_outcome(
                state, cmd, vec![make_event(cmd, 0, "subagent.updated", Value::Object(f.clone()))],
                vec![make_effect(cmd, 0, OutboxEffectType::DelegatedTasksStop, Value::Object(f.clone()))],
                Vec::new(), Vec::new(),
            )
        }
        "checkpoint.rollback" => build_outcome(
            state, cmd, vec![make_event(cmd, 0, "checkpoint.rollback-requested", Value::Object(f.clone()))],
            vec![make_effect(cmd, 0, OutboxEffectType::ProviderThreadRollback, Value::Object(f.clone()))],
            Vec::new(), Vec::new(),
        ),
        "checkpoint.rollback.fail" => build_outcome(state, cmd, vec![make_event(cmd, 0, "checkpoint.rollback-requested", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "delegated_task.request" | "delegated_task.remote.request" | "delegated_task.remote.stop"
        | "delegated_task.completion-delivery.dispose" => {
            build_outcome(state, cmd, vec![make_event(cmd, 0, "subagent.updated", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        "delegated_task.wake-policy" | "delegated_task.remote.complete" => build_outcome(
            state, cmd, vec![make_event(cmd, 0, "subagent.updated", Value::Object(f.clone()))],
            Vec::new(), Vec::new(), vec![FollowUpTrigger::OfferDelegatedCompletionDeliveries],
        ),
        "delegated_task.completion-delivery.acknowledge" => {
            let events = if f.get("unobserved").and_then(Value::as_bool) == Some(true) {
                Vec::new()
            } else {
                vec![make_event(cmd, 0, "subagent.updated", Value::Object(f.clone()))]
            };
            build_outcome(state, cmd, events, Vec::new(), Vec::new(), vec![FollowUpTrigger::OfferDelegatedCompletionDeliveries])
        }
        "thread.background-work.settle" => {
            let events = if state.active_run().is_none() {
                Vec::new()
            } else {
                vec![make_event(cmd, 0, "run.background-work-cancelled", Value::Object(f.clone()))]
            };
            build_outcome(state, cmd, events, Vec::new(), Vec::new(), Vec::new())
        }
        "thread.interrupt.unresponsive" => {
            let pending = state.turn_items.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("run_interrupt_request")
                    && item.get("status").and_then(Value::as_str) == Some("pending")
            });
            let events = if pending { vec![make_event(cmd, 0, "turn-item.updated", Value::Object(f.clone()))] } else { Vec::new() };
            build_outcome(state, cmd, events, Vec::new(), Vec::new(), Vec::new())
        }
        "secret_request.record" | "expert_delegation.record" | "link_request.record" => {
            build_outcome(state, cmd, vec![make_event(cmd, 0, "turn-item.updated", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}
