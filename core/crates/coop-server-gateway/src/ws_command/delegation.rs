//! Public delegation commands use the parent as their aggregate.
use super::*;

// Public WS commands and synchronous MCP dispatch share decode(). Only a server-resolved
// preset may supply identity, restrictions, budget and preloaded tool groups.
thread_local! {
    static PRESET_COMMAND: std::cell::Cell<Option<String>> = const { std::cell::Cell::new(None) };
}

struct PresetGuard(Option<String>);

impl Drop for PresetGuard {
    fn drop(&mut self) {
        PRESET_COMMAND.set(self.0.take());
    }
}

impl ShellStore {
    pub(crate) fn dispatch_delegation(&self, cmd: &Value) -> Result<Value, GatewayError> {
        self.dispatch_delegation_checked(cmd, &|| true)
    }

    pub(crate) fn dispatch_delegation_checked(
        &self,
        cmd: &Value,
        authorized: &dyn Fn() -> bool,
    ) -> Result<Value, GatewayError> {
        let key = required_str(cmd, "commandId")?;
        let _guard = PresetGuard(PRESET_COMMAND.replace(Some(key)));
        self.dispatch_checked(cmd, CommandSource::ResolvedModel, false, authorized)
            .map(|(result, _)| result)
    }

    pub(super) fn check_delegated_stop(
        &self,
        cmd: &mut CommandEnvelope,
    ) -> Result<(), GatewayError> {
        use rusqlite::OptionalExtension;
        let f = &mut cmd.command.fields;
        let bound=self.sqlite.read(|db|Ok(db.query_row(
            "SELECT r.thread_id,r.run_id FROM orchestration_v2_projection_subagents s
              JOIN orchestration_v2_projection_runs r ON r.thread_id=s.child_thread_id
              JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id AND t.deleted_at IS NULL
              WHERE s.thread_id=?1 AND s.run_id=?2 AND s.subagent_id=?3 AND s.origin='app_owned'
              AND json_extract(t.payload_json,'$.lineage.parentThreadId')=s.thread_id
              AND json_extract(t.payload_json,'$.lineage.relationshipToParent')='subagent'
              AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
              AND r.status IN ('starting','running','waiting')",
            (&cmd.thread_id,f["runId"].as_str(),f["subagentId"].as_str()),|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?))
            .map_err(|_|bad("cannot resolve bound child"))?;
        if let Some((thread, run)) = bound {
            if self
                .provider
                .get()
                .is_some_and(|p| p.live_driver(&thread, &run).is_some())
            {
                f.insert("executorRunId".into(), json!(run));
            }
            f.insert("childThreadId".into(), json!(thread));
        }
        Ok(())
    }

    pub(super) fn interrupt_delegated_stop(
        &self,
        result: &coop_server_runtime::event_sink::CommitCommandResult,
    ) {
        if !result.committed {
            return;
        }
        for row in &result.events {
            let p = &row.event.payload;
            if row.event.event_type == "subagent.updated"
                && p["origin"] == "app_owned"
                && matches!(
                    p["status"].as_str(),
                    Some("running" | "pending" | "waiting")
                )
                && let (Some(child), Some(run), Some(provider)) = (
                    p["childThreadId"].as_str(),
                    p["cancelledRunId"].as_str(),
                    self.provider.get(),
                )
            {
                provider.interrupt(child, run);
            }
        }
    }

    pub(crate) fn supports_delegation(&self, instance: &str, options: &Value) -> bool {
        self.provider
            .get()
            .is_some_and(|p| p.supports_delegation(instance, options))
    }

    pub(crate) fn check_delegation(&self, selection: &Value) -> Result<(), GatewayError> {
        let instance = required_str(selection, "instanceId")?;
        if let Some(provider) = self.provider.get() {
            provider.validate_delegation(&instance, &selection["options"]).map_err(bad)?;
        }
        Ok(())
    }
    pub(crate) fn dispatch_parent_review(
        &self,
        parent: &str,
        args: &Value,
    ) -> Result<Value, GatewayError> {
        let _serial = self.mutations.lock();
        let thread_id = required_str(args, "threadId")?;
        let mut fields = serde_json::Map::new();
        for k in ["action", "requestId"] {
            fields.insert(k.to_string(), json!(required_str(args, k)?));
        }
        if args.get("reason").is_some() {
            fields.insert("reason".to_string(), json!(required_str(args, "reason")?));
        }
        fields.insert("parentThreadId".to_string(), json!(parent));
        let result = self
            .sink
            .decide_and_commit(CommandEnvelope {
                command_id: format!("review:{}", random_hex(16)),
                thread_id: thread_id.clone(),
                command: OrchestrationCommand {
                    command_type: "runtime-request.parent-respond".into(),
                    fields,
                },
                occurred_at: format_unix_secs_rfc3339(unix_now_secs()),
                existing_receipt: None,
                max_runtime_mode_ceiling: None,
                parent_read_only: false,
            })
            .map_err(|_| bad("parent review refused"))?;
        self.publish_thread_commit(&result, thread_id, false);
        self.after_commit(&result);
        let request = result
            .events
            .iter()
            .find(|e| e.event.event_type == "runtime-request.updated")
            .ok_or_else(|| bad("missing review event"))?;
        let p = &request.event.payload;
        Ok(if p["parentReview"]["status"] == "escalated" {
            json!({"action":"escalate","reason":p["parentReview"]["escalatedReason"]})
        } else {
            json!({"action":args["action"]})
        })
    }
}

pub(super) fn decode(payload: &Value, now: &str) -> Result<CommandEnvelope, GatewayError> {
    let ty = required_str(payload, "type")?;
    let aggregate = if ty.starts_with("delegated_task.") {
        "parentThreadId"
    } else {
        "threadId"
    };
    let mut fields = serde_json::Map::new();
    let mut take = |key: &str| -> Result<(), GatewayError> {
        fields.insert(key.to_string(), json!(required_str(payload, key)?));
        Ok(())
    };
    let option = |key: &str, accepted: &[&str]| -> Result<(), GatewayError> {
        if payload
            .get(key)
            .is_some_and(|v| !v.as_str().is_some_and(|s| accepted.contains(&s)))
        {
            return Err(bad(format!("invalid {key}")));
        }
        Ok(())
    };
    let optional: &[&str] = match ty.as_str() {
        "delegated_task.request" => {
            for k in [
                "parentRunId",
                "parentNodeId",
                "task",
                "createdBy",
                "creationSource",
                "runtimeMode",
                "interactionMode",
            ] {
                take(k)?;
            }
            option("createdBy", &["user", "agent", "system"])?;
            option(
                "creationSource",
                &["web", "mobile", "mcp", "provider", "server"],
            )?;
            option(
                "runtimeMode",
                &[
                    "approval-required",
                    "auto-accept-edits",
                    "auto",
                    "full-access",
                ],
            )?;
            option("interactionMode", &["default", "plan"])?;
            option("completionWake", &["always", "settled_only", "never"])?;
            option("approvalDelegation", &["user", "parent"])?;

            if payload.get("title").is_some() {
                take("title")?;
            }
            model_selection(&payload["modelSelection"])?;
            super::queue::validate_strategy(payload)?;
            if payload.get("createdAt").is_some() {
                take("createdAt")?;
            }
            &[
                "modelSelection",
                "workspaceStrategy",
                "allowedPaths",
                "approvalDelegation",
                "completionWake",
            ]
        }
        "delegated_task.wake-policy" => {
            take("taskId")?;
            take("completionWake")?;
            option("completionWake", &["always", "settled_only", "never"])?;
            &[]
        }
        "delegated_task.completion-delivery.acknowledge" => {
            take("taskId")?;
            if payload.get("observedByRunId") != Some(&Value::Null) {
                take("observedByRunId")?;
            }
            &["observedByRunId"]
        }
        "delegated_task.completion-delivery.dispose" => {
            take("taskId")?;
            &[]
        }
        "subagent.stop" => {
            take("runId")?;
            take("subagentId")?;
            &[]
        }
        "runtime-request.respond" => {
            take("requestId")?;
            option(
                "decision",
                &[
                    "accept",
                    "acceptForSession",
                    "acceptAlways",
                    "decline",
                    "cancel",
                ],
            )?;
            if payload.get("feedback").is_some() {
                take("feedback")?;
            }
            for k in ["answers", "attachmentsByQuestionId"] {
                if payload.get(k).is_some_and(|v| !v.is_object()) {
                    return Err(bad(format!("invalid {k}")));
                }
            }
            if payload.get("decision").is_none() && payload.get("answers").is_none() {
                return Err(bad("missing runtime response"));
            }
            &["decision", "answers", "attachmentsByQuestionId", "expectedRequestKind"]
        }
        "runtime-request.parent-review.takeover" | "thread.user-input.dismiss" => {
            take("requestId")?;
            &[]
        }
        _ => return Err(bad("unknown delegation command")),
    };
    if ty == "delegated_task.request"
        && let Some(key) = preset_field(payload)
    {
        let id = required_str(payload, "commandId")?;
        if PRESET_COMMAND.take().as_deref() != Some(id.as_str()) {
            return Err(bad(format!("{key} requires internal delegation")));
        }
        copy_preset(payload, &mut fields);
    }
    for &k in optional {
        if let Some(v) = payload.get(k) {
            fields.insert(k.to_string(), v.clone());
        }
    }
    let max_runtime_mode_ceiling = if matches!(
        ty.as_str(),
        "runtime-request.respond" | "delegated_task.request"
    ) {
        payload
            .get("maxRuntimeModeCeiling")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| bad("invalid mode ceiling"))?
    } else {
        None
    };
    Ok(CommandEnvelope {
        command_id: required_str(payload, "commandId")?,
        thread_id: required_str(payload, aggregate)?,
        command: OrchestrationCommand {
            command_type: ty,
            fields,
        },
        occurred_at: now.to_string(),
        existing_receipt: None,
        max_runtime_mode_ceiling,
        parent_read_only: false,
    })
}
