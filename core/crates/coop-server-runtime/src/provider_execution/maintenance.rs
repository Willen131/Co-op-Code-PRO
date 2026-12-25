//! Consume session-control, cleanup, restart, and delegated-stop outbox effects so Primary lane never stalls.
use std::collections::BTreeSet;
use std::sync::Arc;

use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{CommandEnvelope, OutboxEffectType};
use serde_json::{Map, Value, json};

use super::Handler;
use crate::{EffectExecutionContext, EffectOutcome, RuntimeError};

pub type CleanupHook = Arc<dyn Fn(OutboxEffectType, &str, &Value) + Send + Sync>;

pub(super) fn is_maintenance_effect(ty: OutboxEffectType) -> bool {
    matches!(
        ty,
        OutboxEffectType::ProviderSessionApplyModelSelection
            | OutboxEffectType::ProviderSessionApplyRuntimePolicy
            | OutboxEffectType::ProviderSessionApplyThreadTitle
            | OutboxEffectType::ProviderSessionDetach
            | OutboxEffectType::DelegatedTasksStop
            | OutboxEffectType::TerminalCleanup
            | OutboxEffectType::ScheduledTasksCleanup
            | OutboxEffectType::PreviewCleanup
            | OutboxEffectType::AttachmentCleanup
            | OutboxEffectType::ProviderTurnRestart
    )
}

pub(super) async fn execute(
    handler: &Handler,
    ctx: &EffectExecutionContext,
) -> Result<EffectOutcome, RuntimeError> {
    ctx.heartbeat()?;
    let tid = ctx.effect.thread_id.as_str();
    let payload = &ctx.effect.payload;
    match ctx.effect.effect_type {
        OutboxEffectType::ProviderSessionApplyModelSelection
        | OutboxEffectType::ProviderSessionApplyRuntimePolicy
        | OutboxEffectType::ProviderSessionApplyThreadTitle => Ok(EffectOutcome::Succeeded),
        OutboxEffectType::ProviderSessionDetach => {
            interrupt_prior_thread_jobs(handler, tid, ctx.effect.rowid);
            let sid = payload["providerSessionId"].as_str().map(str::to_owned);
            let tid_owned = tid.to_owned();
            let _ = handler.sink.kernel().submit_write(move |tx| {
                if let Some(sid) = sid {
                    tx.execute(
                        "UPDATE orchestration_v2_projection_provider_sessions \
                         SET status='stopped', updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                         WHERE provider_session_id=?1 AND status<>'stopped'",
                        [sid],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE orchestration_v2_projection_provider_sessions \
                         SET status='stopped', updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                         WHERE thread_id=?1 AND status<>'stopped'",
                        [tid_owned],
                    )?;
                }
                Ok(())
            });
            Ok(EffectOutcome::Succeeded)
        }
        OutboxEffectType::ProviderTurnRestart => {
            let target_run = payload["targetRunId"]
                .as_str()
                .or_else(|| payload["runId"].as_str());
            interrupt_thread_jobs(handler, tid, target_run);
            Ok(EffectOutcome::Succeeded)
        }
        OutboxEffectType::DelegatedTasksStop => {
            stop_delegated_children(handler, ctx).await?;
            Ok(EffectOutcome::Succeeded)
        }
        OutboxEffectType::ScheduledTasksCleanup => {
            let tid_owned = tid.to_owned();
            let _ = handler.sink.kernel().submit_write(move |tx| {
                let deleted: bool = tx.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads \
                     WHERE thread_id=?1 AND deleted_at IS NULL)",
                    [&tid_owned],
                    |r| r.get(0),
                )?;
                if deleted {
                    tx.execute("DELETE FROM scheduled_tasks WHERE thread_id=?1", [&tid_owned])?;
                }
                Ok(())
            });
            invoke_cleanup_hook(handler, ctx.effect.effect_type, tid, payload);
            Ok(EffectOutcome::Succeeded)
        }
        OutboxEffectType::TerminalCleanup
        | OutboxEffectType::PreviewCleanup
        | OutboxEffectType::AttachmentCleanup => {
            invoke_cleanup_hook(handler, ctx.effect.effect_type, tid, payload);
            Ok(EffectOutcome::Succeeded)
        }
        _ => Ok(EffectOutcome::Succeeded),
    }
}

fn interrupt_prior_thread_jobs(handler: &Handler, tid: &str, detach_rowid: i64) {
    let tid_owned = tid.to_owned();
    let newer: BTreeSet<String> = handler
        .sink
        .kernel()
        .read(move |db| {
            let mut stmt = db.prepare(
                "SELECT effect_id FROM orchestration_v2_effect_outbox \
                 WHERE thread_id=?1 AND status='pending' AND rowid>?2",
            )?;
            Ok(stmt
                .query_map((tid_owned, detach_rowid), |r| r.get(0))?
                .collect::<Result<BTreeSet<_>, _>>()?)
        })
        .unwrap_or_default();
    let jobs = handler.jobs.lock();
    for (eff_id, job) in jobs.iter() {
        if job.thread == tid && !newer.contains(eff_id) {
            job.cancel.send_replace(true);
        }
    }
}

fn interrupt_thread_jobs(handler: &Handler, tid: &str, run_id: Option<&str>) {
    let jobs = handler.jobs.lock();
    for job in jobs.values() {
        if job.thread == tid && run_id.is_none_or(|rid| job.run["id"].as_str() == Some(rid)) {
            job.cancel.send_replace(true);
        }
    }
}

fn invoke_cleanup_hook(handler: &Handler, ty: OutboxEffectType, tid: &str, payload: &Value) {
    if let Some(hook) = handler.cleanup_hook.lock().clone() {
        hook(ty, tid, payload);
    }
}

async fn stop_delegated_children(
    handler: &Handler,
    ctx: &EffectExecutionContext,
) -> Result<(), RuntimeError> {
    let tid = ctx.effect.thread_id.clone();
    let mut children = BTreeSet::new();
    if let Some(arr) = ctx.effect.payload["childThreadIds"].as_array() {
        for v in arr {
            if let Some(id) = v.as_str().filter(|s| !s.is_empty()) {
                children.insert(id.to_owned());
            }
        }
    }
    let queried: Vec<String> = handler
        .sink
        .kernel()
        .read(move |db| {
            let mut stmt = db.prepare(
                "SELECT DISTINCT child_thread_id FROM orchestration_v2_projection_subagents \
                 WHERE thread_id=?1 AND origin='app_owned' AND status IN ('pending','running','waiting') \
                   AND child_thread_id IS NOT NULL",
            )?;
            Ok(stmt
                .query_map([tid], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap_or_default();
    children.extend(queried);
    let now: String = handler
        .sink
        .kernel()
        .read(|db| Ok(db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?))
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into());
    for child in children {
        interrupt_thread_jobs(handler, &child, None);
        let cmd_id = format!("cascade-stop:{}:{child}", ctx.effect.effect_id);
        let mut fields = Map::new();
        fields.insert("stopDelegatedTasks".into(), json!(true));
        let sink = handler.sink.clone();
        let now_c = now.clone();
        let _ = tokio::task::spawn_blocking(move || {
            sink.decide_and_commit(CommandEnvelope {
                command_id: cmd_id,
                thread_id: child,
                command: OrchestrationCommand {
                    command_type: "thread.stop".into(),
                    fields,
                },
                occurred_at: now_c,
                existing_receipt: None,
                max_runtime_mode_ceiling: None,
                parent_read_only: false,
            })
        })
        .await;
    }
    Ok(())
}
