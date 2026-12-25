//! Single-turn transparent resume recovery, outer start-failed safety net, and Codex shadow home sync.
use std::path::PathBuf;

use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::CommandEnvelope;
use serde_json::{Value, json};

use super::{Handler, Job, claude, codex, events, native};
use crate::{
    CommitCommandInput, EffectExecutionContext, EffectOutcome, EventSink, RuntimeError,
    event_sink::commit_tx::branch::handoff_budget::{
        HANDOFF_BYTE_CAP, build_handoff_context, context_boundary_ordinal,
    },
};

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
    let mut fields = serde_json::Map::new();
    fields.insert("runId".into(), json!(run_id));
    fields.insert("failure".into(), json!(reason));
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

async fn commit_recovery_handoff(
    sink: &EventSink,
    job: &Job,
    reason: &str,
) -> Result<String, RuntimeError> {
    let run_ordinal = job.run["ordinal"].as_i64().unwrap_or(1);
    let upper = run_ordinal.saturating_sub(1);
    let (now, ordinal, built, pt_raw): (String, i64, Option<_>, Option<String>) = sink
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
                "The previous native provider session could not be resumed ({reason}). \
                 Continue seamlessly on a fresh session using this recovered thread history."
            );
            let built = build_handoff_context(
                db,
                &job.thread,
                lower,
                upper,
                "full_thread_summary",
                Some(&header),
                HANDOFF_BYTE_CAP,
            )?;
            let pt_raw: Option<String> = db.query_row(
                "SELECT (SELECT payload_json FROM orchestration_v2_projection_provider_threads \
                 WHERE thread_id=?1 AND provider_thread_id=?2)",
                (&job.thread, job.run["providerThreadId"].as_str()),
                |r| r.get(0),
            )?;
            Ok((now, ordinal, built, pt_raw))
        })
        .map_err(super::error)?;
    let nonce = format!("recovery:{:024x}", rand::random::<u128>());
    let handoff_id = format!("handoff:{nonce}");
    let prompt_text = built.as_ref().map(|b| b.summary_text.clone()).unwrap_or_default();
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
        push_evt("provider-thread.updated", pt);
    }
    push_evt(
        "context-handoff.updated",
        json!({
            "id": handoff_id,
            "threadId": job.thread,
            "targetRunId": job.run["id"],
            "runId": job.run["id"],
            "nodeId": job.node["id"],
            "fromProviderThreadIds": built.as_ref().map_or_else(Vec::new, |b| b.from_provider_thread_ids.clone()),
            "toProviderThreadId": job.run["providerThreadId"],
            "strategy": "full_thread_summary",
            "status": "applied",
            "sourceRunRange": built.as_ref().map(|b| json!({"fromOrdinal": b.from_ordinal, "toOrdinal": b.to_ordinal})),
            "selectedItems": built.as_ref().map_or_else(Vec::new, |b| b.selected_items.clone()),
            "omittedItemCount": built.as_ref().map_or(0, |b| b.omitted_count),
            "omittedItemIds": built.as_ref().map_or_else(Vec::new, |b| b.omitted_item_ids.clone()),
            "summaryText": prompt_text,
            "payload": {"title": "Recovered context", "reason": reason, "text": prompt_text},
            "createdAt": now,
            "updatedAt": now,
        }),
    );
    push_evt(
        "turn-item.updated",
        json!({
            "id": format!("handoff:{nonce}"),
            "type": "handoff",
            "threadId": job.thread,
            "runId": job.run["id"],
            "nodeId": job.node["id"],
            "providerThreadId": job.run["providerThreadId"],
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "completed",
            "title": "Recovered context",
            "handoffId": handoff_id,
            "summary": format!("Recovered conversation context after session reset ({reason})."),
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
        }),
    );
    sink.commit_command(CommitCommandInput {
        command_id: nonce,
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: job.thread.clone(),
        occurred_at: now,
        actor_kind: "provider".into(),
        events,
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    })
    .await?;
    Ok(if prompt_text.is_empty() {
        job.text.clone()
    } else {
        format!("{prompt_text}\n\nCurrent user message:\n{}", job.text)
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

async fn run_provider_once(
    handler: &Handler,
    ctx: &EffectExecutionContext,
    job: &Job,
    state: &mut events::Turn<'_>,
) -> Result<(), &'static str> {
    let instance = job
        .effective_selection()["instanceId"]
        .as_str()
        .or_else(|| job.run["providerInstanceId"].as_str())
        .ok_or("missing instance")?;
    let program = handler.programs.read().get(instance).cloned();
    let meta = handler.meta.read().get(instance).cloned();
    match job.driver.as_str() {
        "claudeAgent" => claude::execute(handler, job, ctx, state).await,
        "codex" => {
            let exe = program
                .as_ref()
                .map(|p| p.path.clone())
                .or_else(|| handler.executable.clone())
                .ok_or("Codex is unavailable")?;
            let codex_home = resolve_codex_home(handler, instance, meta.as_ref()).await;
            let mut vars = program
                .as_ref()
                .map_or_else(Vec::new, |p| p.environment.clone());
            if codex_home.is_some() {
                vars.retain(|(k, _)| !k.eq_ignore_ascii_case("CODEX_HOME"));
            }
            codex::execute(
                &exe,
                job,
                ctx,
                state,
                codex_home.as_deref(),
                &vars,
            )
            .await
        }
        _ => {
            let prog = program.as_ref().ok_or("unsupported provider")?;
            native::execute(prog, meta.as_ref(), job, ctx, state).await
        }
    }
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
    let mut result = run_provider_once(handler, ctx, active_job, &mut state).await;

    let retry_failed_id = if let Err(err) = result
        && err != "interrupted"
        && !state.has_started()
        && !active_job.requested_compaction()
        && active_job.resume.is_some()
        && !*job.cancel.borrow()
        && !ctx.is_cancelled()
    {
        Some((active_job.resume.clone(), err))
    } else {
        None
    };

    if let Some((failed_native_id, err)) = retry_failed_id {
        let prompt = commit_recovery_handoff(&handler.sink, active_job, err).await?;
        let retry_job = active_job.for_recovery(prompt);
        let mut retry_state = events::Turn::new(&handler.sink, ctx, &retry_job);
        let mut retry_res = run_provider_once(handler, ctx, &retry_job, &mut retry_state).await;
        if retry_res.is_ok()
            && failed_native_id.is_some()
            && retry_state.thread_id == failed_native_id
        {
            retry_res = Err("Provider returned the same stale session during recovery");
        }
        let retry_res = retry_res.and_then(|()| retry_state.compaction.confirm(&retry_job));
        let status = match &retry_res {
            Ok(()) => "completed",
            Err("interrupted") => "interrupted",
            Err(_) => "failed",
        };
        job.steering.finish()?;
        retry_state.publish(status, retry_res.err()).await?;
        return Ok(match retry_res {
            Ok(()) => EffectOutcome::Succeeded,
            Err("interrupted") => EffectOutcome::Cancelled,
            Err(reason) => EffectOutcome::Failed {
                reason: reason.into(),
            },
        });
    }

    result = result.and_then(|()| state.compaction.confirm(active_job));
    let status = match &result {
        Ok(()) => "completed",
        Err("interrupted") => "interrupted",
        Err(_) => "failed",
    };
    job.steering.finish()?;
    state.publish(status, result.err()).await?;
    Ok(match result {
        Ok(()) => EffectOutcome::Succeeded,
        Err("interrupted") => EffectOutcome::Cancelled,
        Err(reason) => EffectOutcome::Failed {
            reason: reason.into(),
        },
    })
}
