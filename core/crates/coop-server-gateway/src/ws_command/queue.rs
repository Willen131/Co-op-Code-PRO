//! Decode queue controls without forwarding arbitrary orchestration fields.
use super::*;

#[cfg(test)]
#[path = "queue_tests.rs"]
mod queue_tests;

impl ShellStore {
    pub(in crate::ws_rpc_shell_store) fn start_restart(&self, tid: &str, target: &str) {
        let id=self.sqlite.read(|db|Ok(db.query_row("SELECT (SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status='queued' AND json_extract(payload_json,'$.restartTargetRunId')=?2 ORDER BY ordinal LIMIT 1)",(tid,target),|r|r.get::<_,Option<String>>(0))?));
        if let Ok(Some(id)) = id {
            self.commit_queue_followup(
                tid,
                format!("restart:{id}"),
                "queued-run.start",
                serde_json::Map::from_iter([("runId".into(), json!(id))]),
            );
        }
    }
    pub(crate) fn start_reserved_wake(&self, tid: &str, id: &str) {
        let mut fields = serde_json::Map::new();
        fields.insert("messageId".into(), json!(id));
        fields.insert("reservedWake".into(), json!(true));
        fields.insert("dispatchMode".into(), json!({"type":"queue_after_active"}));
        self.commit_queue_followup(tid, format!("wake:{id}"), "message.dispatch", fields);
    }

    pub(in crate::ws_rpc_shell_store) fn promote_ready_steers(&self, tid: &str, target: &str) {
        let queued = self.sqlite.read(|db| {
            let mut statement = db.prepare(
                "SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1
                 AND status='queued' AND json_extract(payload_json,'$.steerWhenReadyRunId')=?2
                 ORDER BY COALESCE(json_extract(payload_json,'$.queuePosition'),ordinal),ordinal",
            )?;
            Ok(statement
                .query_map((tid, target), |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        });
        let Ok(queued) = queued else {
            return;
        };
        for id in queued {
            let mut fields = serde_json::Map::new();
            fields.insert("targetRunId".into(), json!(target));
            fields.insert("queuedRunId".into(), json!(id));
            fields.insert("whenReady".into(), json!(true));
            self.commit_queue_followup(
                tid,
                format!("steer-when-ready:{id}"),
                "queued-message.promote-to-steer",
                fields,
            );
        }
    }

    // Called with shell mutations serialized after the provider's terminal event commits.
    pub(in crate::ws_rpc_shell_store) fn start_after_completion(&self, tid: &str, run: &str) {
        // Install the wake before reading the durable barrier. A capture can
        // finish between the run commit and this observer on another worker.
        let provider = self.provider.get();
        if let (Some(executor), Some(weak)) = (provider, self.self_weak.get().cloned()) {
            executor.on_checkpoint_settled(move |thread, run| {
                if let Some(shell) = weak.upgrade() {
                    let _serial = shell.mutations.lock();
                    shell.start_after_completion(thread, run);
                }
            });
        }
        let ready = self.sqlite.read(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
                   WHERE thread_id=?1 AND status='queued' AND coalesce(json_extract(payload_json,'$.queueHeld'),0)=0),
                 EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox o
                   WHERE o.thread_id=?1 AND o.status IN ('pending','running') AND o.effect_type='checkpoint.capture'
                     AND json_valid(o.payload_json) AND json_extract(o.payload_json,'$.runId')=?2)",
                (tid, run), |r| Ok((r.get::<_,bool>(0)?, r.get::<_,bool>(1)?)),
            )?)
        });
        let Ok((true, pending)) = ready else {
            return;
        };
        // Standalone provider hosts without shell services rely on the same
        // barrier in the claim transaction, before any workspace mutation.
        if pending && (provider.is_none() || self.self_weak.get().is_some()) {
            return;
        }
        let mut fields = serde_json::Map::new();
        fields.insert("afterCompletedRunId".into(), json!(run));
        self.commit_queue_followup(tid, format!("resume-after:{run}"), "queue.resume", fields);
    }

    pub(in crate::ws_rpc_shell_store) fn commit_queue_followup(
        &self,
        tid: &str,
        command_id: String,
        ty: &str,
        fields: serde_json::Map<String, Value>,
    ) {
        let command = CommandEnvelope {
            command_id,
            thread_id: tid.into(),
            command: OrchestrationCommand {
                command_type: ty.into(),
                fields,
            },
            occurred_at: format_unix_secs_rfc3339(unix_now_secs()),
            existing_receipt: None,
            parent_read_only: false,
            max_runtime_mode_ceiling: None,
        };
        if let Err(err) = options::validate_followup(self, &command) {
            tracing::warn!(%err, "provider options rejected before queue handoff");
            return;
        }
        match self.sink.decide_and_commit(command) {
            Ok(result) if result.committed => {
                self.publish_thread_commit(&result, tid.to_owned(), false);
                self.after_commit(&result);
            }
            Ok(_) | Err(SqliteError::WriteRejected { .. }) => {}
            Err(err) => tracing::warn!(%err,"cannot advance provider queue"),
        }
    }
}

pub(super) fn validate_strategy(mode: &Value) -> Result<(), GatewayError> {
    let Some(strategy) = mode.get("workspaceStrategy") else {
        return Ok(());
    };
    if strategy.get("branch").is_some() {
        required_str(strategy, "branch")?;
    }
    match strategy["type"].as_str() {
        Some("root") => {}
        Some("existing_worktree") => {
            required_str(strategy, "worktreePath")?;
        }
        Some("worktree") => {
            required_str(strategy, "baseRef")?;
            if strategy
                .get("startFromOrigin")
                .is_some_and(|v| !v.is_boolean())
            {
                return Err(bad("invalid startFromOrigin"));
            }
        }
        _ => return Err(bad("invalid workspace strategy")),
    }
    Ok(())
}

pub(super) fn decode(payload: &Value, now: &str) -> Result<CommandEnvelope, GatewayError> {
    let ty = required_str(payload, "type")?;
    let mut fields = serde_json::Map::new();
    match ty.as_str() {
        "queue.resume" => {}
        "queued-message.promote-to-steer" => {
            for key in ["queuedRunId", "targetRunId"] {
                fields.insert(key.into(), json!(required_str(payload, key)?));
            }
            if fields["queuedRunId"] == fields["targetRunId"] {
                return Err(bad("invalid steer target"));
            }
        }
        "queued-run.start"
        | "prepared-run.progress"
        | "prepared-run.retry"
        | "prepared-run.release"
        | "prepared-run.fail" => {
            fields.insert("runId".into(), json!(required_str(payload, "runId")?));
            if ty == "prepared-run.progress" {
                if !matches!(payload["phase"].as_str(), Some("worktree" | "setup")) {
                    return Err(bad("invalid preparation phase"));
                }
                fields.insert("phase".into(), payload["phase"].clone());
            }
            if ty == "prepared-run.fail" {
                let failure = &payload["failure"];
                let bounded = |v: &Value, n| {
                    v.as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= n)
                };
                if !matches!(
                    failure["class"].as_str(),
                    Some(
                        "usage_limit"
                            | "provider_error"
                            | "transport_error"
                            | "permission_error"
                            | "validation_error"
                            | "unknown"
                    )
                ) || !bounded(&failure["message"], 4096)
                    || !failure
                        .get("code")
                        .is_some_and(|v| v.is_null() || bounded(v, 128))
                    || !failure
                        .get("retryable")
                        .is_some_and(|v| v.is_null() || v.is_boolean())
                    || !(failure["resetAt"].is_null() || bounded(&failure["resetAt"], 64))
                {
                    return Err(bad("invalid preparation failure"));
                }
                let mut value = failure.clone();
                if let Some(map) = value.as_object_mut() {
                    map.retain(|key, _| {
                        matches!(
                            key.as_str(),
                            "class" | "message" | "code" | "retryable" | "resetAt"
                        )
                    });
                }
                fields.insert("failure".into(), value);
            }
        }
        _ => return Err(bad("invalid queue command")),
    }
    Ok(CommandEnvelope {
        command_id: required_str(payload, "commandId")?,
        thread_id: required_str(payload, "threadId")?,
        command: OrchestrationCommand {
            command_type: ty,
            fields,
        },
        occurred_at: now.into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })
}
