//! Pure event-to-projection reducer with sticky field merges and timestamp preservation
//! Zero I/O; schema_version=2; preserves recorded run/subagent/request/turn fields and non-bump timestamps

use std::collections::HashMap;

use coop_contracts::OrchestrationDomainEvent;
use coop_primitives::{EventSequence, InteractionMode, RuntimeMode};
use serde_json::{Map, Value};

use crate::error::OrchestratorError;
use crate::projection::types::{SCHEMA_VERSION, ThreadProjection};

mod metering;
pub(crate) use metering::timing_ms;
pub use metering::{merge_context_meter, merge_meter, preserve_token_usage};
use metering::{merge_provider_thread, merge_provider_turn};

#[cfg(test)]
#[path = "reducer/tests.rs"]
mod tests;

/// Preserves existing `delegatedCompletion` and `restartCancelledBackgroundWork`
/// when an incoming `run.created` / `run.updated` payload omits them.
pub fn preserve_run_recorded_fields(existing: Option<&Value>, incoming: &Value) -> Value {
    let Some(existing_obj) = existing.and_then(Value::as_object) else {
        return incoming.clone();
    };
    let Some(mut merged) = incoming.as_object().cloned() else {
        return incoming.clone();
    };
    for key in ["delegatedCompletion", "restartCancelledBackgroundWork"] {
        let missing_or_null = merged.get(key).is_none_or(Value::is_null);
        if missing_or_null
            && let Some(prev) = existing_obj.get(key)
            && !prev.is_null()
        {
            merged.insert(key.to_owned(), prev.clone());
        }
    }
    Value::Object(merged)
}

/// Preserves existing `completionDelivery` when incoming `subagent.updated` omits it.
pub fn preserve_completion_delivery(existing: Option<&Value>, incoming: &Value) -> Value {
    let Some(existing_obj) = existing.and_then(Value::as_object) else {
        return incoming.clone();
    };
    let Some(mut merged) = incoming.as_object().cloned() else {
        return incoming.clone();
    };
    if merged.get("completionDelivery").is_none_or(Value::is_null)
        && let Some(prev) = existing_obj.get("completionDelivery")
        && !prev.is_null()
    {
        merged.insert(String::from("completionDelivery"), prev.clone());
    }
    Value::Object(merged)
}

/// Once `current.status == "resolved"`, a second `"resolved"` update is ignored (first resolution wins).
pub fn preserve_first_resolution(existing: Option<&Value>, incoming: &Value) -> Value {
    let Some(curr) = existing else {
        return incoming.clone();
    };
    let curr_resolved = curr.get("status").and_then(Value::as_str) == Some("resolved");
    let next_resolved = incoming.get("status").and_then(Value::as_str) == Some("resolved");
    if curr_resolved && next_resolved {
        return curr.clone();
    }
    incoming.clone()
}

/// Checks whether a `provider-thread.updated` payload is a queued placeholder that must
/// not overwrite `thread.activeProviderThreadId`.
pub fn is_queued_provider_thread_placeholder(payload: &Value) -> bool {
    let Some(obj) = payload.as_object() else {
        return false;
    };
    if obj.get("queuedPlaceholder").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let status = obj.get("status").and_then(Value::as_str);
    let native_id = obj.get("nativeThreadId").and_then(Value::as_str);
    status == Some("queued") && native_id.is_none_or(|s| s.trim().is_empty())
}

/// Preserves original `runId` per `taskId` across full-roster `pendingBackgroundTasks` re-emissions.
pub fn attribute_pending_background_tasks(existing: Option<&Value>, incoming: &Value) -> Value {
    let Some(mut incoming_obj) = incoming.as_object().cloned() else {
        return incoming.clone();
    };
    let mut prior_run_by_task: HashMap<String, Value> = HashMap::new();
    if let Some(prev_tasks) = existing
        .and_then(|v| v.get("pendingBackgroundTasks"))
        .and_then(Value::as_array)
    {
        for task in prev_tasks {
            if let (Some(tid), Some(rid)) = (
                task.get("taskId").and_then(Value::as_str),
                task.get("runId").filter(|v| !v.is_null()),
            ) {
                prior_run_by_task.insert(tid.to_owned(), rid.clone());
            }
        }
    }
    if let Some(Value::Array(tasks)) = incoming_obj.get_mut("pendingBackgroundTasks") {
        for task in tasks.iter_mut() {
            if let Some(obj) = task.as_object_mut()
                && let Some(tid) = obj.get("taskId").and_then(Value::as_str)
                && let Some(prev_rid) = prior_run_by_task.get(tid)
            {
                obj.insert(String::from("runId"), prev_rid.clone());
            }
        }
    }
    Value::Object(incoming_obj)
}

fn payload_str<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(Value::as_str)
}

fn payload_updated_at_or<'a>(payload: &'a Value, fallback: &'a str) -> String {
    payload_str(payload, "updatedAt")
        .unwrap_or(fallback)
        .to_owned()
}

fn apply_thread_created(projection: &mut ThreadProjection, payload: &Value, occurred_at: &str) {
    projection.exists = true;
    projection.schema_version = SCHEMA_VERSION;
    if let Some(id) = payload_str(payload, "id") {
        projection.thread.id = id.to_owned();
    }
    if let Some(pid) = payload_str(payload, "projectId") {
        projection.thread.project_id = Some(pid.to_owned());
    }
    if let Some(title) = payload_str(payload, "title") {
        projection.thread.title = title.to_owned();
    }
    if let Some(rm) = payload
        .get("runtimeMode")
        .and_then(|v| serde_json::from_value::<RuntimeMode>(v.clone()).ok())
    {
        projection.thread.runtime_mode = rm;
    }
    if let Some(im) = payload
        .get("interactionMode")
        .and_then(|v| serde_json::from_value::<InteractionMode>(v.clone()).ok())
    {
        projection.thread.interaction_mode = im;
    }
    if let Some(provider_id) = payload_str(payload, "providerInstanceId") {
        projection.thread.provider_instance_id = Some(provider_id.to_owned());
    }
    if let Some(model) = payload.get("modelSelection").filter(|v| !v.is_null()) {
        projection.thread.model_selection = Some(model.clone());
    }
    if let Some(tags) = payload.get("tags").and_then(Value::as_array) {
        projection.thread.tags = tags
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    if let Some(lineage) = payload
        .get("lineage")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
    {
        projection.thread.lineage = lineage;
    }
    projection.thread.created_at = payload_str(payload, "createdAt")
        .unwrap_or(occurred_at)
        .to_owned();
    projection.thread.updated_at = payload_updated_at_or(payload, occurred_at);
    projection.thread.deleted_at = None;
}

// A metadata event may be a sparse patch or the full thread published by the SQL projection.
fn apply_metadata_field(projection: &mut ThreadProjection, key: &str, value: &Value) {
    let thread = &mut projection.thread;
    macro_rules! update {
        ($field:ident) => {
            if let Ok(next) = serde_json::from_value(value.clone()) {
                thread.$field = next;
            }
        };
    }
    match key {
        "id" | "extra" => {}
        "projectId" => update!(project_id),
        "title" => update!(title),
        "runtimeMode" => update!(runtime_mode),
        "interactionMode" => update!(interaction_mode),
        "providerInstanceId" => update!(provider_instance_id),
        "activeProviderThreadId" => update!(active_provider_thread_id),
        "modelSelection" => update!(model_selection),
        "tags" => update!(tags),
        "lineage" => update!(lineage),
        "createdAt" => update!(created_at),
        "updatedAt" => update!(updated_at),
        "archivedAt" => update!(archived_at),
        "deletedAt" => update!(deleted_at),
        "settledAt" => update!(settled_at),
        "snoozedUntil" => update!(snoozed_until),
        "pinnedAt" => update!(pinned_at),
        "pinOrderKey" => update!(pin_order_key),
        "activeOrderKey" => update!(active_order_key),
        "autoSettleDisabledAt" => update!(auto_settle_disabled_at),
        "lastVisitedAt" => update!(last_visited_at),
        "unread" => update!(unread),
        "guestShare" => update!(guest_share),
        "pullRequests" => {
            update!(pull_requests);
            projection.indexes.pull_requests = Default::default();
        }
        "issues" => {
            update!(issues);
            projection.indexes.issues = Default::default();
        }
        _ => {
            thread.extra.insert(key.to_owned(), value.clone());
            return;
        }
    }
    thread.extra.remove(key);
}

fn apply_thread_event(
    projection: &mut ThreadProjection,
    event_type: &str,
    payload: &Value,
    occurred_at: &str,
) -> bool {
    match event_type {
        "thread.created" => apply_thread_created(projection, payload, occurred_at),
        "thread.archived" => {
            projection.thread.archived_at = Some(
                payload_str(payload, "archivedAt")
                    .unwrap_or(occurred_at)
                    .to_owned(),
            );
        }
        "thread.unarchived" => projection.thread.archived_at = None,
        "thread.deleted" => {
            projection.thread.deleted_at = Some(
                payload_str(payload, "deletedAt")
                    .unwrap_or(occurred_at)
                    .to_owned(),
            );
        }
        "thread.settled" => {
            projection.thread.pinned_at = None;
            projection.thread.pin_order_key = None;
            projection.thread.active_order_key = None;
            projection.thread.snoozed_until = None;
            for link in projection
                .thread
                .pull_requests
                .iter_mut()
                .filter_map(Value::as_object_mut)
            {
                link.remove("watch");
            }
            projection.thread.settled_at = Some(
                payload_str(payload, "settledAt")
                    .unwrap_or(occurred_at)
                    .to_owned(),
            );
        }
        "thread.unsettled" => projection.thread.settled_at = None,
        "thread.snoozed" => {
            projection.thread.snoozed_until =
                payload_str(payload, "snoozedUntil").map(str::to_owned);
        }
        "thread.unsnoozed" => projection.thread.snoozed_until = None,
        "thread.auto-settle-set" => {
            projection.thread.auto_settle_disabled_at =
                payload_str(payload, "autoSettleDisabledAt").map(str::to_owned);
        }
        "thread.pinned" => {
            projection.thread.pinned_at = Some(
                payload_str(payload, "pinnedAt")
                    .unwrap_or(occurred_at)
                    .to_owned(),
            );
            if let Some(key) = payload_str(payload, "pinOrderKey") {
                projection.thread.pin_order_key = Some(key.to_owned());
            }
        }
        "thread.unpinned" => {
            projection.thread.pinned_at = None;
            projection.thread.pin_order_key = None;
        }
        "thread.pin-reordered" => {
            projection.thread.pin_order_key =
                payload_str(payload, "pinOrderKey").map(str::to_owned);
        }
        "thread.active-reordered" => {
            projection.thread.active_order_key =
                payload_str(payload, "activeOrderKey").map(str::to_owned);
        }
        "thread.tags-updated" => {
            if let Some(tags) = payload.get("tags").and_then(Value::as_array) {
                projection.thread.tags = tags
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
            }
        }
        "thread.visited" | "thread.visit-recorded" => {
            projection.thread.last_visited_at = Some(
                payload_str(payload, "visitedAt")
                    .or_else(|| payload_str(payload, "lastVisitedAt"))
                    .unwrap_or(occurred_at)
                    .to_owned(),
            );
            projection.thread.unread = false;
        }
        "thread.marked-unread" => {
            projection.thread.unread = true;
            if let Some(visited) = payload_str(payload, "lastVisitedAt") {
                projection.thread.last_visited_at = Some(visited.to_owned());
            }
            if payload.get("lastSnoozeWakeAt").is_some() {
                projection.thread.snoozed_until = None;
            }
        }
        "thread.metadata-updated" => {
            if let Some(fields) = payload.as_object() {
                for (key, value) in fields {
                    apply_metadata_field(projection, key, value);
                }
            }
        }
        "thread.runtime-mode-updated" => {
            if let Some(rm) = payload
                .get("runtimeMode")
                .and_then(|v| serde_json::from_value::<RuntimeMode>(v.clone()).ok())
            {
                projection.thread.runtime_mode = rm;
            }
        }
        "thread.interaction-mode-updated" => {
            if let Some(im) = payload
                .get("interactionMode")
                .and_then(|v| serde_json::from_value::<InteractionMode>(v.clone()).ok())
            {
                projection.thread.interaction_mode = im;
            }
        }
        "thread.model-selection-updated" => {
            projection.thread.model_selection = payload.get("modelSelection").cloned();
        }
        "thread.provider-switched" => {
            if let Some(pid) = payload_str(payload, "providerInstanceId") {
                projection.thread.provider_instance_id = Some(pid.to_owned());
            }
            if let Some(model) = payload.get("modelSelection").filter(|v| !v.is_null()) {
                projection.thread.model_selection = Some(model.clone());
            }
            projection.thread.active_provider_thread_id =
                payload_str(payload, "activeProviderThreadId").map(str::to_owned);
        }
        "thread.guest-share-updated" => {
            projection.thread.guest_share = payload.get("guestShare").cloned();
        }
        "thread.pull-request-synced" | "thread.pull-request-link-updated" => {
            if let Some(arr) = payload.get("pullRequests").and_then(Value::as_array) {
                projection.thread.pull_requests = arr.clone();
                projection.indexes.pull_requests = Default::default();
            } else if let Some(pr) = payload.get("pullRequest").filter(|v| !v.is_null()) {
                projection
                    .indexes
                    .pull_requests
                    .upsert(&mut projection.thread.pull_requests, pr);
            }
        }
        "thread.issue-synced" => {
            if let Some(arr) = payload.get("issues").and_then(Value::as_array) {
                projection.thread.issues = arr.clone();
                projection.indexes.issues = Default::default();
            } else if let Some(issue) = payload.get("issue").filter(|v| !v.is_null()) {
                projection
                    .indexes
                    .issues
                    .upsert(&mut projection.thread.issues, issue);
            }
        }
        _ => return false,
    }
    true
}

fn should_preserve_payload_updated_at(event_type: &str) -> bool {
    matches!(
        event_type,
        "thread.active-reordered"
            | "thread.tags-updated"
            | "thread.pull-request-synced"
            | "thread.issue-synced"
    )
}

fn should_skip_timestamp_bump(event_type: &str) -> bool {
    matches!(
        event_type,
        "thread.visited"
            | "thread.marked-unread"
            | "thread.visit-recorded"
            | "thread.pull-request-link-updated"
    )
}

/// Applies a persisted domain event to `ThreadProjection` (schema version 2) purely in memory.
pub fn apply_event_to_projection(
    projection: &mut ThreadProjection,
    event: &OrchestrationDomainEvent,
    sequence: EventSequence,
) -> Result<(), OrchestratorError> {
    projection.schema_version = SCHEMA_VERSION;
    let occurred_at = event.base.occurred_at.as_str();
    let payload = &event.payload;

    if !apply_thread_event(projection, &event.event_type, payload, occurred_at) {
        match event.event_type.as_str() {
            "message.updated" => projection
                .indexes
                .messages
                .upsert(&mut projection.messages, payload),
            "run.created" | "run.updated" => {
                projection.indexes.runs.merge(
                    &mut projection.runs,
                    payload,
                    preserve_run_recorded_fields,
                );
            }
            "run.background-work-cancelled" => {
                if let Some(run_id) = payload_str(payload, "runId")
                    && let Some(i) = projection.indexes.runs.find(&projection.runs, Some(run_id))
                    && let Some(obj) = projection.runs[i].as_object_mut()
                {
                    obj.insert(
                        String::from("restartCancelledBackgroundWork"),
                        payload.clone(),
                    );
                }
            }
            "run-attempt.created" | "run-attempt.updated" => {
                projection
                    .indexes
                    .run_attempts
                    .upsert(&mut projection.run_attempts, payload);
            }
            "node.updated" => projection
                .indexes
                .nodes
                .upsert(&mut projection.nodes, payload),
            "plan.updated" => projection
                .indexes
                .plans
                .upsert(&mut projection.plans, payload),
            "provider-session.attached" | "provider-session.updated" => {
                projection
                    .indexes
                    .provider_sessions
                    .upsert(&mut projection.provider_sessions, payload);
            }
            "provider-session.detached" => {
                if let Some(session_id) =
                    payload_str(payload, "providerSessionId").or_else(|| payload_str(payload, "id"))
                    && projection
                        .indexes
                        .provider_sessions
                        .find(&projection.provider_sessions, Some(session_id))
                        .is_some()
                {
                    projection
                        .provider_sessions
                        .retain(|s| s.get("id").and_then(Value::as_str) != Some(session_id));
                    projection.indexes.provider_sessions = Default::default();
                }
            }
            "provider-thread.updated" => {
                let compacted = metering::post_compaction_estimate(
                    &projection.turn_items,
                    event,
                    "contextUsage",
                );
                projection.indexes.provider_threads.merge(
                    &mut projection.provider_threads,
                    payload,
                    |prior, next| merge_provider_thread(prior, next, compacted),
                );
                if !is_queued_provider_thread_placeholder(payload)
                    && let Some(id) = payload_str(payload, "id")
                {
                    projection.thread.active_provider_thread_id = Some(id.to_owned());
                }
            }
            "provider-turn.updated" => {
                let compacted =
                    metering::post_compaction_estimate(&projection.turn_items, event, "tokenUsage");
                projection.indexes.provider_turns.merge(
                    &mut projection.provider_turns,
                    payload,
                    |prior, next| merge_provider_turn(prior, next, compacted),
                );
            }
            "turn-item.updated" => {
                projection
                    .indexes
                    .turn_items
                    .upsert(&mut projection.turn_items, payload);
                projection.indexes.visible_turn_items.upsert_visible(
                    &mut projection.visible_turn_items,
                    payload,
                    &projection.thread.id,
                );
            }
            "checkpoint-scope.created" => {
                projection
                    .indexes
                    .checkpoint_scopes
                    .upsert(&mut projection.checkpoint_scopes, payload);
            }
            "checkpoint.captured" => projection
                .indexes
                .checkpoints
                .upsert(&mut projection.checkpoints, payload),
            "checkpoint.rollback-requested" => {
                let mut entry = Map::new();
                entry.insert(String::from("lastRollbackRequest"), payload.clone());
                for (k, v) in entry {
                    projection.thread.extra.insert(k, v);
                }
            }
            "runtime-request.updated" => {
                projection.indexes.runtime_requests.merge(
                    &mut projection.runtime_requests,
                    payload,
                    preserve_first_resolution,
                );
            }
            "subagent.updated" => {
                projection.indexes.subagents.merge(
                    &mut projection.subagents,
                    payload,
                    preserve_completion_delivery,
                );
            }
            "context-handoff.updated" => {
                projection
                    .indexes
                    .context_handoffs
                    .upsert(&mut projection.context_handoffs, payload);
            }
            "context-transfer.created" | "context-transfer.updated" => {
                projection
                    .indexes
                    .context_transfers
                    .upsert(&mut projection.context_transfers, payload);
            }
            _ => {}
        }
    }

    projection.last_sequence = sequence;

    if should_skip_timestamp_bump(&event.event_type) {
        // Visited, marked-unread, visit-recorded, and PR link updates must not bump updatedAt.
    } else if should_preserve_payload_updated_at(&event.event_type) {
        if let Some(ts) = payload_str(payload, "updatedAt") {
            projection.thread.updated_at = ts.to_owned();
        }
    } else {
        projection.thread.updated_at = if event.event_type == "thread.metadata-updated" {
            payload_updated_at_or(payload, occurred_at)
        } else {
            occurred_at.to_owned()
        };
        projection.updated_at = occurred_at.to_owned();
    }

    Ok(())
}
