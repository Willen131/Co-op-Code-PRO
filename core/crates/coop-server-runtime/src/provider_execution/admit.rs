//! Turn admission checks: authorization, one-off selection, scheduled tasks, missed turns, context.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;

use super::{Job, ProviderExecution, error, session, steering, tools};
use crate::{CommitCommandResult, RuntimeError};

#[path = "skill_prompt.rs"]
mod skill_prompt;
mod skills;
pub(super) use skill_prompt::valid_name as valid_skill_name;

#[cfg(test)]
mod tests;

fn is_human_only_command(text: &str) -> bool {
    text.split_whitespace().next().is_some_and(|cmd| {
        matches!(
            cmd.to_ascii_lowercase().as_str(),
            "/login" | "/logout" | "/clear" | "/settings"
        )
    })
}

fn is_delegated(
    exec: &ProviderExecution,
    commit: &CommitCommandResult,
    created: &crate::SequencedEvent,
    run_id: &str,
    message: &Value,
) -> Result<bool, RuntimeError> {
    let tid = &created.event.base.thread_id;
    let run = &created.event.payload;
    let Some(parent) = message["senderThreadId"].as_str() else {
        return Ok(false);
    };
    if parent == tid || message["createdBy"] != "agent"
        || !matches!(message["creationSource"].as_str(), Some("mcp" | "server"))
        || !run["delegatedTaskId"].is_string()
    {
        return Ok(false);
    }
    let linked = commit.events.iter().any(|e| {
        let p = &e.event.payload;
        e.command_id == created.command_id
            && e.event.event_type == "subagent.updated"
            && e.event.base.thread_id == parent
            && p["origin"] == "app_owned"
            && p["id"] == run["delegatedTaskId"]
            && p["childThreadId"] == *tid
    }) && commit.events.iter().any(|e| {
        let p = &e.event.payload;
        e.command_id == created.command_id
            && e.event.event_type == "thread.created"
            && e.event.base.thread_id == *tid
            && p["lineage"]["parentThreadId"] == parent
            && p["lineage"]["relationshipToParent"] == "subagent"
            && p["forkedFrom"]["nodeId"] == run["delegatedTaskId"]
    });
    if linked || created.event.event_type != "run.updated" {
        return Ok(linked);
    }
    exec.sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents s
                   JOIN orchestration_v2_projection_threads t ON t.thread_id=s.child_thread_id
                   JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id AND r.run_id=?4
                   WHERE s.thread_id=?1 AND s.child_thread_id=?2 AND s.origin='app_owned'
                   AND s.subagent_id=?3 AND s.status IN ('pending','running','waiting')
                   AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
                   AND json_extract(t.payload_json,'$.lineage.parentThreadId')=s.thread_id
                   AND json_extract(t.payload_json,'$.lineage.relationshipToParent')='subagent')",
            (parent, tid, run["delegatedTaskId"].as_str(), run_id),
            |r| r.get::<_, bool>(0),
        )?)
    }).map_err(error)
}

fn is_automated_sender(exec: &ProviderExecution, tid: &str, run_id: &str, message: &Value) -> Result<bool, RuntimeError> {
    if !message["delegatedCompletion"].is_null() && message["createdBy"] == "agent" {
        return Ok(true);
    }
    if let Some(task_id) = message["scheduledTaskId"].as_str().filter(|s| !s.trim().is_empty()) {
        if is_human_only_command(message["text"].as_str().unwrap_or_default()) {
            return Err(error("scheduled task cannot run interactive human-only commands"));
        }
        let exists: bool = exec
            .sink
            .kernel()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM scheduled_tasks WHERE task_id=?1)",
                    [task_id],
                    |r| r.get(0),
                )?)
            })
            .map_err(error)?;
        return Ok(exists || message["creationSource"] == "server");
    }
    if !message["linkedSender"].is_null() && message["createdBy"] == "agent" {
        return Ok(true);
    }
    if message["createdBy"] == "agent" && message["senderThreadId"].is_string() {
        return Ok(true);
    }
    if message["createdBy"] == "agent" {
        return exec
            .sink
            .kernel()
            .read(|db| crate::event_sink::commit_tx::queue::metadata_continuation(db, tid, run_id, message))
            .map_err(error);
    }
    Ok(false)
}

pub(super) fn submit_with_images(
    exec: &ProviderExecution,
    commit: &CommitCommandResult,
    cwd: &Path,
    images: Vec<PathBuf>,
) -> Result<(), RuntimeError> {
    if exec.pool.is_stopped() {
        return Err(error("provider execution stopped; left pending"));
    }
    if !commit.committed {
        return Err(error("dispatch is not newly committed"));
    }
    if commit.events.is_empty() {
        return Err(error("dispatch has no events"));
    }
    if commit.events.iter().any(|e| e.sequence.as_i64() < exec.first_sequence) {
        return Err(error("dispatch predates this provider executor"));
    }
    let created = commit
        .events
        .iter()
        .find(|e| {
            matches!(e.event.event_type.as_str(), "run.created" | "run.updated")
                && e.event.payload["status"] == "starting"
        })
        .ok_or_else(|| error("missing starting run"))?;
    let released = created.event.event_type == "run.updated";
    let cmd = created.command_id.as_deref().ok_or_else(|| error("missing command"))?;
    let tid = &created.event.base.thread_id;
    let run = &created.event.payload;
    let run_id = run["id"].as_str().ok_or_else(|| error("missing run id"))?;
    let record = |ty: &str| {
        commit
            .events
            .iter()
            .find(|e| {
                e.command_id == created.command_id
                    && e.event.base.thread_id == *tid
                    && e.event.base.run_id.as_deref() == Some(run_id)
                    && e.event.event_type == ty
                    && (ty != "turn-item.updated" || e.event.payload["type"] == "user_message")
            })
            .map(|e| &e.event.payload)
            .ok_or_else(|| error(format!("missing {ty}")))
    };
    let message = record("message.updated")?;
    let item = record("turn-item.updated")?;
    let attempt = record("run-attempt.created")
        .or_else(|e| if released { record("run-attempt.updated") } else { Err(e) })?;
    let node = record("node.updated")?;
    let delegated = is_delegated(exec, commit, created, run_id, message)?;
    let automated = is_automated_sender(exec, tid, run_id, message)?;
    let run_instance = run["providerInstanceId"]
        .as_str()
        .ok_or_else(|| error("missing provider"))?;
    // A queued turn may have been persisted before one-off validation was
    // introduced. Check both representations before choosing the effective model.
    let context_selection = message["context"].get("oneOffModelSelection").filter(|v| !v.is_null());
    let run_selection = run.get("oneOffModelSelection").filter(|v| !v.is_null());
    for selection in context_selection.into_iter().chain(run_selection) {
        if selection["instanceId"] != run_instance {
            return Err(error(
                "oneOffModelSelection.instanceId must match run providerInstanceId. Cross-instance one-off selections are not supported.",
            ));
        }
    }
    let one_off_selection = context_selection.or(run_selection).cloned();
    let selection = one_off_selection.as_ref().unwrap_or(&run["modelSelection"]);
    if (!run["modelSelection"].is_null() || one_off_selection.is_none())
        && run["modelSelection"]["instanceId"] != run_instance
    {
        return Err(error("model selection instanceId does not match run providerInstanceId"));
    }
    if selection["model"].as_str().is_none_or(|s| s.trim().is_empty()) {
        return Err(error("missing model in effective model selection"));
    }
    if selection["model"].as_str().is_some_and(|model| {
        model.trim_start().starts_with('-') || model.contains(char::is_control)
    }) {
        return Err(error("invalid model in effective model selection"));
    }
    let driver = exec.validate_delegation(run_instance, &selection["options"]).map_err(error)?;
    if run["providerThreadId"].as_str().is_none_or(str::is_empty) {
        return Err(error("missing run providerThreadId"));
    }
    if attempt["providerThreadId"] != run["providerThreadId"] {
        return Err(error("attempt providerThreadId does not match run"));
    }
    if node["providerThreadId"] != run["providerThreadId"] {
        return Err(error("node providerThreadId does not match run"));
    }
    if message["role"] != "user" {
        return Err(error("dispatch requires a user message"));
    }
    if !delegated && !automated && (message["createdBy"] != "user" || !message["senderThreadId"].is_null()) {
        return Err(error("message sender does not match a user, delegated or automated context"));
    }
    if message["id"] != run["userMessageId"] {
        return Err(error("message id does not match run userMessageId"));
    }
    if attempt["id"] != run["activeAttemptId"] {
        return Err(error("attempt id does not match run activeAttemptId"));
    }
    if node["id"] != run["rootNodeId"] {
        return Err(error("node id does not match run rootNodeId"));
    }
    if item["messageId"] != message["id"] {
        return Err(error("turn item messageId does not match user message"));
    }
    let attachments = message["attachments"].as_array().ok_or_else(|| error("expected an array of message attachments"))?;
    if attachments.len() != images.len() {
        return Err(error(format!("expected {} resolved attachments, received {}", attachments.len(), images.len())));
    }
    for (index, (attachment, path)) in attachments.iter().zip(&images).enumerate() {
        if !matches!(attachment["type"].as_str(), Some("image" | "file")) {
            return Err(error(format!("unsupported attachment type at index {index}")));
        }
        if !path.is_absolute() {
            return Err(error(format!("attachment path at index {index} is not absolute")));
        }
        if !path.is_file() {
            return Err(error(format!("attachment at index {index} is missing or not a file")));
        }
    }
    if !cwd.is_absolute() {
        return Err(error("workspace path is not absolute"));
    }
    if !cwd.is_dir() {
        return Err(error("workspace is missing or not a directory"));
    }
    let raw_text = message["text"].as_str().unwrap_or_default();
    let manual_cont = !run["manualContinuationOfRunId"].is_null();
    let effective_raw = if !raw_text.trim().is_empty() || !images.is_empty() {
        raw_text
    } else if manual_cont {
        "Continue from the previous interrupted turn."
    } else {
        return Err(error("missing text"));
    };
    admit_verified(
        exec,
        VerifiedDispatch {
            cmd,
            sequence: created.sequence.as_i64(),
            tid,
            run,
            attempt,
            node,
            message,
            run_instance,
            driver,
            one_off_selection,
            raw_text: effective_raw,
            cwd,
            images,
        },
    )
}

struct VerifiedDispatch<'a> {
    cmd: &'a str,
    sequence: i64,
    tid: &'a str,
    run: &'a Value,
    attempt: &'a Value,
    node: &'a Value,
    message: &'a Value,
    run_instance: &'a str,
    driver: &'static str,
    one_off_selection: Option<Value>,
    raw_text: &'a str,
    cwd: &'a Path,
    images: Vec<PathBuf>,
}

fn admit_verified(exec: &ProviderExecution, v: VerifiedDispatch<'_>) -> Result<(), RuntimeError> {
    let run_id = v.run["id"].as_str().ok_or_else(|| error("missing run id"))?;
    let id = format!("eff:{}:0", v.cmd);
    // Test all predicates in one SQLite snapshot. IS NOT TRUE also rejects missing JSON fields.
    let query = "SELECT CASE
         WHEN o.effect_id IS NULL THEN 'missing provider start effect'
         WHEN (o.command_id=?2 AND o.thread_id=?3 AND o.effect_type='provider-turn.start') IS NOT TRUE
              THEN 'provider start effect does not match command or thread'
         WHEN (o.status='pending' AND o.attempt_count=0) IS NOT TRUE
              THEN 'provider start effect is no longer pending or was already attempted'
         WHEN (json_extract(o.payload_json,'$.runId')=?4 AND json_extract(o.payload_json,'$.messageId')=?5) IS NOT TRUE
              THEN 'provider start effect does not match run or message'
         WHEN (e.event_type IN ('run.created','run.updated') AND e.stream_id=o.thread_id
              AND json_extract(e.payload_json,'$.id')=?4 AND json_extract(e.payload_json,'$.status')='starting') IS NOT TRUE
              THEN 'starting run event does not match persisted command or thread'
         WHEN t.thread_id IS NULL OR t.archived_at IS NOT NULL OR t.deleted_at IS NOT NULL
              THEN 'dispatch thread is missing, archived or deleted'
         WHEN (t.interaction_mode IN ('default','plan')) IS NOT TRUE
              THEN 'unsupported thread interaction mode'
         WHEN (r.status='starting') IS NOT TRUE THEN 'persisted run is missing or no longer starting'
         WHEN (r.provider_thread_id=?7 AND json_extract(e.payload_json,'$.providerThreadId')=?7
              AND (e.event_type='run.updated' OR ?7='provider-thread:'||?2 OR ?7=t.active_provider_thread_id)) IS NOT TRUE
              THEN 'providerThreadId does not match persisted run, event or active thread'
         WHEN EXISTS(
            SELECT 1 FROM orchestration_v2_effect_outbox b WHERE b.thread_id=o.thread_id
            AND b.status IN ('pending','running') AND b.rowid<o.rowid
            AND b.effect_type NOT IN (
                'checkpoint.capture','thread-title.generate','provider-session.apply-model-selection',
                'provider-session.apply-runtime-policy','provider-session.apply-thread-title',
                'provider-session.detach','delegated-tasks.stop','terminal.cleanup',
                'scheduled-tasks.cleanup','preview.cleanup','attachment.cleanup','provider-turn.restart'
            )
            AND NOT (b.status='running' AND b.effect_type='provider-turn.start' AND EXISTS(
                SELECT 1 FROM orchestration_v2_projection_runs prev WHERE prev.thread_id=b.thread_id
                  AND prev.run_id=json_extract(b.payload_json,'$.runId') AND prev.run_id<>r.run_id
                  AND prev.status IN ('completed','interrupted','failed'))))
              THEN 'dispatch blocked by prior work on this thread'
         END
         FROM (SELECT 1)
         LEFT JOIN orchestration_v2_effect_outbox o ON o.effect_id=?1
         LEFT JOIN orchestration_v2_projection_threads t ON t.thread_id=o.thread_id
         LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id AND r.run_id=?4
         LEFT JOIN orchestration_events e ON e.sequence=?6 AND e.command_id=o.command_id";
    let params = (
        &id,
        v.cmd,
        v.tid,
        run_id,
        v.message["id"].as_str(),
        v.sequence,
        v.run["providerThreadId"].as_str(),
    );
    let rejection: Option<String> = exec
        .sink
        .kernel()
        .read(|db| Ok(db.query_row(query, params, |r| r.get(0))?))
        .map_err(error)?;
    if let Some(reason) = rejection {
        return Err(error(reason));
    }
    let last_item: Option<i64> = exec
        .sink
        .kernel()
        .read(|db| {
            Ok(db.query_row(
                "SELECT MAX(ordinal) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",
                [v.tid],
                |r| r.get(0),
            )?)
        })
        .map_err(error)?;
    let driver = v.driver;
    let expected_new_pt = format!("provider-thread:{}", v.cmd);
    let is_new_pt = v.run["providerThreadId"].as_str() == Some(expected_new_pt.as_str());
    let lookup = if v.run["freshContext"] == true || v.one_off_selection.is_some() || is_new_pt {
        session::ResumeLookup::default()
    } else {
        session::previous_session(
            &exec.sink,
            v.tid,
            v.run["providerThreadId"].as_str(),
            v.cwd,
            v.run_instance,
            driver,
        )?
    };
    let compact = v
        .raw_text
        .split_whitespace()
        .next()
        .is_some_and(|cmd| cmd.eq_ignore_ascii_case("/compact"));
    if compact && (lookup.session_id.is_none() || !v.images.is_empty() || !v.run["contextHandoffId"].is_null()) {
        return Err(error(
            "Compaction requires an existing provider session without attachments",
        ));
    }
    if compact
        && !v.raw_text.trim().eq_ignore_ascii_case("/compact")
        && !matches!(driver, "claudeAgent" | "pi")
    {
        return Err(error("This provider does not accept compaction instructions"));
    }
    let provider_prompt = skill_prompt::project(v.raw_text, driver, || skills::collections(exec, &v));
    let (mut base_prompt, images, resolved_attachments) =
        session::with_context(v.message, &provider_prompt, v.images, driver == "codex")?;
    let append_background = |prompt: &mut String, run: &Value| -> Result<(), RuntimeError> {
        // Ask for one section at a time. The branch formatter normally puts
        // the current message last, which hides slash commands from the CLI.
        let context = exec.sink.kernel().read(|db| {
            crate::event_sink::commit_tx::branch::provider_prompt(db, v.tid, run, "")
        }).map_err(error)?;
        let body = context.strip_suffix("\n\nUser message:\n").unwrap_or(&context);
        if !body.is_empty() {
            prompt.push_str("\n\n[Background context]\n");
            prompt.push_str(body);
        }
        Ok(())
    };
    if compact {
        base_prompt = format!("/compact{}", &v.raw_text.trim()["/compact".len()..]);
    } else if let Some(reference) = v.run.get("sourcePlanRef").filter(|r| !r.is_null()) {
        append_background(&mut base_prompt, &serde_json::json!({"sourcePlanRef":reference}))?;
    }
    let mut text = base_prompt.clone();
    if !compact
        && lookup.session_id.is_some()
        && let Some(pt) = v.run["providerThreadId"].as_str()
    {
        let missed = session::missed_unsent_turns(&exec.sink, v.tid, pt, run_id, v.run["contextHandoffId"].as_str())?;
        if !missed.is_empty() {
            text.push_str("\n\n[Earlier unsent user messages from failed turns on this session]");
            for message in missed {
                text.push_str("\n- ");
                text.push_str(&message);
            }
        }
    }
    if !compact && !v.run["contextHandoffId"].is_null() {
        let mut handoff = v.run.clone();
        handoff["sourcePlanRef"] = Value::Null;
        append_background(&mut text, &handoff)?;
    }
    let watchdog = super::watchdog::Watchdog::new();
    let mut job = Job {
        launch: exec.launches.ticket(v.run, v.one_off_selection.as_ref()),
        scope: Default::default(),
        dispatch: super::parent_wake::dispatcher(exec),
        driver: driver.to_owned(),
        idle_compaction: v.message["idleCompaction"].is_string()
            || (v.message["createdBy"] == "agent" && v.message["creationSource"] == "server"),
        watchdog: watchdog.clone(),
        images,
        resolved_attachments,
        base_prompt,
        raw_text: v.raw_text.to_owned(),
        context: (!v.message["context"].is_null()).then(|| v.message["context"].clone()),
        one_off_selection: v.one_off_selection,
        needs_recovery_handoff: lookup.wrong_root,
        access: tools::TurnAccess::load(&exec.sink, v.tid, run_id, v.run_instance)?,
        resume: lookup.session_id,
        router: exec.router.clone(),
        thread: v.tid.to_owned(),
        run: v.run.clone(),
        attempt: v.attempt.clone(),
        node: v.node.clone(),
        ordinal: last_item
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| error("invalid ordinal"))?,
        text,
        cwd: v.cwd.to_str().ok_or_else(|| error("invalid workspace"))?.into(),
        cancel: Arc::new(watch::channel(false).0),
        steering: Arc::new(steering::Steering::new(&exec.sink, v.tid, run_id, driver, watchdog)),
        app_session: Default::default(),
    };
    super::plan_context::prepare(&exec.sink, &mut job)?;
    // Pi accepts a literal or a filename here. Leave the user's argument intact.
    if driver == "pi" && exec.programs.read().get(v.run_instance)
        .is_some_and(|program| super::plan_context::pi_has_append(&program.args))
    {
        let section = super::plan_context::prompt_section(&job);
        super::plan_context::append_section(&mut job.text, section);
        super::plan_context::append_section(&mut job.base_prompt, section);
    }
    exec.jobs.lock().entry(id).or_insert_with(|| Arc::new(job));
    exec.launches.admitted();
    exec.pool.notify_lane(coop_primitives::OutboxLane::Primary, 1);
    Ok(())
}
