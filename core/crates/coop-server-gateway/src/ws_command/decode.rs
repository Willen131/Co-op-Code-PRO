use super::*;

pub(super) fn decode_with_trust(
    payload: &Value,
    now: &str,
    source: CommandSource,
    allow_initial_defer: bool,
) -> Result<CommandEnvelope, GatewayError> {
    let ty = required_str(payload, "type")?;
    let command_id = required_str(payload, "commandId")?;
    check_preset_source(payload, source)?;
    let internal = source == CommandSource::Internal;
    lineage::validate(&ty, payload)?;
    match ty.as_str() {
        "thread.issue.link"
        | "thread.issue.unlink"
        | "thread.pull-request-link.sync"
        | "thread.pull-request.link"
        | "thread.pull-request.sync"
        | "thread.pull-request.unlink"
        | "thread.pull-request.watch" => return links::decode(payload, now),
        "prepared-run.fail"
        | "prepared-run.progress"
        | "prepared-run.release"
        | "prepared-run.retry"
        | "queue.resume"
        | "queued-message.promote-to-steer"
        | "queued-run.start" => return queue::decode(payload, now),
        "delegated_task.completion-delivery.acknowledge"
        | "delegated_task.completion-delivery.dispose"
        | "delegated_task.request"
        | "delegated_task.wake-policy"
        | "runtime-request.parent-review.takeover"
        | "runtime-request.respond"
        | "subagent.stop"
        | "thread.user-input.dismiss" => return delegation::decode(payload, now),
        "provider-session.detach"
        | "provider.switch"
        | "thread.created.record"
        | "thread.fork"
        | "thread.merge_back"
        | "thread.title.regeneration.complete" => return branch::decode(payload, now),
        "checkpoint.rollback" => return rollback::decode(payload, now),
        _ => {}
    }
    let thread_id = required_str(payload, "threadId")?;
    let mut fields = serde_json::Map::new();
    let mut copy = |keys: &[&str]| {
        for &key in keys {
            if let Some(value) = payload.get(key) {
                fields.insert(key.into(), value.clone());
            }
        }
    };
    match ty.as_str() {
        "thread.create" => {
            if ["linkOrigin", "delegatedFrom", "importedNativeThread"]
                .iter()
                .any(|k| payload.get(k).is_some())
            {
                return Err(bad("unsupported thread origin"));
            }
            let Value::Object(thread) = build_new_thread_from_payload(payload, now)? else {
                return Err(bad("invalid thread"));
            };
            fields = thread;
            if let Some(message) = payload.get("initialMessage") {
                let mut initial = message.clone();
                if !initial.is_object() || initial.get("workspaceStrategy").is_some() {
                    return Err(bad("unsupported initialMessage"));
                }
                if let Some(obj) = initial.as_object_mut() {
                    obj.retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "messageId" | "text" | "attachments" | "context" | "sourcePlanRef"
                        ) || (allow_initial_defer && k == "dispatchMode")
                            || (internal
                                && matches!(
                                    k.as_str(),
                                    "scheduledTaskId"
                                        | "delegatedCompletion"
                                        | "senderThreadId"
                                        | "linkedSender"
                                        | "notification"
                                        | "guestMessageId"
                                        | "createdBy"
                                        | "creationSource"
                                        | "freshContext"
                                        | "dispatchMode"
                                ))
                    });
                }
                if !(allow_initial_defer || internal) || initial.get("dispatchMode").is_none() {
                    initial["dispatchMode"] = json!({"type":"start_immediately"});
                }
                if payload["creationSource"] == "mcp" {
                    initial["creationSource"] = json!("mcp");
                }
                validate_message(&initial)?;
                fields.insert("initialMessage".into(), initial);
            }
        }
        "message.dispatch" => {
            validate_message(payload)?;
            if let Some(trigger) = payload.get("idleCompaction")
                && (!matches!(trigger.as_str(), Some("beforeCacheExpires" | "onReturn"))
                    || payload["text"].as_str().map(str::trim) != Some("/compact")
                    || payload["attachments"] != json!([]))
            {
                return Err(bad("invalid idle compaction"));
            }
            if !internal
                && [
                    "notification",
                    "guestMessageId",
                    "delegatedCompletion",
                    "scheduledTaskId",
                    "senderThreadId",
                    "linkedSender",
                ]
                .iter()
                .any(|k| payload.get(k).is_some())
                || payload
                    .get("deliveryIntent")
                    .is_some_and(|v| !matches!(v.as_str(), Some("auto" | "steer" | "restart")))
            {
                return Err(bad("unsupported message delivery options"));
            }
            copy(&[
                "messageId",
                "sourcePlanRef",
                "restartContinuationOfRunId",
                "manualContinuationOfRunId",
                "usageLimitContinuationOfRunId",
                "steerFollowUpOfRunId",
                "steerFollowUpAfterRunOrdinal",
                "usageLimitRecoveryRequestId",
                "deliveryIntent",
                "titleSeed",
                "text",
                "context",
                "attachments",
                "modelSelection",
                "dispatchMode",
                "freshContext",
                "idleCompaction",
                "creationSource",
            ]);
            if internal {
                copy(&[
                    "scheduledTaskId",
                    "delegatedCompletion",
                    "senderThreadId",
                    "linkedSender",
                    "notification",
                    "guestMessageId",
                    "createdBy",
                ]);
            }
        }
        "thread.metadata.update" => {
            if let Some(next) = payload.get("continuation") {
                required_str(next, "messageId")?;
                required_str(next, "text")?;
            }
            if let Some(link) = payload.get("linkedPullRequest").filter(|v| !v.is_null()) {
                for key in ["projectId", "repository", "url"] {
                    required_str(link, key)?;
                }
                if link["number"].as_u64().is_none_or(|n| n == 0) {
                    return Err(bad("invalid pull request number"));
                }
            }
            if let Some(recovery) = payload.get("limitRecovery").filter(|v| !v.is_null()) {
                required_str(recovery, "runId")?;
                required_str(recovery, "resetAt")?;
                if !["autoResume", "snooze"]
                    .iter()
                    .any(|k| recovery[*k].is_boolean())
                    || ["autoResume", "snooze"]
                        .iter()
                        .any(|k| recovery.get(*k).is_some_and(|v| !v.is_boolean()))
                {
                    return Err(bad("invalid recovery options"));
                }
            }
            if payload
                .get("expectedEmpty")
                .is_some_and(|v| !v.is_boolean())
            {
                return Err(bad("invalid expectedEmpty"));
            }
            if payload.get("title").is_some() {
                required_str(payload, "title")?;
            }
            if payload
                .get("regenerateTitle")
                .is_some_and(|v| !v.is_boolean())
            {
                return Err(bad("invalid regenerateTitle"));
            }
            if payload["regenerateTitle"] != true
                && ![
                    "title",
                    "branch",
                    "worktreePath",
                    "continuation",
                    "linkedPullRequest",
                    "limitRecovery",
                ]
                .iter()
                .any(|k| payload.get(k).is_some())
            {
                return Err(bad("missing metadata changes"));
            }
            copy(&[
                "title",
                "branch",
                "worktreePath",
                "expectedBranch",
                "expectedWorktreePath",
                "expectedEmpty",
                "continuation",
                "linkedPullRequest",
                "limitRecovery",
            ]);
            if payload["regenerateTitle"] == true {
                fields.insert(
                    "titleRegeneration".into(),
                    json!({"requestId":command_id,"startedAt":now}),
                );
            } else if payload.get("title").is_some() {
                fields.insert("titleRegeneration".into(), Value::Null);
                fields.insert("titleRenamed".into(), json!(true));
            }
        }
        "thread.snooze" | "thread.visit" => {
            let key = if ty == "thread.snooze" {
                "snoozedUntil"
            } else {
                "visitedAt"
            };
            fields.insert(key.into(), json!(required_str(payload, key)?));
        }
        "thread.pin" | "thread.pin.reorder" | "thread.active.reorder" => {
            if ty != "thread.pin" || payload.get("orderKey").is_some() {
                let key = if ty == "thread.active.reorder" {
                    "activeOrderKey"
                } else {
                    "pinOrderKey"
                };
                fields.insert(key.into(), json!(required_str(payload, "orderKey")?));
            }
        }
        "thread.tag.set" => {
            let tag = required_str(payload, "tag")?;
            if tag.starts_with("coop:preset:") || tag == "coop:read-only" {
                return Err(bad("reserved preset tags cannot be changed"));
            }
            if tag.chars().any(char::is_control) || tag.encode_utf16().count() > 64 {
                return Err(bad("invalid thread tag"));
            }
            if !payload["tagged"].is_boolean() {
                return Err(bad("missing tagged flag"));
            }
            copy(&["tagged"]);
            fields.insert("tag".into(), json!(tag));
        }
        "thread.auto-settle.set" => {
            let enabled = payload["enabled"]
                .as_bool()
                .ok_or_else(|| bad("missing enabled flag"))?;
            fields.insert(
                "autoSettleDisabledAt".into(),
                if enabled { Value::Null } else { json!(now) },
            );
        }
        "thread.settle" | "thread.auto-settle" => {
            if ty == "thread.auto-settle" {
                required_str(payload, "snapshotAt")?;
                copy(&["snapshotAt"]);
            } else if payload.get("expectedLatestRunId").is_some() {
                required_str(payload, "expectedLatestRunId")?;
                copy(&["expectedLatestRunId"]);
            }
            if payload.get("settledAt").is_some() {
                required_str(payload, "settledAt")?;
                copy(&["settledAt"]);
            }
        }
        "thread.unsettle" => copy(&["restoreUnsettledAt"]),
        "thread.runtime-mode.set" => {
            required_str(payload, "runtimeMode")?;
            copy(&["runtimeMode"]);
        }
        "thread.interaction-mode.set" => {
            required_str(payload, "interactionMode")?;
            copy(&["interactionMode"]);
        }
        "thread.model-selection.set" => {
            model_selection(&payload["modelSelection"])?;
            copy(&["modelSelection"]);
        }
        "thread.delete" => copy(&["onlyIfUnused", "delegatedThreadIds"]),
        "thread.archive" | "thread.unarchive" | "thread.unpin" | "thread.unsnooze" => {}
        "thread.stop" | "thread.mark-unread" => {}
        "queued-run.edit" => {
            required_str(payload, "text")?;
            if payload.get("modelSelection").is_some()
                || payload.get("attachments").is_some_and(|v| !v.is_array())
                || payload.get("context").is_some_and(|v| !v.is_object())
            {
                return Err(bad("invalid queued message metadata"));
            }
            copy(&["text", "attachments", "context"]);
            fields.insert("runId".into(), json!(required_str(payload, "runId")?));
        }
        "queued-run.reorder" => {
            let before = match payload.get("beforeRunId") {
                Some(Value::Null) => Value::Null,
                _ => json!(required_str(payload, "beforeRunId")?),
            };
            fields.insert("runId".into(), json!(required_str(payload, "runId")?));
            fields.insert("beforeRunId".into(), before);
        }
        "run.interrupt" | "queued-run.cancel" => {
            if payload["holdQueue"] == true {
                if ty != "run.interrupt" {
                    return Err(bad("invalid holdQueue"));
                }
                fields.insert("holdQueue".into(), json!(true));
            }
            fields.insert("runId".into(), json!(required_str(payload, "runId")?));
        }
        "thread.guest-share.close" => {}
        "thread.guest-message.dismiss" => {
            fields.insert(
                "guestMessageId".into(),
                json!(required_str(payload, "guestMessageId")?),
            );
        }
        "notification.delivery.accept" => {
            fields.insert(
                "messageId".into(),
                json!(required_str(payload, "messageId")?),
            );
        }
        _ => return Err(bad(format!("unknown orchestration command {ty}"))),
    }
    if source != CommandSource::Client
        && matches!(ty.as_str(), "message.dispatch" | "thread.create")
    {
        copy_preset(payload, &mut fields);
    }
    if let Some(model) = fields.get("modelSelection") {
        model_selection(model)?;
    }
    if let Some(v) = fields.get("runtimeMode") {
        serde_json::from_value::<coop_primitives::RuntimeMode>(v.clone())
            .map_err(|_| bad("invalid runtimeMode"))?;
    }
    if let Some(v) = fields.get("interactionMode") {
        serde_json::from_value::<coop_primitives::InteractionMode>(v.clone())
            .map_err(|_| bad("invalid interactionMode"))?;
    }
    for key in ["branch", "worktreePath"] {
        if fields.get(key).is_some_and(|v| !v.is_null()) {
            required_str(payload, key)?;
        }
    }
    let command = OrchestrationCommand {
        command_type: ty,
        fields,
    };
    if !command.is_public_ws_command() {
        return Err(bad("private command"));
    }
    Ok(CommandEnvelope {
        command_id,
        thread_id,
        command,
        occurred_at: now.into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: payload
            .get("maxRuntimeModeCeiling")
            .filter(|v| {
                !v.is_null()
                    && matches!(
                        payload["type"].as_str(),
                        Some("message.dispatch" | "thread.stop")
                    )
            })
            .map(|v| serde_json::from_value(v.clone()).map_err(|_| bad("invalid mode ceiling")))
            .transpose()?,
        parent_read_only: false,
    })
}
