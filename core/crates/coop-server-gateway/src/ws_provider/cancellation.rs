//! Only the local, ownership-checked MCP delegate can enter this cancellation path.
use super::*;

struct ThreadModes {
    target_rm: String,
    target_json_rm: Option<String>,
    target_im: String,
    target_json_im: Option<String>,
    caller_rm: String,
    caller_json_rm: Option<String>,
    caller_im: String,
    caller_json_im: Option<String>,
}

fn caller_mode_rank(mode: &str) -> u8 {
    match mode {
        "approval-required" => 0,
        "auto-accept-edits" => 1,
        "auto" => 2,
        "full-access" => 3,
        _ => 0,
    }
}

fn target_mode_rank(mode: &str) -> u8 {
    match mode {
        "approval-required" => 0,
        "auto-accept-edits" => 1,
        "auto" => 2,
        "full-access" => 3,
        _ => u8::MAX,
    }
}

impl ShellStore {
    fn verify_delegated_cancel_access(
        &self,
        caller_thread: &str,
        thread: &str,
    ) -> Result<(), GatewayError> {
        let modes = self
            .sqlite
            .read(|db| {
                Ok(db
                    .query_row(
                        "SELECT t.runtime_mode, json_extract(t.payload_json, '$.runtimeMode'),
                                t.interaction_mode, json_extract(t.payload_json, '$.interactionMode'),
                                c.runtime_mode, json_extract(c.payload_json, '$.runtimeMode'),
                                c.interaction_mode, json_extract(c.payload_json, '$.interactionMode')
                         FROM orchestration_v2_projection_threads c
                         JOIN orchestration_v2_projection_threads t ON t.thread_id = ?2
                         WHERE c.thread_id = ?1
                           AND c.thread_id <> t.thread_id
                           AND c.project_id = t.project_id
                           AND c.deleted_at IS NULL AND c.archived_at IS NULL
                           AND t.deleted_at IS NULL AND t.archived_at IS NULL
                           AND EXISTS (
                               SELECT 1 FROM orchestration_v2_projection_runs r
                               WHERE r.thread_id = c.thread_id
                                 AND r.status IN ('starting','running','waiting','preparing')
                           )",
                        (caller_thread, thread),
                        |r| {
                            Ok(ThreadModes {
                                target_rm: r.get(0)?,
                                target_json_rm: r.get(1)?,
                                target_im: r.get(2)?,
                                target_json_im: r.get(3)?,
                                caller_rm: r.get(4)?,
                                caller_json_rm: r.get(5)?,
                                caller_im: r.get(6)?,
                                caller_json_im: r.get(7)?,
                            })
                        },
                    )
                    .optional()?)
            })
            .map_err(internal)?;
        let Some(m) = modes else {
            return Err(GatewayError::Forbidden {
                reason: "Caller is not authorized to cancel this delegated thread.".into(),
            });
        };
        let target_rank = target_mode_rank(&m.target_rm)
            .max(m.target_json_rm.as_deref().map_or(0, target_mode_rank));
        let caller_rank = match m.caller_json_rm.as_deref() {
            Some(json_rm) => caller_mode_rank(&m.caller_rm).min(caller_mode_rank(json_rm)),
            None => caller_mode_rank(&m.caller_rm),
        };
        let caller_plan = m.caller_im == "plan" || m.caller_json_im.as_deref() == Some("plan");
        let target_non_plan =
            m.target_im != "plan" || m.target_json_im.as_deref().is_some_and(|v| v != "plan");
        if target_rank > caller_rank || (caller_plan && target_non_plan) {
            return Err(GatewayError::Forbidden {
                reason: "Target thread exceeds caller permissions.".into(),
            });
        }
        Ok(())
    }

    pub(crate) fn cancel_delegated_run(
        &self,
        caller_thread: &str,
        thread: &str,
        command_id: String,
        command: coop_contracts::OrchestrationCommand,
    ) -> Result<bool, GatewayError> {
        let _serial = self.mutations.lock();
        self.verify_delegated_cancel_access(caller_thread, thread)?;
        if !command_id.starts_with("task-cancel:") {
            return Err(GatewayError::BadRequest {
                reason: "Invalid task cancellation command id.".into(),
            });
        }
        let result = self
            .sink
            .decide_agent_cancellation(coop_orchestrator::CommandEnvelope {
                command_id,
                thread_id: thread.into(),
                command,
                occurred_at: format_unix_secs_rfc3339(unix_now_secs()),
                existing_receipt: None,
                max_runtime_mode_ceiling: None,
                parent_read_only: false,
            })
            .map_err(internal)?;
        self.publish_thread_commit(&result, thread.to_owned(), false);
        self.after_commit(&result);
        Ok(result.committed)
    }
}
