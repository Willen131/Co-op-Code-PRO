//! Decode and commit shell commands
//! Only commands with a durable projection or effect are accepted
use super::*;
use crate::projection_sql_shell::build_shell_threads_for_ids;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_sqlite::SqliteError;

#[path = "ws_command/decode.rs"]
mod decoder;
use decoder::decode_with_trust;
#[path = "ws_command/branch.rs"]
mod branch;
#[path = "ws_command/delegation.rs"]
mod delegation;
#[path = "ws_command/launch.rs"]
mod launch;
#[path = "ws_command_lineage.rs"]
mod lineage;
#[path = "ws_command/links.rs"]
mod links;
#[path = "ws_command/options.rs"]
mod options;
#[path = "ws_command/question_attachments.rs"]
mod question_attachments;
#[path = "ws_command/queue.rs"]
mod queue;
#[path = "ws_command/rollback.rs"]
mod rollback;
#[path = "ws_command/title.rs"]
pub(super) mod title;
#[path = "ws_command/workspace.rs"]
mod workspace;

// Server-resolved models and presets carry no permission to supply other
// internal message fields. The caller chooses the source, never the payload.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandSource {
    Client,
    ResolvedModel,
    Internal,
}

const PRESET_FIELDS: [&str; 6] = [
    "presetId",
    "presetReadOnly",
    "presetBudget",
    "presetPrewarmToolGroups",
    "presetRuntimeModeCeiling",
    "presetInteractionModeCeiling",
];

fn preset_field(value: &Value) -> Option<&'static str> {
    PRESET_FIELDS
        .into_iter()
        .find(|&key| value.get(key).is_some())
}

fn check_preset_source(payload: &Value, source: CommandSource) -> Result<(), GatewayError> {
    // Reused threads dispatch their initial message as a separate command.
    // Only the enclosing, server-resolved request can carry a preset.
    if let Some(key) = preset_field(&payload["initialMessage"]) {
        return Err(bad(format!("{key} is not allowed inside initialMessage")));
    }
    if source == CommandSource::Client
        && let Some(key) = preset_field(payload)
    {
        return Err(bad(format!("{key} requires a server-resolved preset")));
    }
    Ok(())
}

fn copy_preset(payload: &Value, fields: &mut serde_json::Map<String, Value>) {
    for key in PRESET_FIELDS {
        if let Some(value) = payload.get(key) {
            fields.insert(key.into(), value.clone());
        }
    }
}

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
    if matches!(
        payload["dispatchMode"]["type"].as_str(),
        Some("steer_active" | "restart_active")
    ) {
        required_str(&payload["dispatchMode"], "targetRunId")?;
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
    decode_with_trust(payload, now, CommandSource::Client, false)
}

impl ShellStore {
    pub(crate) fn publish_inline_message(
        &self,
        thread_id: String,
        fields: serde_json::Map<String, Value>,
    ) -> Result<(), SqliteError> {
        let _serial = self.mutations.lock();
        let result = self.sink.decide_and_commit(CommandEnvelope {
            command_id: format!("mcp:send_to_user:{}", random_hex(16)),
            thread_id: thread_id.clone(),
            command: OrchestrationCommand {
                command_type: "mcp.send-to-user".into(),
                fields,
            },
            occurred_at: format_unix_secs_rfc3339(unix_now_secs()),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })?;
        self.publish_thread_commit(&result, thread_id, false);
        Ok(())
    }

    pub fn dispatch_command(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.dispatch_with_receipt(payload)
            .map(|(result, _)| result)
    }

    pub(crate) fn dispatch_with_resolved_model(
        &self,
        payload: &Value,
    ) -> Result<Value, GatewayError> {
        self.dispatch_with_trust(payload, CommandSource::ResolvedModel, false)
            .map(|(result, _)| result)
    }

    pub(crate) fn dispatch_internal_command(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.dispatch_with_trust(payload, CommandSource::Internal, false)
            .map(|(result, _)| result)
    }

    pub(crate) fn dispatch_with_receipt(
        &self,
        payload: &Value,
    ) -> Result<(Value, bool), GatewayError> {
        self.dispatch_with_trust(payload, CommandSource::Client, false)
    }

    fn dispatch_with_trust(
        &self,
        payload: &Value,
        source: CommandSource,
        allow_initial_defer: bool,
    ) -> Result<(Value, bool), GatewayError> {
        self.dispatch_checked(payload, source, allow_initial_defer, &|| true)
    }

    fn dispatch_checked(
        &self,
        payload: &Value,
        source: CommandSource,
        allow_initial_defer: bool,
        authorized: &dyn Fn() -> bool,
    ) -> Result<(Value, bool), GatewayError> {
        let mut cmd = decode_with_trust(
            payload,
            &format_unix_secs_rfc3339(unix_now_secs()),
            source,
            allow_initial_defer,
        )?;
        if cmd.command.command_type == "delegated_task.request" {
            let settings = crate::provider_option_sanitizer::selection_settings(self.home_dir());
            let instance = required_str(&cmd.command.fields["modelSelection"], "instanceId")?;
            let driver = crate::workspace_roots::resolve_driver_kind(&settings, &instance);
            cmd.command.fields.insert("driver".into(), json!(driver));
        }
        // Decoding thread.create inserts a default selection even when omitted.
        let explicit_model =
            source == CommandSource::Client && payload.get("modelSelection").is_some();
        let admission = options::prepare(self, &mut cmd, explicit_model);
        let rollback = (cmd.command.command_type == "checkpoint.rollback" && admission.is_ok())
            .then(|| self.sink.prepare_rollback(cmd.clone()));
        let tid = cmd.thread_id.clone();
        let question_claim = if cmd.command.command_type == "runtime-request.respond" {
            Some(self.claim_message_attachments(&tid, &mut cmd))
        } else {
            None
        };
        let _serial = self.mutations.lock();
        let preflight = admission
            .and_then(|guard| guard.verify(self, &cmd))
            .and_then(|()| match cmd.command.command_type.as_str() {
                "queued-message.promote-to-steer" => {
                    let target = required_str(payload, "targetRunId")?;
                    self.provider
                        .get()
                        .filter(|p| p.can_steer(&cmd.thread_id, &target))
                        .map(|_| ())
                        .ok_or_else(|| bad("no local provider turn for steering"))
                }
                "subagent.stop" => self.check_delegated_stop(&mut cmd),
                "delegated_task.request" => {
                    self.check_delegation(&cmd.command.fields["modelSelection"])
                }
                _ => Ok(()),
            });
        // A completed command can be replayed after the provider has gone away.
        if let Err(reason) = preflight
            && !self.command_recorded(&cmd.command_id)?
        {
            return Err(reason);
        }
        let deleted = cmd.command.command_type == "thread.delete";
        // Catalog admission and waiting for the mutation lock can outlive a Direct grant.
        if !authorized() {
            return Err(bad("Delegation authorization expired"));
        }
        let claimed = match question_claim {
            // The winning submission may already have released its temporary uploads.
            Some(Err(_)) if self.command_recorded(&cmd.command_id)? => None,
            Some(result) => result?,
            None => self.claim_message_attachments(&tid, &mut cmd)?,
        };
        let created = self.allocate_scratch_folder(&tid, payload, &mut cmd)?;
        let result = match rollback {
            Some(commit) => commit(),
            None => self.sink.decide_and_commit(cmd),
        };
        if let Some(path) = created
            && !result.as_ref().is_ok_and(|r| r.committed)
        {
            let _ = std::fs::remove_dir(path);
        }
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
        Ok((
            json!({"sequence":result.result_sequence.as_i64()}),
            result.committed,
        ))
    }

    fn command_recorded(&self, id: &str) -> Result<bool, GatewayError> {
        self.sqlite
            .read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1)",
                    [id],
                    |r| r.get(0),
                )?)
            })
            .map_err(|e| bad(e.to_string()))
    }

    fn claim_message_attachments(
        &self,
        tid: &str,
        cmd: &mut CommandEnvelope,
    ) -> Result<Option<crate::attachments::ClaimedAttachments>, GatewayError> {
        let ty = cmd.command.command_type.as_str();
        let has_attachments = match ty {
            "runtime-request.respond" => {
                cmd.command.fields.remove("questionAttachmentReferences");
                cmd.command.fields.contains_key("attachmentsByQuestionId")
            }
            "thread.create" => cmd
                .command
                .fields
                .get("initialMessage")
                .and_then(|m| m.get("attachments"))
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "message.dispatch" | "queued-run.edit" => cmd
                .command
                .fields
                .get("attachments")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            _ => false,
        };
        if !has_attachments || self.command_recorded(&cmd.command_id)? {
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
        if ty == "runtime-request.respond" {
            return question_attachments::claim(store, tid, &mut cmd.command.fields, &existing);
        }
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
        &self,
        result: &coop_server_runtime::event_sink::CommitCommandResult,
        tid: String,
        deleted: bool,
    ) {
        self.observe_limit_recovery(result);
        let sequence = result.result_sequence.as_i64();
        let previous = self.seq.fetch_max(sequence as u64, Ordering::AcqRel);
        if result.committed && !result.events.is_empty() && self.events_tx.receiver_count() > 0 {
            if previous >= sequence as u64
                || result
                    .events
                    .iter()
                    .any(|ev| ev.event.base.thread_id != tid)
            {
                let _ = self.events_tx.send(json!({"kind":"snapshot-required"}));
                return;
            }
            let update = if deleted {
                let archived = result
                    .events
                    .iter()
                    .find(|event| {
                        event.event.event_type == "thread.deleted"
                            && event.event.base.thread_id == tid
                    })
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
