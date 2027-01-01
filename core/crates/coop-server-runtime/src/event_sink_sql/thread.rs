use coop_contracts::OrchestrationDomainEvent;
use serde_json::Value;

pub(crate) fn updated_thread(
    raw: &str,
    event: &OrchestrationDomainEvent,
) -> Result<Value, coop_sqlite::SqliteError> {
    use serde_json::json;
    let err = |e: serde_json::Error| coop_sqlite::SqliteError::WriteRejected {
        reason: e.to_string(),
    };
    if matches!(
        event.event_type.as_str(),
        "thread.pull-request-synced" | "thread.pull-request-link-updated" | "thread.issue-synced"
    ) {
        return crate::event_sink::commit_tx::links::project(raw, event);
    }
    let mut thread: Value = serde_json::from_str(raw).map_err(err)?;
    let p = &event.payload;
    let now = json!(event.base.occurred_at);
    if !matches!(
        event.event_type.as_str(),
        "thread.marked-unread" | "thread.visited"
    ) {
        thread["updatedAt"] = now.clone();
    }
    match event.event_type.as_str() {
        "thread.archived" => thread["archivedAt"] = now,
        "thread.deleted" => thread["deletedAt"] = now,
        "thread.unarchived" => thread["archivedAt"] = Value::Null,
        "thread.settled" => {
            thread["settledAt"] = p["settledAt"].clone();
            thread["settledOverride"] = json!("settled");
            for key in [
                "unsettledAt",
                "pinnedAt",
                "pinOrderKey",
                "activeOrderKey",
                "snoozedUntil",
                "snoozedAt",
            ] {
                thread[key] = Value::Null;
            }
            if thread["limitRecovery"].is_object() {
                thread["limitRecovery"]["autoResume"] = json!(false);
                thread["limitRecovery"]["snooze"] = json!(false);
            }
            if let Some(links) = thread.get_mut("pullRequests").and_then(Value::as_array_mut) {
                for link in links.iter_mut().filter_map(Value::as_object_mut) {
                    link.remove("watch");
                }
            }
        }
        "thread.unsettled" => {
            thread["settledAt"] = Value::Null;
            thread["settledOverride"] = json!("active");
            thread["unsettledAt"] = p.get("restoreUnsettledAt").cloned().unwrap_or(now);
        }
        "thread.snoozed" => {
            thread["snoozedUntil"] = p["snoozedUntil"].clone();
            thread["snoozedAt"] = now;
        }
        "thread.unsnoozed" => {
            thread["snoozedUntil"] = Value::Null;
            thread["snoozedAt"] = Value::Null;
        }
        "thread.auto-settle-set" => {
            thread["autoSettleDisabledAt"] = p["autoSettleDisabledAt"].clone()
        }
        "thread.pinned" | "thread.pin-reordered" => {
            if event.event_type == "thread.pinned" {
                thread["pinnedAt"] = now;
            }
            thread["pinOrderKey"] = p["pinOrderKey"].clone();
        }
        "thread.unpinned" => {
            thread["pinnedAt"] = Value::Null;
            thread["pinOrderKey"] = Value::Null;
        }
        "thread.active-reordered" => thread["activeOrderKey"] = p["activeOrderKey"].clone(),
        "thread.visited" => thread["lastVisitedAt"] = p["visitedAt"].clone(),
        "thread.marked-unread" => {
            thread["lastVisitedAt"] = p["lastVisitedAt"].clone();
            if let Some(wake) = p.get("lastSnoozeWakeAt") {
                thread["lastSnoozeWakeAt"] = wake.clone();
                thread["snoozedUntil"] = Value::Null;
                thread["snoozedAt"] = Value::Null;
            }
        }
        _ => {
            if event.event_type == "thread.metadata-updated"
                && let Some(lineage) = p.get("lineage")
            {
                thread["lineage"] = lineage.clone();
            }
            for k in [
                "title",
                "updatedAt",
                "titleRenamed",
                "titleRegeneration",
                "lastTitleRegeneration",
                "rollbackRequestId",
                "rollbackFailure",
                "linkedPullRequest",
                "limitRecovery",
                "activeProviderThreadId",
                "snoozedUntil",
                "snoozedAt",
                "lastSnoozeWakeAt",
                "guestShare",
                "worktreePath",
                "branch",
                "tags",
                "runtimeMode",
                "interactionMode",
                "modelSelection",
            ] {
                if let Some(v) = p.get(k) {
                    thread[k] = v.clone();
                }
            }
        }
    }
    Ok(thread)
}
