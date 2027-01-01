//! Capture a scope's 0-ordinal baseline synchronously before the provider can write.
//! Post-turn captures run on the housekeeping outbox lane, so `execute` guards both
//! before and after snapshotting to prevent a slow capture from polluting a newer turn.
use super::*;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{OutboxDecision, cap_checkpoint_files};
use coop_sqlite::SqliteError;
use rusqlite::{Connection, OptionalExtension};
use serde_json::json;

#[path = "checkpoint_files.rs"]
mod checkpoint_files;

#[cfg(test)]
#[path = "checkpoint_tests.rs"]
mod checkpoint_tests;

impl ProviderExecution {
    /// Register the shell's queue wake before it checks for outstanding captures.
    /// All captures in this pool share one weakly owned callback.
    pub fn on_checkpoint_settled(&self, wake: impl Fn(&str, &str) + Send + Sync + 'static) {
        self.pool
            .store()
            .checkpoint_settled
            .get_or_init(|| Box::new(wake));
    }
}

fn event(base: &EventBase, ty: &str, payload: Value) -> OrchestrationDomainEvent {
    let mut base = base.clone();
    base.id = format!("evt:{ty}:{}", payload["id"].as_str().unwrap_or_default());
    OrchestrationDomainEvent {
        base,
        event_type: ty.into(),
        payload,
    }
}

async fn commit(
    sink: &EventSink,
    base: EventBase,
    events: Vec<OrchestrationDomainEvent>,
) -> Result<(), RuntimeError> {
    sink.commit_command(crate::CommitCommandInput {
        command_id: base.id,
        command_type: "provider.event".into(),
        actor_kind: "provider".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: base.thread_id,
        occurred_at: base.occurred_at,
        events,
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    })
    .await?;
    Ok(())
}

async fn capture(
    sink: &EventSink,
    base: &EventBase,
    cwd: &Path,
    scope: &str,
    ordinal: u64,
    app_run_ordinal: u64,
) -> OrchestrationDomainEvent {
    let result = coop_vcs::VcsEngine::new()
        .capture_checkpoint_reporting(cwd, scope, ordinal, |path, bytes| {
            tracing::warn!(
                path,
                bytes,
                "Skipping oversized untracked file in checkpoint"
            );
        })
        .await;
    let (reference, status) = match result {
        Ok(captured) => (captured.checkpoint_ref, "ready"),
        Err(error) => {
            tracing::warn!(scope, ordinal, %error, "Checkpoint capture failed");
            (
                coop_vcs::checkpoint_ref_for_scope(scope, ordinal),
                "missing",
            )
        }
    };
    let mut payload = json!({
        "id":format!("checkpoint:{scope}:{ordinal}"),"scopeId":scope,"threadId":base.thread_id,
        "runId":if ordinal == 0 {None} else {base.run_id.as_ref()},"nodeId":base.node_id,
        "ordinalWithinScope":ordinal,"appRunOrdinal":std::num::NonZeroU64::new(app_run_ordinal),
        "parentCheckpointId":null,"ref":reference,"capturedAt":base.occurred_at,
        "status":status,"files":[]
    });
    if ordinal > 0 && status == "ready" {
        let files =
            checkpoint_files::summaries(sink, cwd, &base.thread_id, scope, ordinal, &reference)
                .await;
        payload["files"] = Value::Array(files);
        payload = cap_checkpoint_files(&payload);
    }
    event(base, "checkpoint.captured", payload)
}

pub(super) async fn prepare(sink: &EventSink, job: &Job) -> Result<(), RuntimeError> {
    let path = Path::new(&job.cwd);
    if job.run["delegatedTaskId"].is_string() || !coop_vcs::VcsEngine::has_git_root_marker(path) {
        return Ok(());
    }
    let ordinal = job.run["ordinal"]
        .as_u64()
        .ok_or_else(|| error("missing run ordinal"))?;
    let state = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT
           s.scope_id,
           s.scope_id IS NOT NULL AND EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoints c
             WHERE c.thread_id=t.thread_id AND c.scope_id=s.scope_id AND c.ordinal_within_scope=0),
           coalesce((SELECT MAX(r.ordinal) FROM orchestration_v2_projection_runs r
             WHERE r.thread_id=t.thread_id AND r.ordinal<?3
               AND r.status IN ('completed','interrupted','failed')), 0),
           (SELECT count(*) FROM orchestration_v2_projection_checkpoint_scopes all_s
             WHERE all_s.thread_id=t.thread_id AND all_s.kind='root_run')
         FROM orchestration_v2_projection_threads t
         LEFT JOIN orchestration_v2_projection_checkpoint_scopes s
           ON s.scope_id=(SELECT s2.scope_id FROM orchestration_v2_projection_checkpoint_scopes s2
             WHERE s2.thread_id=t.thread_id AND s2.kind='root_run' AND json_extract(s2.payload_json,'$.cwd')=?2
             ORDER BY s2.ordinal_within_parent,s2.scope_id LIMIT 1)
         WHERE t.thread_id=?1 AND t.deleted_at IS NULL
           AND json_extract(t.payload_json,'$.lineage.sideChat') IS NOT 1
           AND json_extract(t.payload_json,'$.lineage.relationshipToParent') IS NOT 'subagent'",
        (&job.thread, &job.cwd, ordinal),
        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, bool>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)),
    ).optional()?)).map_err(error)?;
    let Some((existing, has_baseline, prior_app_run_ordinal, next_scope_ordinal)) = state else {
        return Ok(());
    };
    let new_scope = existing.is_none();
    let scope = existing.unwrap_or_else(|| format!("scope:{:032x}", rand::random::<u128>()));
    let baseline_app_run_ordinal = u64::try_from(prior_app_run_ordinal).unwrap_or(0);
    let base = EventBase {
        id: format!("checkpoint-prepare:{scope}:{ordinal}"),
        thread_id: job.thread.clone(),
        run_id: job.run["id"].as_str().map(str::to_owned),
        node_id: job.node["id"].as_str().map(str::to_owned),
        driver: Some(job.driver.clone()),
        provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
        raw_event_id: None,
        occurred_at: steering::chrono_iso_now(sink),
    };
    let mut events = vec![];
    if new_scope {
        events.push(event(&base,"checkpoint-scope.created",json!({
            "id":scope,"threadId":job.thread,"nodeId":job.node["id"],"runId":job.run["id"],
            "providerThreadId":job.run["providerThreadId"],"parentScopeId":null,"kind":"root_run",
            "ordinalWithinParent":next_scope_ordinal,"advancesAppRunCount":true,"cwd":job.cwd,"createdAt":base.occurred_at
        })));
    }
    if new_scope || !has_baseline {
        events.push(capture(sink, &base, path, &scope, 0, baseline_app_run_ordinal).await);
    }
    if !events.is_empty() {
        commit(sink, base, events).await?;
    }
    let _ = job.scope.set(scope);
    Ok(())
}

pub(super) fn effect(job: &Job) -> Option<OutboxDecision> {
    let scope = job.scope.get()?;
    let ordinal = job.run["ordinal"].as_u64()?;
    Some(OutboxDecision {
        effect_id: format!("capture:{scope}:{ordinal}"),
        thread_id: job.thread.clone(),
        effect_type: OutboxEffectType::CheckpointCapture,
        payload: json!({"type":"checkpoint.capture","scopeId":scope,"runId":job.run["id"],"ordinal":ordinal}),
    })
}

type CaptureTarget = (String, String, Option<String>, Option<String>);

fn load_target(
    sink: &EventSink,
    tid: &str,
    scope: &str,
    rid: &str,
    ordinal: u64,
    capture_rowid: i64,
) -> Result<Option<CaptureTarget>, RuntimeError> {
    // Manual queue selection can project "starting" before the worker claims
    // the turn. Only a later, never-claimed start is fenced behind this capture.
    // A start which predates the capture may already have changed the workspace.
    sink.kernel()
        .read(|db| {
            Ok(db
                .query_row(
                    "SELECT json_extract(s.payload_json,'$.cwd'),json_extract(r.payload_json,'$.rootNodeId'),
                            r.provider_instance_id,pt.driver
                     FROM orchestration_v2_projection_checkpoint_scopes s
                     JOIN orchestration_v2_projection_threads t ON t.thread_id=s.thread_id
                     JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
                     JOIN orchestration_v2_projection_provider_threads pt ON pt.thread_id=r.thread_id
                       AND pt.provider_thread_id=r.provider_thread_id
                     WHERE t.thread_id=?1 AND s.scope_id=?2 AND r.run_id=?3 AND r.ordinal=?4 AND r.status='completed'
                       AND t.deleted_at IS NULL AND s.kind='root_run'
                       AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoints c
                         WHERE c.thread_id=t.thread_id AND c.scope_id=s.scope_id AND c.ordinal_within_scope=r.ordinal)
                       AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs newer
                         WHERE newer.thread_id=t.thread_id AND newer.ordinal>r.ordinal
                           AND newer.status NOT IN ('queued','cancelled')
                           AND NOT (newer.status='starting' AND EXISTS(
                             SELECT 1 FROM orchestration_v2_effect_outbox o
                             WHERE o.thread_id=t.thread_id AND o.effect_type='provider-turn.start'
                               AND o.status='pending' AND o.attempt_count=0 AND o.rowid>?5
                               AND json_valid(o.payload_json) AND json_extract(o.payload_json,'$.runId')=newer.run_id)))",
                    (tid, scope, rid, ordinal, capture_rowid),
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()?)
        })
        .map_err(error)
}

fn checkpoint_exists(
    sink: &EventSink,
    tid: &str,
    scope: &str,
    ordinal: u64,
) -> Result<bool, RuntimeError> {
    sink.kernel()
        .read(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoints
                   WHERE thread_id=?1 AND scope_id=?2 AND ordinal_within_scope=?3)",
                (tid, scope, ordinal),
                |r| r.get(0),
            )?)
        })
        .map_err(error)
}

pub(super) async fn execute(
    handler: &Handler,
    ctx: &EffectExecutionContext,
) -> Result<EffectOutcome, RuntimeError> {
    ctx.heartbeat()?;
    let sink = &handler.sink;
    let p = &ctx.effect.payload;
    let tid = &ctx.effect.thread_id;
    let scope = p["scopeId"]
        .as_str()
        .ok_or_else(|| error("missing scope"))?;
    let ordinal = p["ordinal"]
        .as_u64()
        .ok_or_else(|| error("missing capture ordinal"))?;
    let rid = p["runId"]
        .as_str()
        .ok_or_else(|| error("missing capture run"))?;
    let target = || load_target(sink, tid, scope, rid, ordinal, ctx.effect.rowid);
    let Some((cwd, node, instance, driver)) = target()? else {
        return Ok(EffectOutcome::Succeeded);
    };
    if !Path::new(&cwd).is_absolute() {
        return Err(error("invalid checkpoint workspace"));
    }
    let base = EventBase {
        id: format!("checkpoint-result:{}", ctx.effect.effect_id),
        thread_id: tid.clone(),
        run_id: Some(rid.into()),
        node_id: Some(node),
        driver,
        provider_instance_id: instance,
        raw_event_id: None,
        occurred_at: steering::chrono_iso_now(sink),
    };
    let captured = capture(sink, &base, Path::new(&cwd), scope, ordinal, ordinal).await;
    ctx.heartbeat()?;
    if ctx.is_cancelled() || target()?.is_none() {
        if captured.payload["status"] == "ready" && !checkpoint_exists(sink, tid, scope, ordinal)? {
            let _ = coop_vcs::VcsEngine::new()
                .delete_checkpoint_ref(Path::new(&cwd), scope, ordinal)
                .await;
        }
        return Ok(if ctx.is_cancelled() {
            EffectOutcome::Cancelled
        } else {
            EffectOutcome::Succeeded
        });
    }
    commit(sink, base, vec![captured]).await?;
    Ok(EffectOutcome::Succeeded)
}

pub(crate) fn project(db: &Connection, e: &OrchestrationDomainEvent) -> Result<(), SqliteError> {
    let p = &e.payload;
    let tid = &e.base.thread_id;
    let changed = db.execute(
        "INSERT INTO orchestration_v2_projection_checkpoints
          (checkpoint_id,thread_id,scope_id,run_id,node_id,parent_checkpoint_id,ordinal_within_scope,
           app_run_ordinal,status,captured_at,payload_json)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11
         WHERE EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes
           WHERE thread_id=?2 AND scope_id=?3)",
        (p["id"].as_str(),tid,p["scopeId"].as_str(),p["runId"].as_str(),p["nodeId"].as_str(),
         p["parentCheckpointId"].as_str(),p["ordinalWithinScope"].as_i64(),p["appRunOrdinal"].as_i64(),
         p["status"].as_str(),&e.base.occurred_at,p.to_string()))?;
    if changed != 1 {
        return Err(SqliteError::WriteRejected {
            reason: "checkpoint owner mismatch".into(),
        });
    }
    Ok(())
}
