//! Single-turn transparent resume recovery, outer start-failed safety net, and Codex shadow home sync.
use std::path::PathBuf;

use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::CommandEnvelope;
use serde_json::{Value, json};

use super::{
    Handler, Job, claude, codex, events,
    exec_error::{ExecResult, ProviderExecError, cancellable, sanitize_failure_message},
    native,
};
use crate::{
    CommitCommandInput, EffectExecutionContext, EffectOutcome, EventSink, RuntimeError,
    event_sink::commit_tx::branch::handoff_budget::{
        BuiltHandoff, append_handoff_id, build_handoff_context, context_boundary_ordinal,
        effective_handoff_byte_cap, lookup_target_context_window_tokens,
    },
};
use rusqlite::OptionalExtension;

pub(super) fn report_start_failed(
    sink: &EventSink,
    thread_id: &str,
    run_id: &str,
    reason: &str,
) {
    let still_live: bool = sink
        .kernel()
        .read(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs \
                 WHERE thread_id=?1 AND run_id=?2 AND status IN ('starting','running'))",
                (thread_id, run_id),
                |r| r.get(0),
            )?)
        })
        .unwrap_or(false);
    if !still_live {
        return;
    }
    let now = sink
        .kernel()
        .read(|db| Ok(db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?))
        .unwrap_or_else(|_| "2026-12-01T00:00:00.000Z".into());
    let sanitized = sanitize_failure_message(reason);
    let mut fields = serde_json::Map::new();
    fields.insert("runId".into(), json!(run_id));
    fields.insert("failure".into(), json!(sanitized));
    let _ = sink.decide_and_commit(CommandEnvelope {
        command_id: format!("start-failed:{run_id}:{:016x}", rand::random::<u64>()),
        thread_id: thread_id.to_owned(),
        command: OrchestrationCommand {
            command_type: "provider.start-failed".into(),
            fields,
        },
        occurred_at: now,
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    });
}

struct RecoveryReadData {
    now: String,
    ordinal: i64,
    lower: i64,
    built: Option<BuiltHandoff>,
    pt_raw: Option<String>,
    existing_handoff_item: Option<(String, i64, String)>,
    prior_handoff_raw: Option<String>,
}

async fn commit_recovery_handoff(
    sink: &EventSink,
    job: &Job,
    reason: &str,
) -> Result<String, RuntimeError> {
    let sanitized_reason = sanitize_failure_message(reason);
    let run_ordinal = job.run["ordinal"].as_i64().unwrap_or(1);
    let upper = run_ordinal.saturating_sub(1);
    let to_pt_lookup = job.run["providerThreadId"].as_str().unwrap_or_default();
    let data: RecoveryReadData = sink
        .kernel()
        .read(|db| {
            let now: String =
                db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?;
            let ordinal: i64 = db.query_row(
                "SELECT coalesce(max(ordinal)+1, ?3) FROM orchestration_v2_projection_turn_items \
                 WHERE thread_id=?1 AND run_id=?2",
                (&job.thread, job.run["id"].as_str(), job.ordinal),
                |r| r.get(0),
            )?;
            let lower = context_boundary_ordinal(db, &job.thread)?;
            let header = format!(
                "The previous native provider session could not be resumed ({sanitized_reason}). \
                 Continue seamlessly on a fresh session using this recovered thread history."
            );
            let target_window =
                lookup_target_context_window_tokens(db, &job.thread, to_pt_lookup, &job.run)?;
            let byte_cap = effective_handoff_byte_cap(target_window, job.base_prompt.len());
            let built = build_handoff_context(
                db,
                &job.thread,
                lower.max(1),
                upper,
                "full_thread_summary",
                Some(&header),
                byte_cap,
            )?;
            let pt_raw: Option<String> = db.query_row(
                "SELECT (SELECT payload_json FROM orchestration_v2_projection_provider_threads \
                 WHERE thread_id=?1 AND provider_thread_id=?2)",
                (&job.thread, job.run["providerThreadId"].as_str()),
                |r| r.get(0),
            )?;
            let existing_handoff_item: Option<(String, i64, String)> = db
                .query_row(
                    "SELECT turn_item_id, ordinal, payload_json \
                     FROM orchestration_v2_projection_turn_items \
                     WHERE thread_id=?1 AND run_id=?2 AND type='handoff' \
                     ORDER BY ordinal ASC LIMIT 1",
                    (&job.thread, job.run["id"].as_str()),
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let prior_handoff_id = existing_handoff_item
                .as_ref()
                .and_then(|(_, _, raw)| serde_json::from_str::<Value>(raw).ok())
                .and_then(|v| v["contextHandoffId"].as_str().map(str::to_owned))
                .or_else(|| job.run["contextHandoffId"].as_str().map(str::to_owned));
            let prior_handoff_raw: Option<String> = if let Some(pid) = prior_handoff_id {
                db.query_row(
                    "SELECT payload_json FROM orchestration_v2_projection_context_handoffs \
                     WHERE thread_id=?1 AND context_handoff_id=?2",
                    (&job.thread, pid),
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };
            Ok(RecoveryReadData {
                now,
                ordinal,
                lower,
                built,
                pt_raw,
                existing_handoff_item,
                prior_handoff_raw,
            })
        })
        .map_err(super::error)?;
    let RecoveryReadData {
        now, ordinal, lower, mut built, pt_raw, existing_handoff_item, prior_handoff_raw,
    } = data;
    let nonce = format!("recovery:{:024x}", rand::random::<u128>());
    let handoff_id = format!("handoff:{nonce}");
    let prompt_text = built.as_ref().map(|b| b.summary_text.clone()).unwrap_or_default();
    let sources = built.as_mut().map(|b| std::mem::take(&mut b.sources)).unwrap_or_default();
    let from_provider_thread_ids = sources.provider_threads;
    let to_provider_thread_id = job.run["providerThreadId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("pt-recovery")
        .to_owned();
    let to_provider_instance_id = job.run["providerInstanceId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(job.driver.as_str())
        .to_owned();
    // Resetting a remote session with no local history still has a native origin.
    let from_provider_instance_ids = if built.is_none() {
        vec![to_provider_instance_id.clone()]
    } else {
        sources.instances
    };
    let cov_from = built.as_ref().map_or(lower, |b| b.from_ordinal).max(1);
    let cov_to = built.as_ref().map_or(upper, |b| b.to_ordinal).max(cov_from);
    let mut events = Vec::new();
    let mut push_evt = |event_type: &str, payload: Value| {
        events.push(OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt:{nonce}:{}", events.len()),
                thread_id: job.thread.clone(),
                run_id: job.run["id"].as_str().map(str::to_owned),
                node_id: job.node["id"].as_str().map(str::to_owned),
                driver: Some(job.driver.clone()),
                provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
                raw_event_id: None,
                occurred_at: now.clone(),
            },
            event_type: event_type.into(),
            payload,
        });
    };
    if let Some(raw) = pt_raw
        && let Ok(mut pt) = serde_json::from_str::<Value>(&raw)
    {
        pt["nativeThreadRef"] = Value::Null;
        pt["updatedAt"] = json!(now);
        append_handoff_id(&mut pt, &handoff_id);
        push_evt("provider-thread.updated", pt);
    }
    if let Some(raw) = prior_handoff_raw
        && let Ok(mut prev) = serde_json::from_str::<Value>(&raw)
        && prev["id"].as_str().is_some_and(|id| id != handoff_id)
        && prev["threadId"] == job.thread
        && prev["summaryText"].is_string()
    {
        prev["status"] = json!("superseded");
        prev["updatedAt"] = json!(now);
        push_evt("context-handoff.updated", prev);
    }
    let mut handoff_payload = json!({
        "id": handoff_id, "threadId": job.thread, "targetRunId": job.run["id"],
        "fromProviderThreadIds": from_provider_thread_ids, "toProviderThreadId": to_provider_thread_id,
        "coveredRunOrdinals": {"from": cov_from, "to": cov_to},
        "strategy": "full_thread_summary", "status": "ready",
        "summaryMessageId": null, "summaryText": prompt_text,
        "createdByProviderInstanceId": null, "createdAt": now, "updatedAt": now,
    });
    if let Some(b) = built {
        handoff_payload["history"] = json!({
            "messages": b.selected_items, "coverage": b.coverage,
            "omittedItems": b.omitted_count, "omittedItemIds": b.omitted_item_ids,
        });
    }
    push_evt("context-handoff.updated", handoff_payload);
    let existing_val = existing_handoff_item
        .as_ref()
        .and_then(|(_, _, raw)| serde_json::from_str::<Value>(raw).ok());
    let (item_id, item_ordinal) = existing_handoff_item
        .map_or_else(|| (format!("item:{nonce}"), ordinal), |(id, ord, _)| (id, ord));
    let started_at = existing_val
        .as_ref()
        .and_then(|v| v["startedAt"].as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&now);
    let mut item_payload = json!({
        "id": item_id, "type": "handoff", "threadId": job.thread, "runId": job.run["id"],
        "nodeId": job.node["id"], "providerThreadId": to_provider_thread_id,
        "providerTurnId": null, "nativeItemRef": null, "parentItemId": null,
        "ordinal": item_ordinal, "status": "completed", "title": "Recovered context",
        "contextHandoffId": handoff_id, "fromProviderThreadIds": from_provider_thread_ids,
        "toProviderThreadId": to_provider_thread_id, "fromProviderInstanceIds": from_provider_instance_ids,
        "fromModelSelections": sources.models,
        "toProviderInstanceId": to_provider_instance_id, "strategy": "full_thread_summary",
        "summary": format!("Recovered conversation context after session reset ({sanitized_reason})."),
        "startedAt": started_at, "completedAt": now, "updatedAt": now,
    });
    if let Some(to_model) = existing_val
        .as_ref()
        .and_then(|v| v["toModel"].as_str())
        .or_else(|| job.effective_selection()["model"].as_str())
        .filter(|s| !s.trim().is_empty())
    {
        item_payload["toModel"] = json!(to_model);
    }
    push_evt("turn-item.updated", item_payload);
    sink.commit_command(CommitCommandInput {
        command_id: nonce, command_type: "provider.event".into(), aggregate_kind: "thread".into(),
        aggregate_id: job.thread.clone(), occurred_at: now, actor_kind: "provider".into(),
        events, effects: vec![], cancel_outbox: None, barrier_threads: vec![],
    })
    .await?;
    Ok(if prompt_text.is_empty() {
        job.base_prompt.clone()
    } else {
        format!("{prompt_text}\n\nCurrent user message:\n{}", job.base_prompt)
    })
}

async fn resolve_codex_home(
    handler: &Handler,
    instance: &str,
    meta: Option<&super::programs::ProgramMeta>,
) -> Option<PathBuf> {
    let base = meta
        .and_then(|m| m.home_path.clone())
        .or_else(|| handler.codex_home.clone().filter(|_| instance == "codex"));
    let Some(shadow) = meta.and_then(|m| m.shadow_home_path.clone()) else {
        return base;
    };
    let shared = base.or_else(|| {
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(|h| PathBuf::from(h).join(".codex"))
            .filter(|p| p.is_dir())
    });
    if let Some(shared_dir) = shared
        && shared_dir != shadow
        && shared_dir.is_dir()
    {
        if coop_sandbox::ShadowHomeSynchronizer::new()
            .materialize_codex_shadow_home(&shared_dir, &shadow)
            .await
            .is_ok()
        {
            return Some(shadow);
        }
        return Some(shared_dir);
    }
    Some(shadow).filter(|p| p.is_dir()).or(None)
}

pub(super) struct CodexLaunch {
    pub executable: PathBuf,
    pub home: Option<PathBuf>,
    pub environment: Vec<(String, String)>,
}

async fn prepare_managed_skills(meta: Option<&super::programs::ProgramMeta>) -> ExecResult {
    if let Some(meta) = meta
        && let Some(skills) = meta.managed_skills
    {
        let profile = meta.home_path.as_deref().ok_or("Missing managed profile")?;
        skills.prepare(profile).await.map_err(|_| "Cannot prepare managed skill directories")?;
    }
    Ok(())
}

pub(super) async fn codex_launch(
    handler: &Handler,
    instance: &str,
    program: Option<super::programs::Program>,
    meta: Option<&super::programs::ProgramMeta>,
) -> ExecResult<CodexLaunch> {
    let (executable, mut environment) = if let Some(p) = program {
        (p.path, p.environment)
    } else {
        (handler.executable.clone().ok_or("Codex is unavailable")?, Vec::new())
    };
    prepare_managed_skills(meta).await?;
    let home = resolve_codex_home(handler, instance, meta).await;
    if home.is_some() {
        environment.retain(|(k, _)| !k.eq_ignore_ascii_case("CODEX_HOME"));
    }
    Ok(CodexLaunch { executable, home, environment })
}

async fn run_provider_once(
    handler: &Handler,
    ctx: &EffectExecutionContext,
    job: &Job,
    state: &mut events::Turn<'_>,
) -> ExecResult {
    if *job.cancel.borrow() || ctx.is_cancelled() {
        return Err(ProviderExecError::Interrupted);
    }
    let instance = job
        .effective_selection()["instanceId"]
        .as_str()
        .or_else(|| job.run["providerInstanceId"].as_str())
        .ok_or("missing instance")?;
    let (mut program, meta) = handler.program_snapshot(instance, &job.driver)?;
    if let (Some(program), Some(meta)) = (&mut program, &meta) {
        super::cargo_slots::inject(&handler.sink, job, program, meta).await;
    }
    if *job.cancel.borrow() || ctx.is_cancelled() {
        return Err(ProviderExecError::Interrupted);
    }
    match job.driver.as_str() {
        "claudeAgent" => claude::execute(handler, program.as_ref(), job, ctx, state).await,
        "codex" => {
            let launch = cancellable(job, ctx, codex_launch(handler, instance, program, meta.as_ref())).await?;
            codex::execute(
                &launch.executable,
                job,
                ctx,
                state,
                launch.home.as_deref(),
                &launch.environment,
            )
            .await
        }
        _ => {
            let prog = program.as_ref().ok_or("unsupported provider")?;
            cancellable(job, ctx, prepare_managed_skills(meta.as_ref())).await?;
            native::execute(prog, meta.as_ref(), job, ctx, state).await
        }
    }
}

fn outcome_from_exec(res: &ExecResult) -> (&'static str, Option<&str>, EffectOutcome) {
    match res {
        Ok(()) => ("completed", None, EffectOutcome::Succeeded),
        Err(ProviderExecError::Interrupted) => ("interrupted", None, EffectOutcome::Cancelled),
        Err(err) => (
            "failed",
            err.as_reason(),
            EffectOutcome::Failed {
                reason: sanitize_failure_message(&err.to_string()),
            },
        ),
    }
}

fn expired_session(err: &str, has_started: bool) -> bool {
    if err == "OpenCode permissions changed; fresh context required" {
        return true;
    }
    let detail = err.to_ascii_lowercase();
    if [
        "authentication",
        "unauthorized",
        "forbidden",
        "invalid api key",
        "quota",
        "rate limit",
        "billing",
        "network",
        "timed out",
        "connection refused",
    ]
    .iter()
    .any(|marker| detail.contains(marker))
    {
        return false;
    }
    if !has_started
        && ((detail.contains("unexpected claude cli exit:")
            && (detail.ends_with("exit code: 1") || detail.ends_with("exit status: 1")))
            || err == claude::STARTUP_PIPE_CLOSED)
    {
        return true;
    }
    [
        "session expired",
        "session not found",
        "invalid session",
        "unknown session",
        "thread not found",
        "no rollout",
        "conversation not found",
        "no conversation",
        "does not exist",
        "corrupt",
        "codex rejected thread/resume",
        "session/load",
        "session/resume",
        "stale",
        "missing",
        "404",
        "fresh context required",
        "cannot resume",
        "failed to resume",
    ]
    .iter()
    .any(|marker| detail.contains(marker))
}

#[test]
fn claude_resume_recovers_only_before_the_turn_starts() -> Result<(), &'static str> {
    use std::io::{Error, ErrorKind};

    let error = claude::startup_error(Error::from(ErrorKind::BrokenPipe).into());
    let ProviderExecError::Failed(message) = error else {
        return Err("expected Claude startup error");
    };
    assert!(expired_session(&message, false));
    assert!(!expired_session(&message, true));
    assert!(!expired_session("Claude startup failed: permission denied", false));
    assert!(!expired_session("Claude stream error: Broken pipe", false));
    Ok(())
}

pub(super) async fn execute_with_recovery(
    handler: &Handler,
    ctx: &EffectExecutionContext,
    job: &Job,
) -> Result<EffectOutcome, RuntimeError> {
    let mut recovered_job: Option<Job> = None;
    if job.needs_recovery_handoff && !job.requested_compaction() {
        let prompt = commit_recovery_handoff(&handler.sink, job, "workspace root changed").await?;
        recovered_job = Some(job.for_recovery(prompt));
    }
    let active_job = recovered_job.as_ref().unwrap_or(job);
    let mut state = events::Turn::new(&handler.sink, ctx, active_job);
    // The provider future contains the largest protocol state machine. Keep it out
    // of the recovery frame so join/select callers don't copy it onto their stack.
    let result = Box::pin(run_provider_once(handler, ctx, active_job, &mut state)).await;

    let retry_failed_id = if let Err(ProviderExecError::Failed(ref err)) = result
        && expired_session(err, state.has_started())
        && state.pending_approval.is_none()
        && !state.has_meaningful_progress()
        && !state.had_policy_denial()
        && !active_job.requested_compaction()
        && active_job.resume.is_some()
        && !*job.cancel.borrow()
        && !ctx.is_cancelled()
    {
        Some(active_job.resume.clone())
    } else {
        None
    };

    if let Some(failed_native_id) = retry_failed_id {
        let prompt = commit_recovery_handoff(&handler.sink, active_job, "native session expired").await?;
        let retry_job = active_job.for_recovery(prompt);
        let mut retry_state = events::Turn::new(&handler.sink, ctx, &retry_job);
        if state.has_started() {
            retry_state.reuse_local_turn_id(state.local_turn_id());
        }
        let mut retry_res =
            Box::pin(run_provider_once(handler, ctx, &retry_job, &mut retry_state)).await;
        if retry_res.is_ok()
            && failed_native_id.is_some()
            && retry_state.thread_id == failed_native_id
        {
            retry_res = Err("Provider returned the same stale session during recovery".into());
        }
        return publish_outcome(&retry_job, &mut retry_state, retry_res).await;
    }

    publish_outcome(active_job, &mut state, result).await
}

// A recovered job shares its original run and steering inbox. Close admission
// before either terminal publication can trigger automatic queue delivery.
pub(super) async fn publish_outcome(
    job: &Job,
    state: &mut events::Turn<'_>,
    result: ExecResult,
) -> Result<EffectOutcome, RuntimeError> {
    job.steering.finish()?;
    let result = state.terminal_result(result);
    let (status, reason, outcome) = outcome_from_exec(&result);
    state.publish(status, reason).await?;
    Ok(outcome)
}
