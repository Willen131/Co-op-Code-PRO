//! Public command boundary. Only commands with a durable projection or effect are accepted.
use super::*;
use crate::projection_sql_shell::build_shell_threads_for_ids;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_sqlite::SqliteError;

#[path = "ws_command/links.rs"]
mod links;
#[path = "ws_command/queue.rs"]
mod queue;
#[path = "ws_command/delegation.rs"]
mod delegation;
#[path = "ws_command/branch.rs"]
mod branch;
#[path = "ws_command/rollback.rs"]
mod rollback;
#[path = "ws_command/title.rs"]
pub(super) mod title;
#[path = "ws_command/workspace.rs"]
mod workspace;
#[path = "ws_command/launch.rs"]
mod launch;

fn bad(reason: impl Into<String>) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}

fn validate_message(payload: &Value) -> Result<(), GatewayError> {
    required_str(payload, "messageId")?;
    let text = payload["text"]
        .as_str()
        .ok_or_else(|| bad("missing message text"))?;
    let attachments = payload["attachments"]
        .as_array()
        .ok_or_else(|| bad("missing attachments"))?;
    if text.trim().is_empty() && attachments.is_empty() {
        return Err(bad("empty message"));
    }
    if payload["dispatchMode"]["type"] == "defer_start" {
        return queue::validate_strategy(&payload["dispatchMode"]);
    }
    if matches!(payload["dispatchMode"]["type"].as_str(),Some("steer_active"|"restart_active")) {
        required_str(&payload["dispatchMode"],"targetRunId")?;
        return Ok(());
    }
    if !matches!(
        payload["dispatchMode"]["type"].as_str(),
        Some("start_immediately" | "queue_after_active")
    ) {
        return Err(bad("unsupported message dispatchMode"));
    }
    Ok(())
}

fn model_selection(value: &Value) -> Result<(), GatewayError> {
    required_str(value, "instanceId")?;
    required_str(value, "model")?;
    Ok(())
}

#[cfg(test)]
pub(super) fn decode(payload: &Value, now: &str) -> Result<CommandEnvelope, GatewayError> {
    decode_with_trust(payload, now, false, false)
}

fn decode_with_trust(
    payload: &Value,
    now: &str,
    internal: bool,
    allow_initial_defer: bool,
) -> Result<CommandEnvelope, GatewayError> {
    let ty = required_str(payload, "type")?;
    let command_id = required_str(payload, "commandId")?;
    match ty.as_str() {
        "thread.issue.link" | "thread.issue.unlink" | "thread.pull-request-link.sync" | "thread.pull-request.link" | "thread.pull-request.sync" | "thread.pull-request.unlink" | "thread.pull-request.watch" => return links::decode(payload, now),
        "prepared-run.fail" | "prepared-run.progress" | "prepared-run.release" | "prepared-run.retry" | "queue.resume" | "queued-message.promote-to-steer" | "queued-run.start" => return queue::decode(payload, now),
        "delegated_task.completion-delivery.acknowledge" | "delegated_task.completion-delivery.dispose" | "delegated_task.request" | "delegated_task.wake-policy" | "runtime-request.parent-review.takeover" | "runtime-request.respond" | "subagent.stop" | "thread.user-input.dismiss" => return delegation::decode(payload, now),
        "provider-session.detach" | "provider.switch" | "thread.created.record" | "thread.fork" | "thread.merge_back" | "thread.title.regeneration.complete" => return branch::decode(payload, now),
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
                if !(allow_initial_defer || internal)
                    || initial.get("dispatchMode").is_none()
                {
                    initial["dispatchMode"] = json!({"type":"start_immediately"});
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
                for key in ["projectId", "repository", "url"] { required_str(link, key)?; }
                if link["number"].as_u64().is_none_or(|n| n == 0) { return Err(bad("invalid pull request number")); }
            }
            if let Some(recovery) = payload.get("limitRecovery").filter(|v| !v.is_null()) {
                required_str(recovery,"runId")?;
                required_str(recovery,"resetAt")?;
                if !["autoResume","snooze"].iter().any(|k| recovery[*k].is_boolean())
                    || ["autoResume","snooze"].iter().any(|k| recovery.get(*k).is_some_and(|v| !v.is_boolean())) {
                    return Err(bad("invalid recovery options"));
                }
            }
            if payload.get("expectedEmpty").is_some_and(|v| !v.is_boolean()) {
                return Err(bad("invalid expectedEmpty"));
            }
            if payload.get("title").is_some() {
                required_str(payload, "title")?;
            }
            if payload.get("regenerateTitle").is_some_and(|v|!v.is_boolean()) {return Err(bad("invalid regenerateTitle"));}
            if payload["regenerateTitle"]!=true && !["title", "branch", "worktreePath", "continuation", "linkedPullRequest", "limitRecovery"]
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
                "continuation", "linkedPullRequest", "limitRecovery",
            ]);
            if payload["regenerateTitle"]==true {
                fields.insert("titleRegeneration".into(),json!({"requestId":command_id,"startedAt":now}));
            } else if payload.get("title").is_some() {
                fields.insert("titleRegeneration".into(),Value::Null);
                fields.insert("titleRenamed".into(),json!(true));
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
        "thread.delete" => {
            if payload
                .get("delegatedThreadIds")
                .is_some_and(|v| v.as_array().is_none_or(|a| a.iter().any(|id|id.as_str().is_none_or(|s|s.trim().is_empty()))))
            {
                return Err(bad("invalid delegated thread IDs"));
            }
            if payload.get("onlyIfUnused").is_some_and(|v| !v.is_boolean()) {
                return Err(bad("invalid onlyIfUnused flag"));
            }
            copy(&["onlyIfUnused","delegatedThreadIds"]);
        }
        "thread.archive" | "thread.unarchive" | "thread.unpin" | "thread.unsnooze" => {}
        "thread.stop" | "thread.mark-unread" => {}
        "queued-run.edit" => {
            required_str(payload, "text")?;
            if payload.get("attachments").is_some_and(|v| !v.is_array())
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
                if ty != "run.interrupt" { return Err(bad("invalid holdQueue")); }
                fields.insert("holdQueue".into(),json!(true));
            }
            fields.insert("runId".into(), json!(required_str(payload, "runId")?));
        }
        "thread.guest-share.close" => {}
        "thread.guest-message.dismiss" => {
            fields.insert("guestMessageId".into(),json!(required_str(payload,"guestMessageId")?));
        }
        "notification.delivery.accept" => {
            fields.insert("messageId".into(),json!(required_str(payload,"messageId")?));
        }
        _ => return Err(bad(format!("unknown orchestration command {ty}"))),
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
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })
}

impl ShellStore {
    pub(crate) fn publish_inline_message(&self, thread_id:String, fields:serde_json::Map<String,Value>)->Result<(),SqliteError>{
        let _serial=self.mutations.lock();
        let result=self.sink.decide_and_commit(CommandEnvelope{
            command_id:format!("mcp:send_to_user:{}",random_hex(16)),thread_id:thread_id.clone(),
            command:OrchestrationCommand{command_type:"mcp.send-to-user".into(),fields},
            occurred_at:format_unix_secs_rfc3339(unix_now_secs()),existing_receipt:None,
            max_runtime_mode_ceiling:None,parent_read_only:false,
        })?;
        self.publish_thread_commit(&result,thread_id,false);
        Ok(())
    }

    pub fn dispatch_command(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.dispatch_with_receipt(payload).map(|(result, _)| result)
    }

    pub(crate) fn dispatch_internal_command(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.dispatch_with_trust(payload, true, false)
            .map(|(result, _)| result)
    }

    pub(crate) fn dispatch_with_receipt(&self, payload: &Value) -> Result<(Value, bool), GatewayError> {
        self.dispatch_with_trust(payload, false, false)
    }

    pub(super) fn dispatch_with_trust(
        &self,
        payload: &Value,
        internal: bool,
        allow_initial_defer: bool,
    ) -> Result<(Value, bool), GatewayError> {
        let _serial = self.mutations.lock();
        let mut cmd = decode_with_trust(
            payload,
            &format_unix_secs_rfc3339(unix_now_secs()),
            internal,
            allow_initial_defer,
        )?;
        let preflight = match cmd.command.command_type.as_str() {
            "queued-message.promote-to-steer" => {
                let target=required_str(payload,"targetRunId")?;
                self.provider.get().filter(|p|p.can_steer(&cmd.thread_id,&target))
                    .map(|_|()).ok_or_else(||bad("no local provider turn for steering"))
            }
            "subagent.stop"=>self.check_delegated_stop(&mut cmd),
            "provider.switch"=>branch::check_provider(&self.home_dir,&cmd),
            "delegated_task.request"=>self.check_delegation(&cmd.command.fields["modelSelection"]),
            "checkpoint.rollback" => {
                let instance = self.sqlite.read(|db| Ok(db.query_row(
                    "SELECT (SELECT provider_instance_id FROM orchestration_v2_projection_threads WHERE thread_id=?1)",
                    [&cmd.thread_id], |r| r.get::<_,Option<String>>(0))?));
                instance.ok().flatten().filter(|id|self.provider.get().is_some_and(|p|p.is_codex_instance(id)))
                    .map(|_|()).ok_or_else(||bad("rollback requires a running Codex executor"))
            },
            _=>Ok(()),
        };
        if let Err(reason)=preflight {
            // A completed command can be replayed after the provider has gone away.
            let replay:bool=self.sqlite.read(|db|Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1)",
                [&cmd.command_id],|r|r.get(0))?)).map_err(|e|bad(e.to_string()))?;
            if !replay {return Err(reason);}
        }
        let tid = cmd.thread_id.clone();
        let deleted = cmd.command.command_type == "thread.delete";
        let claimed = self.claim_message_attachments(&tid, &mut cmd)?;
        let created = self.allocate_scratch_folder(&tid, payload, &mut cmd)?;
        let result = self.sink.decide_and_commit(cmd);
        if let Some(path)=created && !result.as_ref().is_ok_and(|r|r.committed) { let _ = std::fs::remove_dir(path); }
        let result = result.map_err(|e| match e {
            SqliteError::WriteRejected { reason } => bad(reason),
            _ => GatewayError::Internal {
                reason: e.to_string(),
            },
        })?;
        if let Some(guard) = claimed {
            if result.committed {
                guard.commit();
            } else {
                guard.rollback();
            }
        }
        self.publish_thread_commit(&result, tid, deleted);
        self.after_commit(&result);
        self.interrupt_delegated_stop(&result);
        Ok((json!({"sequence":result.result_sequence.as_i64()}), result.committed))
    }

    fn claim_message_attachments(
        &self,
        tid: &str,
        cmd: &mut CommandEnvelope,
    ) -> Result<Option<crate::attachments::ClaimedAttachments>, GatewayError> {
        let ty = cmd.command.command_type.as_str();
        if !matches!(ty, "message.dispatch" | "queued-run.edit" | "thread.create") {
            return Ok(None);
        }
        let has_attachments = if ty == "thread.create" {
            cmd.command
                .fields
                .get("initialMessage")
                .and_then(|m| m.get("attachments"))
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
        } else {
            cmd.command
                .fields
                .get("attachments")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
        };
        if !has_attachments {
            return Ok(None);
        }
        let replay: bool = self
            .sqlite
            .read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1)",
                    [&cmd.command_id],
                    |r| r.get(0),
                )?)
            })
            .map_err(|e| bad(e.to_string()))?;
        if replay {
            return Ok(None);
        }
        let existing: std::collections::HashSet<String> = self
            .sqlite
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT DISTINCT json_extract(a.value,'$.id') \
                     FROM orchestration_v2_projection_messages m, json_each(m.payload_json,'$.attachments') a \
                     WHERE m.thread_id=?1 AND json_type(a.value,'$.id')='text'",
                )?;
                Ok(stmt
                    .query_map([tid], |r| r.get::<_, String>(0))?
                    .collect::<Result<std::collections::HashSet<_>, _>>()?)
            })
            .unwrap_or_default();
        let opened;
        let store = if let Some(attached) = self.attachments.get() {
            attached.as_ref()
        } else {
            opened = crate::attachments::AttachmentStore::open(&self.home_dir)?;
            &opened
        };
        if ty == "thread.create" {
            let Some(initial) = cmd
                .command
                .fields
                .get_mut("initialMessage")
                .and_then(Value::as_object_mut)
            else {
                return Ok(None);
            };
            let mut att = initial.remove("attachments").unwrap_or_else(|| json!([]));
            let ctx = initial.get_mut("context");
            let guard = store.claim_pending(tid, &mut att, ctx, &existing)?;
            initial.insert("attachments".into(), att);
            return Ok(Some(guard));
        }
        let mut att = cmd
            .command
            .fields
            .remove("attachments")
            .unwrap_or_else(|| json!([]));
        let ctx = cmd.command.fields.get_mut("context");
        let guard = store.claim_pending(tid, &mut att, ctx, &existing)?;
        cmd.command.fields.insert("attachments".into(), att);
        Ok(Some(guard))
    }

    pub(super) fn publish_thread_commit(
        &self, result: &coop_server_runtime::event_sink::CommitCommandResult, tid: String, deleted: bool
    ) {
        let sequence = result.result_sequence.as_i64();
        let previous = self.seq.fetch_max(sequence as u64, Ordering::AcqRel);
        if result.committed && !result.events.is_empty() && self.events_tx.receiver_count() > 0 {
            if previous >= sequence as u64 || result.events.iter().any(|ev| ev.event.base.thread_id != tid) {
                let _ = self.events_tx.send(json!({"kind":"snapshot-required"}));
                return;
            }
            let update = if deleted {
                let archived = result
                    .events
                    .first()
                    .is_some_and(|event| event.event.payload["archivedAt"].is_string());
                json!({"kind":"thread.removed","sequence":sequence,"location":if archived {"archive"} else {"active"},"threadId":tid})
            } else {
                match self.sqlite.read(|db| {
                    Ok(build_shell_threads_for_ids(db, std::slice::from_ref(&tid))?.pop())
                }) {
                    Ok(Some(thread)) => json!({"kind":"thread.updated","sequence":sequence,
                        "location":if thread["archivedAt"].is_null() {"active"} else {"archive"},"thread":thread}),
                    _ => json!({"kind":"snapshot-required"}),
                }
            };
            let _ = self.events_tx.send(update);
        }
    }
}
