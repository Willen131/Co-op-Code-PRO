//! Dispatch session control, cleanup, restart and delegated-stop effects.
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
            | OutboxEffectType::ProviderTurnInterrupt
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
        OutboxEffectType::ProviderTurnInterrupt => {
            if let Some(run) = payload["runId"].as_str() {
                interrupt_thread_jobs(handler, tid, Some(run));
            } else {
                interrupt_prior_thread_jobs(handler, tid, ctx.effect.rowid)?;
            }
            Ok(EffectOutcome::Succeeded)
        }
        OutboxEffectType::ProviderSessionDetach => {
            interrupt_prior_thread_jobs(handler, tid, ctx.effect.rowid)?;
            let sid = payload["providerSessionId"].as_str().map(str::to_owned);
            let tid_owned = tid.to_owned();
            let control = ctx.effect.rowid;
            handler
                .sink
                .kernel()
                .submit_write(move |tx| {
                    tx.execute(
                        "UPDATE orchestration_v2_projection_provider_sessions
                     SET status='stopped', updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE status<>'stopped' AND (?1 IS NULL OR provider_session_id=?1)
                       AND ((thread_id IS NULL AND ?1 IS NOT NULL) OR
                         (thread_id=?2 AND NOT EXISTS (
                           SELECT 1 FROM orchestration_v2_effect_outbox
                           WHERE thread_id=?2 AND rowid>?3 AND effect_type='provider-turn.start'
                             AND status IN ('running','succeeded'))))",
                        (sid, tid_owned, control),
                    )?;
                    Ok(())
                })
                .map_err(super::error)?;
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
                    tx.execute(
                        "DELETE FROM scheduled_tasks WHERE thread_id=?1",
                        [&tid_owned],
                    )?;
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

fn interrupt_prior_thread_jobs(
    handler: &Handler,
    tid: &str,
    control_rowid: i64,
) -> Result<(), RuntimeError> {
    let tid_owned = tid.to_owned();
    // A later Primary job may already be running when this Control effect executes.
    let prior: BTreeSet<String> = handler
        .sink
        .kernel()
        .read(move |db| {
            let mut stmt = db.prepare(
                "SELECT effect_id FROM orchestration_v2_effect_outbox \
                 WHERE thread_id=?1 AND status IN ('pending','running') AND rowid<?2",
            )?;
            Ok(stmt
                .query_map((tid_owned, control_rowid), |r| r.get(0))?
                .collect::<Result<BTreeSet<_>, _>>()?)
        })
        .map_err(super::error)?;
    let jobs = handler.jobs.lock();
    for (eff_id, job) in jobs.iter() {
        if job.thread == tid && prior.contains(eff_id) {
            job.cancel.send_replace(true);
        }
    }
    Ok(())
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
    let legacy;
    let targets = if let Some(saved) = ctx.effect.payload["targets"].as_array() {
        saved
    } else {
        // A pre-upgrade row needs proof that the delegated run preceded this stop.
        let effect=&ctx.effect;
        legacy = handler.sink.kernel().read(|db| {
            let mut stmt=db.prepare("SELECT DISTINCT s.child_thread_id,s.subagent_id,r.run_id
              FROM orchestration_v2_projection_subagents s
              JOIN orchestration_v2_projection_runs r ON r.thread_id=s.child_thread_id
              JOIN orchestration_v2_effect_outbox o ON o.thread_id=r.thread_id
              WHERE s.thread_id=?1 AND s.origin='app_owned'
              AND s.status IN ('pending','running','waiting')
              AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
              AND o.effect_type='provider-turn.start' AND o.rowid<?2
              AND json_extract(o.payload_json,'$.runId')=r.run_id")?;
            let mut targets=Vec::new();
            let mut rows=stmt.query((&effect.thread_id,effect.rowid))?;
            while let Some(row)=rows.next()? {
                let child:String=row.get(0)?;
                if effect.payload["childThreadIds"].as_array().is_some_and(|ids| !ids.iter().any(|id|id==&child)) {
                    continue;
                }
                targets.push(json!({"child":child,"task":row.get::<_,String>(1)?,"run":row.get::<_,String>(2)?}));
            }
            Ok(targets)
        }).map_err(super::error)?;
        &legacy
    };
    for target in targets {
        let child = target["child"]
            .as_str()
            .ok_or_else(|| super::error("missing child"))?
            .to_owned();
        let run = target["run"]
            .as_str()
            .ok_or_else(|| super::error("missing child run"))?
            .to_owned();
        let task = target["task"]
            .as_str()
            .ok_or_else(|| super::error("missing task"))?;
        let parent = &ctx.effect.thread_id;
        let now = handler.sink.kernel().read(|db| {
            use rusqlite::OptionalExtension;
            Ok(db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')
                FROM orchestration_v2_projection_subagents s JOIN orchestration_v2_projection_runs r
                ON r.thread_id=s.child_thread_id WHERE s.thread_id=?1 AND s.subagent_id=?2
                AND s.child_thread_id=?3 AND r.run_id=?4 AND s.origin='app_owned'
                AND r.status IN ('pending','preparing','starting','running','waiting','compacting','releasing','interrupting')",
                (parent,task,&child,&run), |r|r.get::<_,String>(0)).optional()?)
        }).map_err(super::error)?;
        let Some(now) = now else { continue };
        let mut fields = Map::new();
        fields.insert("stopDelegatedTasks".into(), json!(true));
        fields.insert("runId".into(), json!(run));
        let sink = handler.sink.clone();
        let cmd = CommandEnvelope {
            command_id: format!("cascade-stop:{}:{child}:{run}", ctx.effect.effect_id),
            thread_id: child.clone(),
            command: OrchestrationCommand {
                command_type: "thread.stop".into(),
                fields,
            },
            occurred_at: now,
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        };
        tokio::task::spawn_blocking(move || sink.decide_and_commit(cmd))
            .await
            .map_err(super::error)?
            .map_err(super::error)?;
        interrupt_thread_jobs(handler, &child, Some(&run));
    }
    Ok(())
}
