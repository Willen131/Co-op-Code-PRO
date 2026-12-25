//! Turn admission checks: authorization, one-off selection, scheduled tasks, missed turns, context.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;

use super::{Job, ProviderExecution, error, session, steering, tools};
use crate::{CommitCommandResult, RuntimeError};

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
) -> bool {
    let tid = &created.event.base.thread_id;
    let run = &created.event.payload;
    let released = created.event.event_type == "run.updated";
    message["senderThreadId"].as_str().is_some_and(|parent| {
        parent != tid
            && message["createdBy"] == "agent"
            && matches!(message["creationSource"].as_str(), Some("mcp" | "server"))
            && run["delegatedTaskId"].is_string()
            && ((commit.events.iter().any(|e| {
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
            })) || (released
                && exec
                    .sink
                    .kernel()
                    .read(|db| {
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
                    })
                    .unwrap_or(false)))
    })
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
            .unwrap_or(false);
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
    if !commit.committed
        || commit.events.is_empty()
        || commit.events.iter().any(|e| e.sequence.as_i64() < exec.first_sequence)
    {
        return Err(error("historical or replayed dispatch"));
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
    let one_off_selection = message["context"]
        .get("oneOffModelSelection")
        .or_else(|| run.get("oneOffModelSelection"))
        .filter(|v| v.is_object())
        .cloned();
    let selection = one_off_selection.as_ref().unwrap_or(&run["modelSelection"]);
    let delegated = is_delegated(exec, commit, created, run_id, message);
    let automated = is_automated_sender(exec, tid, run_id, message)?;
    let run_instance = run["providerInstanceId"]
        .as_str()
        .ok_or_else(|| error("missing provider"))?;
    let eff_instance = selection["instanceId"]
        .as_str()
        .unwrap_or(run_instance)
        .to_owned();
    let one_off = one_off_selection.is_some();
    let supported = exec.supports_delegation(&eff_instance, &selection["options"]);
    if run["status"] != "starting"
        || !supported
        || (!one_off && selection["instanceId"] != run_instance)
        || selection["model"].as_str().is_none_or(|s| s.trim().is_empty())
        || !run["providerThreadId"].is_string()
        || attempt["providerThreadId"] != run["providerThreadId"]
        || node["providerThreadId"] != run["providerThreadId"]
        || message["role"] != "user"
        || (!delegated && !automated && (message["createdBy"] != "user" || !message["senderThreadId"].is_null()))
        || message["id"] != run["userMessageId"]
        || message["attachments"]
            .as_array()
            .is_none_or(|a| a.len() != images.len() || a.iter().any(|v| !matches!(v["type"].as_str(), Some("image" | "file"))))
        || images.iter().any(|p| !p.is_absolute() || !p.is_file())
        || attempt["id"] != run["activeAttemptId"]
        || node["id"] != run["rootNodeId"]
        || item["messageId"] != message["id"]
        || !cwd.is_absolute()
        || !cwd.is_dir()
    {
        return Err(error("unsupported provider, context, options or workspace"));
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
            eff_instance: &eff_instance,
            one_off,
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
    eff_instance: &'a str,
    one_off: bool,
    one_off_selection: Option<Value>,
    raw_text: &'a str,
    cwd: &'a Path,
    images: Vec<PathBuf>,
}

fn admit_verified(exec: &ProviderExecution, v: VerifiedDispatch<'_>) -> Result<(), RuntimeError> {
    let run_id = v.run["id"].as_str().ok_or_else(|| error("missing run id"))?;
    let id = format!("eff:{}:0", v.cmd);
    let query = "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox o
         JOIN orchestration_v2_projection_threads t ON t.thread_id=o.thread_id
         JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
         JOIN orchestration_events e ON e.sequence=?6 AND e.command_id=o.command_id
         WHERE o.effect_id=?1 AND o.command_id=?2 AND o.thread_id=?3 AND o.status='pending'
         AND e.event_type IN ('run.created','run.updated') AND e.stream_id=o.thread_id
         AND json_extract(e.payload_json,'$.id')=?4 AND json_extract(e.payload_json,'$.status')='starting'
         AND r.provider_thread_id=?7 AND json_extract(e.payload_json,'$.providerThreadId')=?7
         AND (e.event_type='run.updated' OR ?7='provider-thread:'||?2 OR ?7=t.active_provider_thread_id)
         AND o.attempt_count=0 AND o.effect_type='provider-turn.start'
         AND json_extract(o.payload_json,'$.runId')=?4 AND json_extract(o.payload_json,'$.messageId')=?5
         AND r.run_id=?4 AND r.status='starting' AND t.archived_at IS NULL AND t.deleted_at IS NULL
         AND t.interaction_mode IN ('default','plan') AND NOT EXISTS(
            SELECT 1 FROM orchestration_v2_effect_outbox b WHERE b.thread_id=o.thread_id
            AND b.status IN ('pending','running') AND b.rowid<o.rowid
            AND b.effect_type NOT IN (
                'thread-title.generate','provider-session.apply-model-selection',
                'provider-session.apply-runtime-policy','provider-session.apply-thread-title',
                'provider-session.detach','delegated-tasks.stop','terminal.cleanup',
                'scheduled-tasks.cleanup','preview.cleanup','attachment.cleanup','provider-turn.restart'
            )
            AND NOT (b.status='running' AND b.effect_type='provider-turn.start' AND EXISTS(
                SELECT 1 FROM orchestration_v2_projection_runs prev WHERE prev.thread_id=b.thread_id
                  AND prev.run_id=json_extract(b.payload_json,'$.runId') AND prev.run_id<>r.run_id
                  AND prev.status IN ('completed','interrupted','failed')))))";
    let params = (
        &id,
        v.cmd,
        v.tid,
        run_id,
        v.message["id"].as_str(),
        v.sequence,
        v.run["providerThreadId"].as_str(),
    );
    let eligible: bool = exec
        .sink
        .kernel()
        .read(|db| Ok(db.query_row(query, params, |r| r.get(0))?))
        .map_err(error)?;
    if !eligible {
        return Err(error("dispatch unavailable or blocked by prior work"));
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
    let driver = exec
        .programs
        .read()
        .get(v.eff_instance)
        .map_or(v.eff_instance.to_owned(), |p| p.driver.to_owned());
    let lookup = if v.run["freshContext"] == true || v.one_off {
        session::ResumeLookup::default()
    } else {
        session::previous_session(
            &exec.sink,
            v.tid,
            v.run["providerThreadId"].as_str(),
            v.cwd,
            v.eff_instance,
            &driver,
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
        && !matches!(driver.as_str(), "claudeAgent" | "pi")
    {
        return Err(error("This provider does not accept compaction instructions"));
    }
    let (mut prompt, images, resolved_attachments) =
        session::with_context(v.message, v.raw_text, v.images, driver == "codex")?;
    if !compact
        && lookup.session_id.is_some()
        && let Some(pt) = v.run["providerThreadId"].as_str()
    {
        let missed = session::missed_unsent_turns(&exec.sink, v.tid, pt, run_id)?;
        if !missed.is_empty() {
            let joined = missed
                .into_iter()
                .map(|m| format!("- {m}"))
                .collect::<Vec<_>>()
                .join("\n");
            prompt = format!(
                "[Earlier unsent user messages from failed turns on this session]\n{joined}\n\n[Current user message]\n{prompt}"
            );
        }
    }
    let run_instance = v.run["providerInstanceId"]
        .as_str()
        .ok_or_else(|| error("missing provider"))?;
    let job = Job {
        driver: driver.clone(),
        idle_compaction: v.message["idleCompaction"].is_string()
            || (v.message["createdBy"] == "agent" && v.message["creationSource"] == "server"),
        compaction_deadline: Arc::new(watch::channel(None).0),
        images,
        resolved_attachments,
        raw_text: v.raw_text.to_owned(),
        context: (!v.message["context"].is_null()).then(|| v.message["context"].clone()),
        one_off_selection: v.one_off_selection,
        needs_recovery_handoff: lookup.wrong_root,
        access: tools::TurnAccess::load(&exec.sink, v.tid, run_id, run_instance, v.one_off)?,
        resume: lookup.session_id,
        router: exec.router.clone(),
        thread: v.tid.to_owned(),
        run: v.run.clone(),
        attempt: v.attempt.clone(),
        node: v.node.clone(),
        ordinal: last_item
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| error("invalid ordinal"))?,
        text: if compact {
            format!("/compact{}", &v.raw_text.trim()["/compact".len()..])
        } else if v.run["contextHandoffId"].is_null() && v.run.get("sourcePlanRef").is_none() {
            prompt
        } else {
            exec.sink
                .kernel()
                .read(|db| crate::event_sink::commit_tx::branch::provider_prompt(db, v.tid, v.run, &prompt))
                .map_err(error)?
        },
        cwd: v.cwd.to_str().ok_or_else(|| error("invalid workspace"))?.into(),
        cancel: Arc::new(watch::channel(false).0),
        steering: Arc::new(steering::Steering::new(&exec.sink, v.tid, run_id, &driver)),
        app_session: Default::default(),
    };
    exec.jobs.lock().entry(id).or_insert_with(|| Arc::new(job));
    exec.pool.notify_available();
    Ok(())
}
