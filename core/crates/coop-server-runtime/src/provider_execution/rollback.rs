//! Rollback is destructive. Admit fresh commits only and never retry a claimed native rewind.
use super::*;
use crate::{
    CommitCommandInput,
    event_sink::commit_tx::rollback::{Target, load},
};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_sqlite::SqliteError;
use rusqlite::OptionalExtension;
use serde_json::json;
use std::collections::HashSet;
mod native;
#[cfg(test)]
mod tests;

pub(super) type Pending = Arc<Mutex<HashSet<String>>>;

fn failure(reason: impl ToString) -> RuntimeError {
    RuntimeError::Effect {
        effect: "provider-thread.rollback".into(),
        reason: reason.to_string(),
    }
}

impl ProviderExecution {
    pub fn submit_rollback(&self, commit: &CommitCommandResult) -> Result<(), RuntimeError> {
        let request = commit
            .events
            .iter()
            .find(|e| e.event.event_type == "checkpoint.rollback-requested")
            .ok_or_else(|| failure("missing rollback request"))?;
        if !commit.committed
            || request.sequence.as_i64() < self.first_sequence
            || self.pool.is_stopped()
        {
            return Err(failure("replayed or unavailable rollback"));
        }
        let id:Option<String>=self.sink.kernel().read(|db|Ok(db.query_row(
            "SELECT o.effect_id FROM orchestration_v2_effect_outbox o JOIN orchestration_events e
             ON e.command_id=o.command_id AND e.stream_id=o.thread_id
             WHERE e.sequence=?1 AND e.event_type='checkpoint.rollback-requested'
               AND o.command_id=?2 AND o.thread_id=?3 AND o.effect_type='provider-thread.rollback'
               AND o.status='pending' AND o.attempt_count=0",
            (request.sequence.as_i64(),request.command_id.as_deref(),&request.event.base.thread_id),|r|r.get(0)).optional()?)).map_err(failure)?;
        self.rollbacks
            .lock()
            .insert(id.ok_or_else(|| failure("missing live rollback"))?);
        self.pool.notify_available();
        Ok(())
    }
}

fn target(sink: &EventSink, ctx: &EffectExecutionContext) -> Result<Target, RuntimeError> {
    ctx.heartbeat()?;
    if ctx.is_cancelled() {
        return Err(failure("rollback cancelled"));
    }
    let p = &ctx.effect.payload;
    let t = sink
        .kernel()
        .read(|db| load(db, &ctx.effect.thread_id, p))
        .map_err(failure)?;
    if t.provider["id"] != p["providerThreadId"]
        || t.thread["rollbackRequestId"] != p["requestId"]
        || t.provider["providerInstanceId"] != p["providerInstanceId"]
    {
        return Err(failure("rollback target changed"));
    }
    Ok(t)
}

struct Restored {
    target: Target,
    clear_native_ref: bool,
    driver: String,
    stale: Vec<(u64, String)>,
}

fn revalidate(
    sink: &EventSink,
    ctx: &EffectExecutionContext,
    t: &Target,
) -> Result<(), RuntimeError> {
    let current = target(sink, ctx)?;
    if t.checkout != current.checkout
        || t.provider != current.provider
        || t.ordinal != current.ordinal
        || t.boundary != current.boundary
        || t.head != current.head
    {
        return Err(failure("rollback target changed during rewind"));
    }
    Ok(())
}

async fn restore(
    handler: &Handler,
    ctx: &EffectExecutionContext,
    files: &mut Option<coop_vcs::PreparedRewind>,
) -> Result<Restored, RuntimeError> {
    let sink = &handler.sink;
    let mut t = target(sink, ctx)?;
    let instance = t.provider["providerInstanceId"]
        .as_str()
        .ok_or_else(|| failure("missing instance"))?;
    let driver = t.provider["driver"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("codex")
        .to_owned();
    if matches!(driver.as_str(), "muse" | "grok") {
        return Err(failure("provider does not support rollback"));
    }
    let tid = &ctx.effect.thread_id;
    let mut stale_refs = Vec::new();
    if let Some((root, reference)) = &t.checkout {
        let stale = sink
            .kernel()
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT ordinal_within_scope,json_extract(payload_json,'$.ref')
                 FROM orchestration_v2_projection_checkpoints
                 WHERE thread_id=?1 AND scope_id=?2 AND status='ready' AND app_run_ordinal>?3",
                )?;
                Ok(stmt
                    .query_map((tid, &t.scope, t.ordinal), |r| {
                        Ok((r.get::<_, u64>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .map_err(failure)?;
        for (ordinal, stale_ref) in &stale {
            if stale_ref == reference
                || *stale_ref != coop_vcs::checkpoint_ref_for_scope(&t.scope, *ordinal)
            {
                return Err(failure("unexpected stale checkpoint reference"));
            }
        }
        for (ordinal, reference) in stale {
            if let Some(oid) = coop_vcs::VcsEngine::fast_read_head_and_ref(root, Some(&reference))
                .map_err(|_| failure("stale checkpoint unavailable"))?
                .target_oid
            {
                stale_refs.push((ordinal, oid));
            }
        }
        *files = Some(
            coop_vcs::VcsEngine::new()
                .prepare_rewind(root, reference)
                .await
                .map_err(|_| failure("checkpoint restore preflight failed"))?,
        );
    }
    let mut restore_files = || {
        revalidate(sink, ctx, &t)?;
        if let Some(plan) = files {
            plan.apply()
                .map_err(|_| failure("checkpoint restore failed"))?;
            revalidate(sink, ctx, &t)?;
        }
        Ok::<_, RuntimeError>(())
    };
    let ids: Vec<String> = sink
        .kernel()
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT json_extract(v.payload_json,'$.nativeTurnRef.nativeId')
                 FROM orchestration_v2_projection_provider_turns v
                 LEFT JOIN orchestration_v2_projection_run_attempts a ON a.thread_id=v.thread_id AND a.attempt_id=v.run_attempt_id
                 LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=v.thread_id AND r.run_id=a.run_id
                 WHERE v.thread_id=?1 AND v.provider_thread_id=?2 AND v.ordinal>?3
                   AND v.status IN ('completed','interrupted','failed','cancelled') AND coalesce(r.status,'')<>'rolled_back'
                   AND json_extract(v.payload_json,'$.nativeTurnRef.nativeId') IS NOT NULL
                   AND EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND ordinal>?4
                     AND status IN ('completed','interrupted','failed','cancelled')) ORDER BY v.ordinal DESC",
            )?;
            Ok(stmt
                .query_map((tid, t.provider["id"].as_str(), t.boundary, t.ordinal), |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .map_err(failure)?;
    let mut clear_native_ref = false;
    let mut override_head: Option<Value> = None;
    let native_id = t.provider["nativeThreadRef"]["nativeId"]
        .as_str()
        .filter(|s| !s.is_empty());
    match driver.as_str() {
        "codex" => {
            let (program, meta) = handler
                .program_snapshot(instance, &driver)
                .map_err(failure)?;
            if !ids.is_empty() {
                let native = native_id.ok_or_else(|| failure("missing native thread"))?;
                let launch = recovery::codex_launch(handler, instance, program, meta.as_ref())
                    .await
                    .map_err(failure)?;
                native::rewind(
                    &launch.executable,
                    native,
                    &ids,
                    launch.home.as_deref(),
                    &launch.environment,
                    || restore_files().map_err(|e| e.to_string().into()),
                )
                .await
                .map_err(failure)?;
            } else {
                restore_files()?;
            }
        }
        "claudeAgent" => {
            if let (Some(native), Some(boundary)) = (native_id, t.head["nativeId"].as_str()) {
                let cwd = t
                    .checkout
                    .as_ref()
                    .map(|(p, _)| p.clone())
                    .or_else(|| t.thread["worktreePath"].as_str().map(PathBuf::from))
                    .unwrap_or_else(|| PathBuf::from("."));
                let (_, meta) = handler
                    .program_snapshot(instance, &driver)
                    .map_err(failure)?;
                let cfg_dir = meta.and_then(|m| m.home_path);
                let history = coop_provider_claude::ClaudeHistory::from_config_or_env(
                    cfg_dir.as_deref(),
                    &cwd,
                )
                .map_err(|_| failure("Claude history unavailable"))?;
                restore_files()?;
                let uuid = history
                    .rollback(native, Some(boundary))
                    .map_err(|_| failure("Claude rollback boundary unavailable"))?;
                override_head =
                    Some(json!({"driver":"claudeAgent","nativeId":uuid,"strength":"strong"}));
            } else {
                restore_files()?;
                clear_native_ref = true;
            }
        }
        _ => {
            restore_files()?;
            clear_native_ref = true;
        }
    }
    revalidate(sink, ctx, &t)?;
    if let Some(head) = override_head {
        t.head = head;
    }
    Ok(Restored {
        target: t,
        stale: stale_refs,
        clear_native_ref,
        driver,
    })
}

fn updates(
    db: &rusqlite::Connection,
    tid: &str,
    restored: Restored,
    now: &str,
) -> Result<Vec<(&'static str, Value)>, SqliteError> {
    let t = restored.target;
    let mut pt = t.provider;
    pt["status"] = json!("idle");
    pt["nativeConversationHeadRef"] = t.head;
    if restored.clear_native_ref {
        pt["nativeThreadRef"] = Value::Null;
    }
    pt["lastRunOrdinal"] = json!((t.ordinal > 0).then_some(t.ordinal));
    pt["updatedAt"] = json!(now);
    let mut changes = vec![("provider-thread.updated", pt)];
    let parse = |raw: String| {
        serde_json::from_str::<Value>(&raw).map_err(|e| SqliteError::WriteRejected {
            reason: e.to_string(),
        })
    };
    let mut stale=db.prepare("SELECT payload_json FROM orchestration_v2_projection_checkpoints
        WHERE thread_id=?1 AND scope_id=?2 AND status='ready' AND app_run_ordinal>?3 ORDER BY ordinal_within_scope")?;
    for row in stale.query_map((tid, &t.scope, t.ordinal), |r| r.get(0))? {
        let mut checkpoint = parse(row?)?;
        checkpoint["status"] = json!("stale");
        changes.push(("checkpoint.captured", checkpoint));
    }
    let mut runs=db.prepare("SELECT r.payload_json,n.payload_json FROM orchestration_v2_projection_runs r
        LEFT JOIN orchestration_v2_projection_nodes n ON n.thread_id=r.thread_id AND n.run_id=r.run_id
        AND n.node_id=json_extract(r.payload_json,'$.rootNodeId')
        WHERE r.thread_id=?1 AND r.ordinal>?2 AND r.status IN ('completed','interrupted','failed','cancelled') ORDER BY r.ordinal")?;
    for row in runs.query_map((tid, t.ordinal), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })? {
        let (run, node) = row?;
        for (kind, raw) in [("run.updated", Some(run)), ("node.updated", node)] {
            if let Some(raw) = raw {
                let mut p = parse(raw)?;
                p["status"] = json!("rolled_back");
                p["completedAt"] = json!(now);
                changes.push((kind, p));
            }
        }
    }
    Ok(changes)
}

pub(super) async fn execute(
    handler: &Handler,
    ctx: &EffectExecutionContext,
) -> Result<EffectOutcome, RuntimeError> {
    let sink = &handler.sink;
    let mut files = None;
    let result = restore(handler, ctx, &mut files).await;
    let mut cleanup = None;
    ctx.heartbeat()?;
    let tid = &ctx.effect.thread_id;
    let request = &ctx.effect.payload["requestId"];
    let now: String = sink
        .kernel()
        .read(|db| {
            Ok(
                db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .map_err(failure)?;
    let mut event_driver = String::from("codex");
    let (outcome, changes) = match result {
        Ok(restored) => {
            event_driver = restored.driver.clone();
            if let Some((root, _)) = &restored.target.checkout {
                cleanup = Some((
                    root.clone(),
                    restored.target.scope.clone(),
                    restored.stale.clone(),
                ));
            }
            (
                EffectOutcome::Succeeded,
                sink.kernel()
                    .read(|db| updates(db, tid, restored, &now))
                    .map_err(failure)?,
            )
        }
        Err(err) => {
            let reason = match files.take().map(coop_vcs::PreparedRewind::compensate) {
                Some(Err(recovery)) => format!("{err}. {recovery}"),
                _ => err.to_string(),
            };
            (
                EffectOutcome::Failed {
                    reason: reason.clone(),
                },
                vec![(
                    "thread.metadata-updated",
                    json!({"rollbackFailure":{"requestId":request,"message":reason}}),
                )],
            )
        }
    };
    let id = format!("rollback-result:{}", ctx.effect.effect_id);
    let events = changes
        .into_iter()
        .enumerate()
        .map(|(i, (kind, payload))| {
            let (run, node) = match kind {
                "run.updated" => (&payload["id"], &payload["rootNodeId"]),
                "node.updated" => (&payload["runId"], &payload["id"]),
                _ => (&payload["runId"], &payload["nodeId"]),
            };
            OrchestrationDomainEvent {
                base: EventBase {
                    id: format!("evt:{id}:{i}"),
                    thread_id: tid.clone(),
                    run_id: run.as_str().map(str::to_owned),
                    node_id: node.as_str().map(str::to_owned),
                    driver: Some(event_driver.clone()),
                    provider_instance_id: ctx.effect.payload["providerInstanceId"]
                        .as_str()
                        .map(str::to_owned),
                    raw_event_id: None,
                    occurred_at: now.clone(),
                },
                event_type: kind.into(),
                payload,
            }
        })
        .collect();
    sink.commit_command(CommitCommandInput {
        command_id: id,
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: tid.clone(),
        occurred_at: now,
        actor_kind: "provider".into(),
        events,
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    })
    .await?;
    if let Some(plan) = files {
        plan.commit();
    }
    // Once the projection commits, stale refs are only garbage collection.
    // Never delete a replacement ref or retry a completed native rewind.
    if let Some((root, scope, stale)) = cleanup {
        let vcs = coop_vcs::VcsEngine::new();
        for (ordinal, oid) in stale {
            if let Err(error) = vcs
                .delete_checkpoint_ref_if_matches(&root, &scope, ordinal, &oid)
                .await
            {
                tracing::warn!(%error, ordinal, "Retaining stale checkpoint reference");
            }
        }
    }
    Ok(outcome)
}
