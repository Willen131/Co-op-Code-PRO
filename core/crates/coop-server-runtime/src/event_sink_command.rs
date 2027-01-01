//! Read the command's working set under the same writer transaction as the receipt.
use coop_orchestrator::{CommandEnvelope, OrchestratorDecider, ThreadProjection};
use coop_sqlite::SqliteError;
use serde_json::{Value, json};

use super::{CommitCommandInput, OutboxCancelFilter};

pub(super) fn reject(reason: impl ToString) -> SqliteError {
    SqliteError::WriteRejected {
        reason: reason.to_string(),
    }
}

pub(super) fn decide(
    input: &mut CommitCommandInput,
    mut cmd: CommandEnvelope,
    state: &ThreadProjection,
    thread: &Value,
) -> Result<(), SqliteError> {
    let preset = super::commit_tx::delegation::preset::for_launch(&mut cmd, state)?;
    let f = &mut cmd.command.fields;
    let kind = cmd.command.command_type.as_str();
    if state.thread.is_read_only()
        && !preset.read_only
        && matches!(
            kind,
            "message.dispatch" | "thread.model-selection.set" | "thread.interaction-mode.set"
        )
    {
        return Err(reject("read-only thread"));
    }
    match kind {
        "message.dispatch" => {
            let mode = &f["dispatchMode"];
            let delivery = match mode["type"].as_str() {
                Some("steer_active") => Some("steer"),
                Some("restart_active") => Some("restart"),
                _ => f.get("deliveryIntent").and_then(Value::as_str),
            };
            if let Some(intent @ ("steer" | "restart")) = delivery
                && (mode["targetRunId"].is_string() || state.active_run().is_some())
            {
                let target = state
                    .active_run()
                    .filter(|r| {
                        matches!(r["status"].as_str(), Some("starting" | "running"))
                            && mode.get("targetRunId").is_none_or(|v| v == &r["id"])
                    })
                    .ok_or_else(|| reject("stale delivery target"))?;
                let has_attachments = f
                    .get("attachments")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty());
                let text_str = f["text"].as_str().unwrap_or("");
                if intent == "steer"
                    && (f.get("freshContext") == Some(&Value::Bool(true))
                        || f.get("modelSelection")
                            .is_some_and(|v| v["instanceId"] != target["providerInstanceId"])
                        || (text_str.trim().is_empty() && !has_attachments)
                        || text_str.trim_start().starts_with('/'))
                {
                    return Err(reject("Cannot steer this turn with this input"));
                }
                let key = if intent == "steer" {
                    "steerWhenReadyRunId"
                } else {
                    "restartTargetRunId"
                };
                f.insert(key.into(), target["id"].clone());
                f.insert("dispatchMode".into(), json!({"type":"queue_after_active"}));
            }
            if state.thread.archived_at.is_some() {
                return Err(reject("thread is archived"));
            }
            if state.active_run().is_some()
                && matches!(
                    f["dispatchMode"]["type"].as_str(),
                    Some("start_immediately" | "defer_start")
                )
            {
                return Err(reject("active run exists, use queue_after_active"));
            }
            if f["dispatchMode"]["type"] == "queue_after_active" && state.active_run().is_none() {
                f.insert("dispatchMode".into(), json!({"type":"start_immediately"}));
            }
        }
        "thread.delete" => {
            if let Some(archived) = &state.thread.archived_at {
                f.insert("archivedAt".into(), json!(archived));
            }
        }
        "queued-run.cancel" if input.actor_kind != "agent" && f.contains_key("taskId") => {
            // Only the agent path verified this delegation edge in the writer transaction.
            return Err(reject("unverified delegated cancellation"));
        }
        "thread.tag.set" => {
            let tag = f
                .get("tag")
                .and_then(Value::as_str)
                .ok_or_else(|| reject("missing tag"))?;
            if tag.starts_with("coop:preset:") || tag == "coop:read-only" {
                return Err(reject("This thread tag is managed by the server."));
            }
            let mut tags = state.thread.tags.clone();
            tags.retain(|v| v != tag);
            if f.get("tagged") == Some(&Value::Bool(true)) {
                tags.push(tag.to_owned());
            }
            f.insert("tags".into(), json!(tags));
        }
        "thread.metadata.update" => {
            if let Some(link) = f.get("linkedPullRequest")
                && !link.is_null()
                && link["projectId"] != thread["projectId"]
            {
                return Err(reject("pull request belongs to another project"));
            }
            for (expected, key) in [
                ("expectedBranch", "branch"),
                ("expectedWorktreePath", "worktreePath"),
            ] {
                if let Some(value) = f.remove(expected)
                    && value != thread[key]
                {
                    return Err(reject(format!("{key} has changed")));
                }
            }
        }
        "thread.visit" => {
            if let (Some(previous), Some(next)) = (
                &state.thread.last_visited_at,
                f.get("visitedAt").and_then(Value::as_str),
            ) && previous.as_str() > next
            {
                f.insert("visitedAt".into(), json!(previous));
            }
        }
        _ => {}
    }
    let outcome = OrchestratorDecider::decide(state, &cmd).map_err(reject)?;
    if outcome.events.is_empty() || !outcome.follow_ups.is_empty() {
        return Err(reject(format!("cannot apply {kind} in current state")));
    }
    let mut events = outcome.events;
    for event in events.iter_mut().filter(|e| e.event_type == "run.created") {
        preset.apply_run(&mut event.payload);
        if kind == "message.dispatch" {
            for key in ["steerFollowUpOfRunId", "steerFollowUpAfterRunOrdinal"] {
                if let Some(value) = cmd.command.fields.get(key) {
                    event.payload[key] = value.clone();
                }
            }
        }
    }
    input.events = events;
    input.effects = outcome.effects;
    if !outcome.cancel_effect_types.is_empty() {
        input.cancel_outbox = Some(OutboxCancelFilter {
            thread_id: cmd.thread_id,
            effect_types: outcome.cancel_effect_types,
            effect_ids: Vec::new(),
        });
    }
    Ok(())
}

// A desktop follow-up belongs to the live external run. Reuse normal message validation
// and wire payloads without scheduling a provider turn or leaving a queued run behind.
pub(super) fn direct_message(
    input: &mut CommitCommandInput,
    mut cmd: CommandEnvelope,
    state: &ThreadProjection,
    thread: &Value,
) -> Result<(), SqliteError> {
    // This path only forwards text to a running external session. No new run
    // would own or enforce the resolved preset.
    if ["presetId", "presetReadOnly", "presetBudget", "presetPrewarmToolGroups",
        "presetRuntimeModeCeiling", "presetInteractionModeCeiling"]
        .iter().any(|key| cmd.command.fields.contains_key(*key))
    {
        return Err(reject("Direct sessions cannot apply a preset to a follow-up."));
    }
    let run = state
        .active_run()
        .ok_or_else(|| reject("direct session has ended"))?;
    let fields = &mut cmd.command.fields;
    if fields["dispatchMode"]
        .get("targetRunId")
        .is_some_and(|id| id != &run["id"])
    {
        return Err(reject("stale direct run"));
    }
    fields.remove("deliveryIntent");
    fields.insert("dispatchMode".into(), json!({"type":"queue_after_active"}));
    decide(input, cmd, state, thread)?;
    input.events.retain_mut(|event| {
        match event.event_type.as_str() {
            "turn-item.updated" => event.payload["inputIntent"] = json!("steer"),
            "message.updated" => {}
            _ => return false,
        }
        event.base.run_id = run["id"].as_str().map(str::to_owned);
        event.base.node_id = run["rootNodeId"].as_str().map(str::to_owned);
        event.base.provider_instance_id = run["providerInstanceId"].as_str().map(str::to_owned);
        event.payload["runId"] = run["id"].clone();
        event.payload["nodeId"] = run["rootNodeId"].clone();
        true
    });
    if !input.effects.is_empty() || input.events.len() != 2 {
        return Err(reject("invalid direct message"));
    }
    Ok(())
}

#[path = "provider_execution/steering/settlement.rs"]
pub(super) mod steering;

pub(super) fn validate_manual_resume(
    db: &rusqlite::Connection,
    cmd: &CommandEnvelope,
) -> Result<(), SqliteError> {
    let fields = &cmd.command.fields;
    let Some(source) = fields.get("manualContinuationOfRunId") else {
        return Ok(());
    };
    let eligible: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs r
         WHERE r.thread_id=?1 AND r.run_id=?2 AND (r.status='interrupted' OR
            (r.status='failed' AND (SELECT json_extract(i.payload_json,'$.failure.class')
             FROM orchestration_v2_projection_turn_items i WHERE i.thread_id=?1 AND i.run_id=?2
             AND i.node_id=json_extract(r.payload_json,'$.rootNodeId') AND i.type='error'
             ORDER BY i.ordinal DESC LIMIT 1)='usage_limit'))
         AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs newer WHERE newer.thread_id=?1
            AND newer.ordinal>r.ordinal AND newer.status NOT IN ('queued','rolled_back')
            AND (newer.status<>'cancelled' OR json_extract(newer.payload_json,'$.startedAt') IS NOT NULL))
         AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending'))",
        (&cmd.thread_id,source.as_str()), |row|row.get(0))?;
    if !eligible || fields["dispatchMode"]["type"] != "start_immediately" {
        return Err(reject(
            "This thread can no longer be resumed from that run.",
        ));
    }
    Ok(())
}

pub(super) fn recovery_options(
    db: &rusqlite::Connection,
    cmd: &mut CommandEnvelope,
    thread: &Value,
) -> Result<(), SqliteError> {
    let fields = &mut cmd.command.fields;
    let Some(update) = fields.get_mut("limitRecovery") else {
        return Ok(());
    };
    let previous = &thread["limitRecovery"];
    if !update.is_null() {
        let valid: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs r
             WHERE r.thread_id=?1 AND r.run_id=?2 AND r.status='failed'
               AND julianday(?3)>julianday(coalesce(r.completed_at,r.requested_at))
               AND (?4=0 OR julianday(?3)>julianday(?5))
               AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs newer
                  WHERE newer.thread_id=?1 AND newer.ordinal>r.ordinal AND newer.status NOT IN ('queued','cancelled','rolled_back'))
               AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending')
               AND EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items i WHERE i.thread_id=?1 AND i.run_id=?2
                  AND i.node_id=json_extract(r.payload_json,'$.rootNodeId') AND i.type='error'
                  AND json_extract(i.payload_json,'$.failure.class')='usage_limit'
                  AND json_extract(i.payload_json,'$.failure.resetAt')=?3))",
            (&cmd.thread_id, update["runId"].as_str(), update["resetAt"].as_str(), update["snooze"] == true, &cmd.occurred_at), |r| r.get(0))?;
        if !valid || thread["settledOverride"] == "settled" || !thread["archivedAt"].is_null() {
            return Err(reject("provider limit is no longer current"));
        }
        let same = previous["runId"] == update["runId"] && previous["resetAt"] == update["resetAt"];
        let flag = |key: &str| {
            update[key]
                .as_bool()
                .unwrap_or(same && previous[key] == true)
        };
        *update = json!({"runId":update["runId"],"resetAt":update["resetAt"],"requestId":cmd.command_id,
            "autoResume":flag("autoResume"),"snooze":flag("snooze")});
    }
    if update["snooze"] == true {
        let reset = update["resetAt"].clone();
        fields.insert("snoozedUntil".into(), reset);
        fields.insert("snoozedAt".into(), json!(cmd.occurred_at));
    } else if previous["snooze"] == true && thread["snoozedUntil"] == previous["resetAt"] {
        fields.insert("snoozedUntil".into(), Value::Null);
        fields.insert("snoozedAt".into(), Value::Null);
        fields.insert("lastSnoozeWakeAt".into(), json!(cmd.occurred_at));
    }
    Ok(())
}

impl super::EventSink {
    pub fn resume_direct(
        &self,
        cmd: CommandEnvelope,
    ) -> Result<super::CommitCommandResult, SqliteError> {
        if cmd.command.command_type != "direct.resume" {
            return Err(reject("Expected Direct resume"));
        }
        self.decide_as(cmd, "provider")
    }
}

macro_rules! decide_in_transaction {
    ($tx:expr, $input:ident, $cmd:ident, $drivers:expr, $deletion:ident) => {{
        use self::command::{decide,reject};
        use serde_json::{Value,json};
        let tid = $cmd.thread_id.as_str();
        let mut state = coop_orchestrator::ThreadProjection::empty(tid);
        let raw: Option<String> = $tx.query_row(
            "SELECT (SELECT json_set(payload_json, '$.id',thread_id,'$.title',title,'$.updatedAt',updated_at,'$.projectId',project_id,
             '$.runtimeMode',runtime_mode,'$.interactionMode',interaction_mode,
             '$.archivedAt',archived_at,'$.activeProviderThreadId',active_provider_thread_id,
             '$.providerInstanceId',COALESCE(provider_instance_id,default_provider))
             FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL)",
            [tid], |r|r.get(0))?;
        let mut thread = Value::Null;
        if let Some(raw) = raw {
            thread = serde_json::from_str(&raw).map_err(reject)?;
            state.thread = serde_json::from_value(thread.clone()).map_err(reject)?;
            state.exists = true;
        } else if $cmd.command.command_type == "thread.create" {
            let deleted: bool = $tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_deleted_thread_ids WHERE thread_id=?1)
            OR EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1)",[tid],|r|r.get(0))?;
            if deleted { return Err(reject("thread id was deleted")); }
        } else {
            return Err(reject(format!("thread {tid} not found")));
        }
        if $cmd.command.command_type == "thread.metadata.update"
            && $cmd.command.fields.remove("expectedEmpty") == Some(json!(true))
            && $tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1)
                OR EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1)", [tid], |r|r.get::<_,bool>(0))?
        {
            return Err(reject("thread is no longer empty"));
        }
        if $cmd.command.command_type == "thread.mark-unread" {
            let (visited, expired): (Option<String>, bool) = $tx.query_row(
                "SELECT (SELECT strftime('%Y-%m-%dT%H:%M:%fZ', completed_at, '-0.001 seconds')
                     FROM orchestration_v2_projection_runs WHERE thread_id=?1
                     ORDER BY ordinal DESC, run_id DESC LIMIT 1),
                     coalesce(julianday(?2)<=julianday(?3),0)",
                (tid, thread["snoozedUntil"].as_str(), &$cmd.occurred_at),
                |r| Ok((r.get(0)?, r.get(1)?)))?;
            let visited = visited.ok_or_else(|| reject("latest run has no completion to mark unread"))?;
            let fields = &mut $cmd.command.fields;
            fields.insert("lastVisitedAt".into(), json!(visited));
            if expired {
                fields.insert("lastSnoozeWakeAt".into(), thread["snoozedUntil"].clone());
            }
        }
        let completed_source_plan = if $cmd.command.command_type == "message.dispatch" {
            command::validate_manual_resume($tx, &$cmd)?;
            $cmd.command.fields.get("sourcePlanRef")
                .map(|reference| commit_tx::branch::source_plan_active($tx, tid, reference)).transpose()?
        } else { None };
        if matches!($cmd.command.command_type.as_str(), "queued-run.edit" | "queued-run.reorder" | "queued-run.cancel") {
            let id = $cmd.command.fields.get("runId").and_then(Value::as_str)
                .ok_or_else(|| reject("missing queued run id"))?;
            let edit = $cmd.command.command_type == "queued-run.edit";
            let reorder = $cmd.command.command_type == "queued-run.reorder";
            let target = if reorder { "ORDER BY r.ordinal" } else { "AND r.run_id=?2" };
            let mut stmt = $tx.prepare(&format!(
                "SELECT r.run_id,r.payload_json,m.message_id,m.payload_json
                 FROM orchestration_v2_projection_runs r
                 LEFT JOIN orchestration_v2_projection_messages m ON m.thread_id=r.thread_id
                   AND m.run_id=r.run_id AND m.role='user'
                   AND m.message_id=json_extract(r.payload_json,'$.userMessageId')
                 WHERE r.thread_id=?1 AND r.status='queued' {target}"))?;
            let mut rows = if reorder { stmt.query([tid])? } else { stmt.query([tid,id])? };
            while let Some(row) = rows.next()? {
                let run: Value = serde_json::from_str(&row.get::<_,String>(1)?).map_err(reject)?;
                let raw = row.get::<_,Option<String>>(3)?.ok_or_else(||reject("missing queued message"))?;
                let message: Value = serde_json::from_str(&raw).map_err(reject)?;
                if run["id"] != row.get::<_,String>(0)? || run["status"] != "queued"
                    || message["id"] != row.get::<_,String>(2)? {
                    return Err(reject("inconsistent queue projection"));
                }
                state.runs.push(run);
                state.messages.push(message);
            }
            if edit {
                let mut items = $tx.prepare(
                    "SELECT turn_item_id,payload_json FROM orchestration_v2_projection_turn_items
                     WHERE thread_id=?1 AND run_id=?2 AND type='user_message'")?;
                let mut rows = items.query((tid,id))?;
                while let Some(row) = rows.next()? {
                    let item: Value = serde_json::from_str(&row.get::<_,String>(1)?).map_err(reject)?;
                    if item["id"] != row.get::<_,String>(0)? {
                        return Err(reject("inconsistent queued item"));
                    }
                    state.turn_items.push(item);
                }
            }
        }
        if matches!($cmd.command.command_type.as_str(), "thread.settle" | "thread.auto-settle") {
            let fields = &mut $cmd.command.fields;
            let snapshot = fields.remove("snapshotAt");
            let expected = fields.remove("expectedLatestRunId");
            let automatic = $cmd.command.command_type == "thread.auto-settle";
            if automatic && (!thread["settledOverride"].is_null() || snapshot.is_none()) {
                return Err(reject("automatic settlement would override an explicit choice"));
            }
            let allowed: bool = $tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                 WHERE thread_id=?1 AND archived_at IS NULL AND deleted_at IS NULL
                   AND (?2 IS NULL OR julianday(updated_at)<=julianday(?2))
                   AND (?3 IS NULL OR ?3=(SELECT run_id FROM orchestration_v2_projection_runs
                       WHERE thread_id=?1 ORDER BY ordinal DESC LIMIT 1))
                   AND (?4 IS NULL OR julianday(?4) IS NOT NULL)
                   )",
                (tid,snapshot.as_ref().and_then(Value::as_str),expected.as_ref().and_then(Value::as_str),
                 fields.get("settledAt").and_then(Value::as_str)), |r| r.get(0))?;
            if !allowed {
                return Err(reject("thread changed, blocked or invalid settlement time"));
            }
            if thread["settledOverride"]=="settled" && thread["pinnedAt"].is_null() && thread["settledAt"].is_string() {
                fields.insert("settledAt".into(),thread["settledAt"].clone());
            }
        }
        let continuation = ($cmd.command.command_type == "thread.metadata.update")
            .then(|| $cmd.command.fields.remove("continuation")).flatten();
        if continuation.is_some() || matches!($cmd.command.command_type.as_str(),"direct.resume"|"message.dispatch"|"thread.stop"|"thread.delete"|"thread.archive"|"thread.settle"|"thread.auto-settle"|"run.interrupt") {
            let mut stmt = $tx.prepare("SELECT payload_json FROM orchestration_v2_projection_runs
                WHERE thread_id=?1 AND (status IN ('pending','starting','running','waiting','preparing','queued')
                OR ordinal=(SELECT MAX(ordinal) FROM orchestration_v2_projection_runs WHERE thread_id=?1))
                ORDER BY ordinal")?;
            for row in stmt.query_map([tid],|r|r.get::<_,String>(0))? {
                state.runs.push(serde_json::from_str(&row?).map_err(reject)?);
            }
            if matches!($cmd.command.command_type.as_str(),"thread.archive"|"thread.settle"|"thread.auto-settle")
                && (state.active_run().is_some() || ($cmd.command.command_type == "thread.archive" && state.runs.iter().any(|r|r["status"]=="queued"))) {
                return Err(reject("stop active and queued runs first"));
            }
        }
        if $cmd.command.command_type=="thread.delete" && $cmd.command.fields.get("onlyIfUnused")==Some(&Value::Bool(true)) {
            let has_message: bool = $tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1)",
                [tid], |r|r.get(0))?;
            if !state.runs.is_empty() || has_message { return Err(reject("thread is not unused")); }
        }
        if (continuation.is_some() || matches!($cmd.command.command_type.as_str(),"message.dispatch"|"thread.create"))
            && let Some(id) = continuation.as_ref().and_then(|c|c.get("messageId")).or_else(||$cmd.command.fields.get("messageId"))
            .or_else(|| $cmd.command.fields.get("initialMessage")?.get("messageId")).and_then(Value::as_str) {
            let exists: bool = $tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE message_id=?1)
                OR EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE turn_item_id=?2)",(id,format!("user:{id}")),|r|r.get(0))?;
            if exists { return Err(reject("duplicate messageId")); }
            let last: Option<i64> = $tx.query_row("SELECT MAX(ordinal) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",[tid],|r|r.get(0))?;
            if let Some(ordinal) = last { state.turn_items.push(json!({"ordinal":ordinal})); }
        }
        if $cmd.command.command_type == "message.dispatch"
            && $cmd.command.fields.remove("reservedWake") == Some(json!(true)) {
            commit_tx::delegation::prepare_wake($tx, &mut $cmd, &thread)?;
        }
        let direct = state.active_run().is_some_and(|r| r["id"].as_str().is_some_and(|id| id.starts_with("direct-run:")));
        if $cmd.command.command_type == "message.dispatch" || continuation.is_some() {
            let virtual_model = |m: &Value| m["instanceId"] == "antigravity" && m["model"] == "gemini-direct";
            let inherited = &thread["modelSelection"];
            let fields = &$cmd.command.fields;
            if fields.contains_key("scheduledTaskId") && (direct || virtual_model(inherited)) {
                return Err(reject("Scheduled tasks cannot target an external direct runner."));
            }
            if direct && continuation.is_some() {
                return Err(reject("Cannot continue a metadata update during a Direct session."));
            }
            let model = if continuation.is_some() { inherited } else { fields.get("modelSelection").unwrap_or(inherited) };
            if !direct && virtual_model(model) {
                return Err(reject("Direct session ended. Select a local model or call coop_direct_session with action=resume."));
            }
        }
        match $cmd.command.command_type.as_str() {
            "provider.steering.finish" | "provider.steering.reject" => {
                command::steering::settle($tx, &mut $input, &$cmd)?;
            }
            "direct.resume" => {
                if $input.actor_kind != "provider" { return Err(reject("Direct provider required")); }
                $input.events = serde_json::from_value($cmd.command.fields.remove("events").ok_or_else(||reject("missing resume events"))?).map_err(reject)?;
                let expected = &$cmd.command.fields;
                let run = &$input.events.first().filter(|e| e.event_type == "run.created")
                    .ok_or_else(||reject("missing Direct run"))?.payload;
                let project_ok:bool = $tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 AND workspace_root=?2
                        AND archived_at IS NULL AND deleted_at IS NULL)",
                    (thread["projectId"].as_str(),expected["workspaceRoot"].as_str()),|r|r.get(0))?;
                if !project_ok || state.thread.archived_at.is_some()
                    || thread["interactionMode"] != "default" || thread["modelSelection"] != run["modelSelection"]
                    || ["projectId","runtimeMode","branch","worktreePath","tags"].iter().any(|k|thread[*k]!=expected[*k])
                    || state.runs.len()!=1 || state.runs[0]["id"]!=expected["previousRunId"]
                    || !matches!(state.runs[0]["status"].as_str(),Some("completed"|"failed"|"interrupted"|"cancelled"))
                    || run["ordinal"]!=state.next_run_ordinal() {
                    return Err(reject("Direct session changed during resume"));
                }
                let tid = $cmd.thread_id.as_str();
                let mut ordinal:i64=$tx.query_row(
                    "SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",
                    [tid],|r|r.get(0))?;
                for ev in &mut $input.events {
                    if ev.event_type=="turn-item.updated" {
                        ev.payload["ordinal"]=json!(ordinal);
                        ordinal+=1;
                    }
                }
            }
            "thread.delete" => commit_tx::deletion::delete_family($tx, &mut $input, &$cmd, &state, &mut $deletion)?,
            "thread.settle" | "thread.auto-settle" => commit_tx::settle::apply($tx, &mut $input, $cmd, &state, &thread)?,
            "runtime-request.respond" | "runtime-request.parent-review.takeover" | "runtime-request.parent-respond"
            | "thread.user-input.dismiss" | "subagent.stop" | "delegated_task.request" | "delegated_task.wake-policy"
            | "delegated_task.completion-delivery.acknowledge" | "delegated_task.completion-delivery.dispose" =>
            {
                commit_tx::delegation::apply($tx, &mut $input, &$cmd, &state, &thread)?;
                if $cmd.command.command_type == "subagent.stop" {
                    commit_tx::stop::cascade($tx, &mut $input, &$cmd, &mut $deletion)?;
                }
            }
            "thread.guest-message.dismiss" | "thread.guest-share.close" =>
                commit_tx::delivery::guest(&mut $input, &$cmd, &thread)?,
            "mcp.send-to-user" => commit_tx::delivery::inline_message($tx, &mut $input, &$cmd, &thread)?,
            "notification.delivery.accept" => commit_tx::delivery::accept($tx, &mut $input, &$cmd, &thread)?,
            "thread.metadata.update" => {
                command::recovery_options($tx, &mut $cmd, &thread)?;
                let changed = $cmd.command.fields.get("worktreePath").is_some_and(|path|path!=&thread["worktreePath"]);
                decide(&mut $input,$cmd.clone(),&state,&thread)?;
                if changed {
                    state.thread.active_provider_thread_id = None;
                    $input.events[0].payload["activeProviderThreadId"]=Value::Null;
                }
                if let Some(next) = continuation {
                    let metadata = $input.events.remove(0);
                    $cmd.command.command_type = "message.dispatch".into();
                    $cmd.command.fields = serde_json::from_value(json!({
                        "messageId":next["messageId"],"text":next["text"],"attachments":[],
                        "createdBy":"agent","creationSource":"mcp","dispatchMode":{"type":"queue_after_active"}
                    })).map_err(reject)?;
                    decide(&mut $input,$cmd,&state,&thread)?;
                    for event in &mut $input.events { event.base.id.push_str(":continuation"); }
                    $input.events.insert(0,metadata);
                    commit_tx::branch::prepare_handoff($tx,&mut $input,&thread,None)?;
                }
                if changed {
                    commit_tx::branch::detach($tx, &mut $input, None, None, Some("Workspace changed"))?;
                }
            }
            "message.dispatch" if direct => {
                command::direct_message(&mut $input, $cmd, &state, &thread)?;
            }
            ty if commit_tx::links::handles(ty) => commit_tx::links::apply($tx, &mut $input, &$cmd, &thread)?,
            _ => {
                commit_tx::queue::apply($tx, &$cmd, &mut state)?;
                let queue_only = command::steering::queue_only($tx, &$cmd, &state, $drivers)?;
                let automatic = $cmd.command.command_type == "queue.resume" && $cmd.command.fields.contains_key("afterCompletedRunId");
                let switch_hint = commit_tx::branch::resolve_dispatch_switch($tx, &mut $cmd, &mut state, &thread)?;
                decide(&mut $input, $cmd, &state, &thread)?;
                if queue_only {
                    for event in &mut $input.events {
                        if event.event_type == "run.created" && let Some(run) = event.payload.as_object_mut() {
                            run.remove("steerWhenReadyRunId");
                        }
                    }
                }
                if automatic {
                    for event in &$input.events {
                        if event.event_type == "message.updated"
                            && event.payload["createdBy"] == "agent"
                            && event.payload["delegatedCompletion"].is_null()
                            && event.payload["scheduledTaskId"].is_null()
                            && event.payload["senderThreadId"].is_null()
                            && !commit_tx::queue::metadata_continuation($tx, &event.base.thread_id,
                                event.payload["runId"].as_str().ok_or_else(||reject("missing queued run"))?, &event.payload)?
                        {
                            return Err(reject("unverified queued continuation"));
                        }
                    }
                }
                commit_tx::branch::prepare_handoff($tx, &mut $input, &thread, switch_hint.as_ref())?;
                if let Some((plan_tid, plan_run, plan_node, mut plan_payload)) = completed_source_plan {
                    plan_payload["status"] = json!("completed");
                    plan_payload["updatedAt"] = json!($input.occurred_at);
                    $input.events.push(coop_contracts::OrchestrationDomainEvent {
                        base: coop_contracts::EventBase {
                            id: format!("evt:{}:plan-complete", $input.command_id),
                            thread_id: plan_tid,
                            run_id: plan_run,
                            node_id: Some(plan_node),
                            driver: None,
                            provider_instance_id: None,
                            raw_event_id: None,
                            occurred_at: $input.occurred_at.clone(),
                        },
                        event_type: "plan.updated".into(),
                        payload: plan_payload,
                    });
                }
            }
        }
    }};
}
pub(super) use decide_in_transaction;
