use super::*;
use crate::GatewayError;
use coop_mcp::registry::sha256_hex;
use std::collections::HashSet;

const MAX_NODES: usize = 1024;

#[derive(PartialEq)]
struct Target {
    parent: String,
    task: String,
    thread: String,
    queued: Vec<String>,
    active: Option<String>,
    status: String,
    runtime_mode: String,
    interaction_mode: String,
    has_delivery: bool,
    disposed: bool,
}

enum ReplayState {
    Done(Value),
    Partial(Vec<String>),
    Fresh,
}

fn short_hash(parts: &[&str]) -> String {
    sha256_hex(&json!(parts).to_string())
        .chars()
        .take(32)
        .collect()
}

fn plan(shell: &ShellStore, parent: &str, id: &str) -> Result<Vec<Target>, McpError> {
    let mut seen = HashSet::from([parent.to_owned()]);
    let mut stack = vec![(parent.to_owned(), id.to_owned())];
    let mut targets = Vec::new();
    while let Some((parent, task)) = stack.pop() {
        let edge = owned(shell, &parent, &task)?;
        let tid = required(&edge, "childThreadId")?;
        if tid.trim() != tid || !seen.insert(tid.to_owned()) {
            return Err(invalid("Invalid or cyclic delegation tree."));
        }
        let ((runtime_mode, interaction_mode), runs, children) = shell
            .sqlite()
            .read(|db| {
                let modes = db.query_row(
                    "SELECT COALESCE(json_extract(t.payload_json,'$.runtimeMode'), t.runtime_mode),
                            COALESCE(json_extract(t.payload_json,'$.interactionMode'), t.interaction_mode)
                     FROM orchestration_v2_projection_threads t
                     JOIN orchestration_v2_projection_threads p ON p.thread_id=?2 AND p.project_id=t.project_id
                     WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL
                       AND p.deleted_at IS NULL AND p.archived_at IS NULL",
                    (tid, &parent),
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )?;
                let mut runs = db.prepare(
                    "SELECT r.run_id,r.status,json_extract(r.payload_json,'$.delegatedTaskId')
                     FROM orchestration_v2_projection_runs r
                     JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id
                     JOIN orchestration_v2_projection_threads p ON p.thread_id=?3 AND p.project_id=t.project_id
                     WHERE r.thread_id=?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL
                       AND p.deleted_at IS NULL AND p.archived_at IS NULL
                       AND (r.status NOT IN ('completed','failed','interrupted','cancelled','rolled_back')
                        OR json_extract(r.payload_json,'$.delegatedTaskId')=?2) ORDER BY r.ordinal DESC",
                )?;
                let runs = runs
                    .query_map((tid, &task, &parent), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut children = db.prepare(
                    "SELECT s.subagent_id,r.run_id FROM orchestration_v2_projection_subagents s
                 LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=s.thread_id
                    AND r.run_id=s.run_id AND json_extract(r.payload_json,'$.delegatedTaskId')=?2
                 WHERE s.thread_id=?1 AND s.origin='app_owned'
                 AND (r.run_id IS NOT NULL OR s.status IN ('pending','running','waiting'))
                 ORDER BY s.subagent_id LIMIT ?3",
                )?;
                let children = children
                    .query_map((tid, &task, MAX_NODES), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((modes, runs, children))
            })
            .map_err(|_| denied())?;
        if targets.len() + 1 + stack.len() + children.len() > MAX_NODES {
            return Err(invalid("Delegation tree too large to cancel safely."));
        }
        // Walk through completed intermediates as their own children can still be running.
        for (child, owner) in children {
            if owner.is_none() {
                return Err(invalid("Cannot cancel unrelated delegated work."));
            }
            stack.push((tid.to_owned(), child));
        }
        let status = runs.first().ok_or_else(denied)?.1.clone();
        let has_delivery = edge["runId"].as_str().is_some_and(|s| !s.is_empty())
            && edge["parentNodeId"].as_str().is_some_and(|s| !s.is_empty())
            && edge["driver"].as_str().is_some_and(|s| !s.is_empty())
            && edge["providerInstanceId"]
                .as_str()
                .is_some_and(|s| !s.is_empty());
        let disposed = edge["completionDelivery"]["state"] == "disposed";
        let mut target = Target {
            parent,
            task,
            thread: tid.to_owned(),
            queued: Vec::new(),
            active: None,
            status,
            runtime_mode,
            interaction_mode,
            has_delivery,
            disposed,
        };
        for (run, state, owner) in runs {
            if owner.as_ref() != Some(&target.task) {
                return Err(invalid("Cannot cancel a task with other pending work."));
            }
            match state.as_str() {
                "queued" => target.queued.push(run),
                "starting" | "preparing" | "running" | "waiting" if target.active.is_none() => {
                    target.active = Some(run);
                }
                "completed" | "failed" | "interrupted" | "cancelled" | "rolled_back" => {}
                _ => return Err(denied()),
            }
        }
        targets.push(target);
    }
    targets.reverse();
    Ok(targets)
}

fn inspect_replay(
    shell: &ShellStore,
    parent: &str,
    id: &str,
    key: &str,
) -> Result<ReplayState, McpError> {
    let root_dispose = format!("task-cancel:{key}:dispose:root");
    let stop_prefix = format!("task-cancel:{key}:stop:*");
    let queued_prefix = format!("task-cancel:{key}:queued:*");
    let (receipt, stopped) = shell
        .sqlite()
        .read(|db| {
            let receipt = db
                .query_row(
                    "SELECT r.status,
                            json_extract(e.payload_json, '$.id'),
                            json_extract(e.payload_json, '$.status')
                     FROM orchestration_command_receipts r
                     LEFT JOIN orchestration_events e
                       ON e.command_id = r.command_id
                      AND e.stream_id = r.aggregate_id
                      AND e.event_type = 'subagent.updated'
                     WHERE r.command_id = ?1 AND r.aggregate_id = ?2
                     LIMIT 1",
                    (&root_dispose, parent),
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional()?;
            let mut stmt = db.prepare(
                "SELECT json_extract(payload_json, '$.delegatedTaskId')
                 FROM orchestration_events
                 WHERE (command_id GLOB ?1 OR command_id GLOB ?2)
                   AND event_type = 'run.updated'
                   AND json_extract(payload_json, '$.delegatedTaskId') IS NOT NULL
                 ORDER BY sequence ASC",
            )?;
            let stopped = stmt
                .query_map((&stop_prefix, &queued_prefix), |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((receipt, stopped))
        })
        .map_err(|_| denied())?;
    let mut deduped = Vec::new();
    let mut seen = HashSet::new();
    for task_id in stopped {
        if seen.insert(task_id.clone()) {
            deduped.push(task_id);
        }
    }
    if let Some((receipt_status, recorded_task, recorded_status)) = receipt {
        if receipt_status != "accepted" || recorded_task.as_deref() != Some(id) {
            return Err(invalid("clientRequestId already used for another task."));
        }
        if !deduped.is_empty() {
            let descendants: Vec<&str> = deduped
                .iter()
                .map(String::as_str)
                .filter(|task_id| *task_id != id)
                .collect();
            return Ok(ReplayState::Done(json!({
                "taskId": id,
                "status": "cancel_requested",
                "cancelledDescendantTaskIds": descendants
            })));
        }
        if let Some(state) = recorded_status
            .as_deref()
            .filter(|s| matches!(*s, "completed" | "failed" | "cancelled" | "interrupted"))
        {
            return Ok(ReplayState::Done(json!({
                "taskId": id,
                "status": state,
                "cancelledDescendantTaskIds": []
            })));
        }
        return Ok(ReplayState::Partial(deduped));
    }
    if !deduped.is_empty() {
        if deduped.iter().any(|task_id| task_id == id) {
            let descendants: Vec<&str> = deduped
                .iter()
                .map(String::as_str)
                .filter(|task_id| *task_id != id)
                .collect();
            return Ok(ReplayState::Done(json!({
                "taskId": id,
                "status": "cancel_requested",
                "cancelledDescendantTaskIds": descendants
            })));
        }
        return Ok(ReplayState::Partial(deduped));
    }
    Ok(ReplayState::Fresh)
}

impl Target {
    fn dispose(&self, shell: &ShellStore, command_id: String) -> Result<(), McpError> {
        shell
            .dispatch_command(&json!({
                "type": "delegated_task.completion-delivery.dispose",
                "commandId": command_id,
                "parentThreadId": self.parent,
                "taskId": self.task,
            }))
            .map(|_| ())
            .map_err(|_| invalid("Cannot cancel this task."))
    }

    fn stop(
        &self,
        shell: &ShellStore,
        caller_thread: &str,
        run: &str,
        reason: Option<&str>,
        command_id: String,
    ) -> Result<(), McpError> {
        let active = self.active.as_deref() == Some(run);
        let mut fields = serde_json::Map::from_iter([
            ("runId".into(), json!(run)),
            ("parentThreadId".into(), json!(self.parent)),
            ("taskId".into(), json!(self.task)),
        ]);
        if active {
            fields.insert("holdQueue".into(), Value::Bool(true));
        }
        if let Some(reason) = reason {
            fields.insert("reason".into(), json!(reason));
        }
        shell
            .cancel_delegated_run(
                caller_thread,
                &self.thread,
                command_id,
                coop_contracts::OrchestrationCommand {
                    command_type: if active {
                        "run.interrupt"
                    } else {
                        "queued-run.cancel"
                    }
                    .into(),
                    fields,
                },
            )
            .map(|_| ())
            .map_err(|err| match err {
                GatewayError::Forbidden { .. } => denied(),
                _ => invalid("Cannot cancel this task."),
            })
    }
}

pub(in crate::mcp_tools::tk_orchestrator) async fn subtree(
    services: &Services,
    scope: &McpInvocationScope,
    args: &Value,
) -> ResultValue {
    let shell = services.shell.as_deref().ok_or_else(denied)?;
    let caller = scope.thread.as_ref().ok_or_else(denied)?;
    let id = required(args, "taskId")?;
    let reason = args
        .get("reason")
        .map(|v| {
            v.as_str()
                .filter(|s| s.chars().count() <= 2_000)
                .map(str::trim)
                .ok_or_else(|| invalid("Invalid task cancellation reason."))
        })
        .transpose()?
        .filter(|s| !s.is_empty());
    let client_request_id = args
        .get("clientRequestId")
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 256)
                .ok_or_else(|| invalid("Invalid clientRequestId."))
        })
        .transpose()?;
    owned(shell, &caller.thread_id, id)?;
    let request_key = client_request_id
        .map(|req| short_hash(&[scope.session_key(), &caller.thread_id, req]));
    let mut partial = Vec::new();
    if let Some(key) = request_key.as_deref() {
        match inspect_replay(shell, &caller.thread_id, id, key)? {
            ReplayState::Done(result) => return Ok(result),
            ReplayState::Partial(previous) => partial = previous,
            ReplayState::Fresh => {}
        }
    }
    let targets = plan(shell, &caller.thread_id, id)?;
    if partial
        .iter()
        .any(|task_id| !targets.iter().any(|target| target.task == *task_id))
    {
        return Err(invalid("clientRequestId already used for another task."));
    }
    for target in &targets {
        services
            .require_writes_thread(scope, &target.thread)
            .await?;
    }
    // Permissions are asynchronous. Reject any change to the plan before the first write.
    live_run(shell, caller)?;
    if targets != plan(shell, &caller.thread_id, id)? {
        return Err(invalid("Delegated work changed during cancellation."));
    }
    let mut descendants = Vec::new();
    let mut status = "cancel_requested";
    for target in &targets {
        let is_root = target.task == id;
        if target.has_delivery && (!target.disposed || (is_root && request_key.is_some())) {
            let dispose_id = match request_key.as_deref() {
                Some(key) if is_root => format!("task-cancel:{key}:dispose:root"),
                Some(key) => format!(
                    "task-cancel:{key}:dispose:{}",
                    short_hash(&[key, &target.parent, &target.task])
                ),
                None => format!("task-cancel:dispose:{}", random_hex(16)),
            };
            target.dispose(shell, dispose_id)?;
        }
        if target.active.is_none() && target.queued.is_empty() {
            if !is_root && partial.iter().any(|prev| prev == &target.task) {
                descendants.push(target.task.as_str());
            }
            if is_root && descendants.is_empty() {
                status = match target.status.as_str() {
                    "rolled_back" => "cancelled",
                    state => state,
                };
            }
            continue;
        }
        for run in target.queued.iter().chain(target.active.iter()) {
            let active = target.active.as_deref() == Some(run.as_str());
            let stop_id = match request_key.as_deref() {
                Some(key) if active => format!(
                    "task-cancel:{key}:stop:{}",
                    short_hash(&[key, &target.thread, &target.task])
                ),
                Some(key) => format!(
                    "task-cancel:{key}:queued:{}",
                    short_hash(&[key, &target.thread, &target.task, run])
                ),
                None => format!("task-cancel:{}", random_hex(16)),
            };
            target.stop(shell, &caller.thread_id, run, reason, stop_id)?;
        }
        if !is_root {
            descendants.push(target.task.as_str());
        }
    }
    Ok(json!({"taskId":id,"status":status,"cancelledDescendantTaskIds":descendants}))
}
