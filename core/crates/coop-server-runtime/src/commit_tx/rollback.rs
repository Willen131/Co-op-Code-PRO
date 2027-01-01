//! Admit only the checkpoint owned by the active provider. The worker repeats this check.
use crate::CommitCommandInput;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{CommandEnvelope, OutboxDecision, OutboxEffectType};
use coop_sqlite::SqliteError;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[cfg(test)]
#[path = "rollback_tests.rs"]
mod tests;

fn reject(reason: impl ToString) -> SqliteError {
    SqliteError::WriteRejected {
        reason: reason.to_string(),
    }
}

pub(crate) struct Target {
    pub provider: Value,
    pub thread: Value,
    pub scope: String,
    pub ordinal: i64,
    pub boundary: i64,
    pub head: Value,
    pub checkout: Option<(PathBuf, String)>,
}

fn isolated(db: &Connection, tid: &str, thread: &Value, cwd: &str) -> Result<PathBuf, SqliteError> {
    let denied = || reject("file restore requires an isolated worktree");
    let path = Path::new(thread["worktreePath"].as_str().ok_or_else(denied)?);
    if !path.is_absolute() || !Path::new(cwd).is_absolute() {
        return Err(denied());
    }
    let canonical = path.canonicalize().map_err(|_| denied())?;
    if canonical != Path::new(cwd).canonicalize().map_err(|_| denied())?
        || !canonical.join(".git").is_file()
    {
        return Err(denied());
    }
    let mut stmt=db.prepare(
        "WITH others AS (SELECT thread_id,project_id,json_extract(payload_json,'$.worktreePath') AS path
          FROM orchestration_v2_projection_threads t WHERE thread_id<>?1 AND deleted_at IS NULL
          AND NOT (
            NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs r WHERE r.thread_id=t.thread_id
              AND r.status IN ('pending','queued','preparing','starting','running','waiting'))
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads pt
              WHERE pt.thread_id=t.thread_id AND (pt.status IN ('running','starting','waiting')
                OR json_array_length(pt.payload_json,'$.pendingBackgroundTasks')>0))
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents live
              WHERE live.thread_id=t.thread_id AND live.status IN ('pending','running','waiting'))
            AND (
              (json_extract(t.payload_json,'$.lineage.relationshipToParent') IS 'subagent'
               AND EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents s
                 WHERE s.child_thread_id=t.thread_id AND s.thread_id=json_extract(t.payload_json,'$.lineage.parentThreadId')
                 AND s.origin='app_owned' AND s.status IN ('completed','cancelled','interrupted','failed'))
               AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents active
                 WHERE active.child_thread_id=t.thread_id AND active.status IN ('pending','running','waiting')))
              OR (json_extract(t.payload_json,'$.lineage.sideChat') IS 1
               AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items i
                 WHERE i.thread_id=t.thread_id AND i.type IN ('command_execution','file_change','dynamic_tool')))
            )
          ))
         SELECT coalesce(o.path,p.workspace_root) FROM others o LEFT JOIN projection_projects p ON p.project_id=o.project_id
         UNION SELECT json_extract(s.payload_json,'$.cwd') FROM orchestration_v2_projection_checkpoint_scopes s JOIN others USING(thread_id)
         UNION SELECT json_extract(s.payload_json,'$.cwd') FROM orchestration_v2_projection_provider_sessions s
         JOIN orchestration_v2_projection_provider_session_bindings b USING(provider_session_id)
         JOIN others o ON o.thread_id=b.thread_id
         WHERE s.status<>'stopped' AND coalesce(json_extract(s.payload_json,'$.capabilities.sessions.supportsMultipleProviderThreadsPerSession'),0)=0")?;
    for row in stmt.query_map([tid], |r| r.get::<_, Option<String>>(0))? {
        let other = PathBuf::from(row?.ok_or_else(denied)?);
        if !other.is_absolute() {
            return Err(denied());
        }
        match other.canonicalize() {
            Ok(p) if p.starts_with(&canonical) || canonical.starts_with(&p) => return Err(denied()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(denied()),
        }
    }
    Ok(path.to_owned())
}

impl crate::event_sink::EventSink {
    /// Bind the preflight to this exact command. No path supplied by a client
    /// can stand in for a checked checkout, even on the internal command path.
    pub fn prepare_rollback(
        &self,
        cmd: CommandEnvelope,
    ) -> impl FnOnce() -> Result<crate::CommitCommandResult, SqliteError> + '_ {
        let checked = self.kernel().read(|db| {
            if cmd.command.command_type != "checkpoint.rollback" {
                return Err(reject("expected checkpoint rollback"));
            }
            let fields = Value::Object(cmd.command.fields.clone());
            load(db, &cmd.thread_id, &fields).map(|_| ())
        });
        move || {
            // A replay can arrive after its checkpoint has been consumed.
            if let Err(err) = checked {
                let seen = self.kernel().read(|db| {
                    Ok(db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1)",
                        [&cmd.command_id], |r| r.get::<_, bool>(0),
                    )?)
                })?;
                if !seen || cmd.command.command_type != "checkpoint.rollback" {
                    return Err(err);
                }
            }
            self.decide_as(cmd, "user")
        }
    }
}

pub(crate) fn load(db: &Connection, tid: &str, p: &Value) -> Result<Target, SqliteError> {
    load_target(db, tid, p, true)
}

fn load_target(
    db: &Connection,
    tid: &str,
    p: &Value,
    check_disk: bool,
) -> Result<Target, SqliteError> {
    let scope = p["scopeId"]
        .as_str()
        .ok_or_else(|| reject("missing scopeId"))?;
    let checkpoint = p["checkpointId"]
        .as_str()
        .ok_or_else(|| reject("missing checkpointId"))?;
    let files = match p.get("restoreFiles") {
        Some(v) => v.as_bool().ok_or_else(|| reject("invalid restoreFiles"))?,
        None => true,
    };
    let (raw,provider,ordinal,within,reference,cwd)=db.query_row(
        "SELECT t.payload_json,pt.payload_json,coalesce(c.app_run_ordinal,0),c.ordinal_within_scope,
           json_extract(c.payload_json,'$.ref'), json_extract(s.payload_json,'$.cwd')
         FROM orchestration_v2_projection_threads t
         JOIN orchestration_v2_projection_provider_threads pt ON pt.thread_id=t.thread_id
           AND pt.provider_thread_id=t.active_provider_thread_id AND (pt.provider_session_id IS NOT NULL
             OR (json_extract(pt.payload_json,'$.nativeThreadRef.strength')='strong'
               AND json_extract(pt.payload_json,'$.nativeThreadRef.driver')=pt.driver
               AND length(json_extract(pt.payload_json,'$.nativeThreadRef.nativeId'))>0))
           AND pt.provider_instance_id=json_extract(t.payload_json,'$.modelSelection.instanceId')
           AND pt.driver NOT IN ('muse','grok') AND pt.provider_instance_id=t.provider_instance_id
           AND pt.provider_instance_id=json_extract(pt.payload_json,'$.providerInstanceId')
         JOIN orchestration_v2_projection_checkpoint_scopes s ON s.thread_id=t.thread_id AND s.scope_id=?2
         JOIN orchestration_v2_projection_checkpoints c ON c.scope_id=s.scope_id AND c.thread_id=t.thread_id
         WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND c.checkpoint_id=?3
           AND (c.status='ready' OR (?4=0 AND c.status='missing'))
           AND json_extract(pt.payload_json,'$.id')=pt.provider_thread_id
           AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs r WHERE r.thread_id=t.thread_id
             AND r.status IN ('pending','queued','preparing','starting','running','waiting'))",
        (tid,scope,checkpoint,files),|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,u64>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,Option<String>>(5)?))
    ).optional()?.ok_or_else(||reject("checkpoint unavailable, busy thread or incompatible provider"))?;
    let thread: Value = serde_json::from_str(&raw).map_err(reject)?;
    let provider: Value = serde_json::from_str(&provider).map_err(reject)?;
    if ordinal < 0
        || thread["tags"].as_array().is_some_and(|tags| {
            tags.iter()
                .any(|t| t == "read-only" || t == "coop:read-only")
        })
    {
        return Err(reject("invalid checkpoint ordinal or read-only thread"));
    }
    let checkout = if files {
        let expected = coop_vcs::checkpoint_ref_for_scope(scope, within);
        if reference.as_deref() != Some(&expected) {
            return Err(reject("unexpected checkpoint reference"));
        }
        let cwd = cwd.as_deref().ok_or_else(|| reject("missing checkout"))?;
        if check_disk {
            Some((isolated(db, tid, &thread, cwd)?, expected))
        } else {
            // This stage only enqueues an intent. The worker repeats the full
            // isolation check before touching files and again before rewind.
            None
        }
    } else {
        None
    };
    // A new worktree can start a fresh native thread after earlier app runs.
    // Its baseline preserves those runs but has no native turn to retain.
    let fresh_thread = within == 0
        && provider["firstRunOrdinal"].as_i64().is_some_and(|n| n > ordinal)
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes s
             JOIN orchestration_v2_projection_runs r ON r.thread_id=s.thread_id AND r.run_id=s.run_id
             WHERE s.thread_id=?1 AND s.scope_id=?2 AND s.kind='root_run'
               AND s.provider_thread_id=?3 AND r.provider_thread_id=?3 AND r.ordinal=?4
               AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_turns v
                 WHERE v.thread_id=?1 AND v.provider_thread_id=?3 AND v.ordinal<=?5 AND v.status<>'rolled_back'))",
            (tid, scope, provider["id"].as_str(), provider["firstRunOrdinal"].as_i64(), ordinal),
            |r| r.get::<_, bool>(0),
        )?;
    let (boundary, head) = if ordinal == 0 || fresh_thread {
        (-1, Value::Null)
    } else {
        let driver = provider["driver"].as_str().unwrap_or("codex");
        let turn_row = db
            .query_row(
                "SELECT v.ordinal,v.payload_json FROM orchestration_v2_projection_runs r
                 JOIN orchestration_v2_projection_run_attempts a ON a.thread_id=r.thread_id AND a.run_id=r.run_id
                   AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
                 JOIN orchestration_v2_projection_provider_turns v ON v.thread_id=r.thread_id AND v.provider_thread_id=?3
                   AND (v.run_attempt_id=a.attempt_id OR v.provider_turn_id=a.provider_turn_id)
                 WHERE r.thread_id=?1 AND r.ordinal=?2 AND r.status<>'rolled_back' AND v.status<>'rolled_back'
                 ORDER BY v.ordinal DESC LIMIT 1",
                (tid, ordinal, provider["id"].as_str()),
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        match turn_row {
            Some((n, raw)) => (
                n,
                serde_json::from_str::<Value>(&raw).map_err(reject)?["nativeTurnRef"].clone(),
            ),
            None if driver != "codex" => (ordinal, Value::Null),
            None => return Err(reject("target provider turn is unavailable")),
        }
    };
    Ok(Target {
        provider,
        thread,
        scope: scope.to_owned(),
        ordinal,
        boundary,
        head,
        checkout,
    })
}

pub(in crate::event_sink) fn apply(
    db: &Connection,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
) -> Result<(), SqliteError> {
    let tid = &cmd.thread_id;
    let mut p = Value::Object(cmd.command.fields.clone());
    let Target {
        provider,
        mut thread,
        ..
    } = load_target(db, tid, &p, false)?;
    let id = &cmd.command_id;
    let now = &cmd.occurred_at;
    thread["rollbackRequestId"] = json!(id);
    thread["rollbackFailure"] = Value::Null;
    thread["updatedAt"] = json!(now);
    let event = json!({"scopeId":p["scopeId"],"checkpointId":p["checkpointId"],"requestedAt":now});
    for (kind, payload) in [
        ("thread.metadata-updated", thread),
        ("checkpoint.rollback-requested", event),
    ] {
        input.events.push(OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt:{id}:{}", input.events.len()),
                thread_id: tid.clone(),
                run_id: None,
                node_id: None,
                driver: provider["driver"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| Some("codex".into())),
                provider_instance_id: provider["providerInstanceId"].as_str().map(str::to_owned),
                raw_event_id: None,
                occurred_at: now.clone(),
            },
            event_type: kind.into(),
            payload,
        });
    }
    let pt = provider["id"]
        .as_str()
        .ok_or_else(|| reject("missing provider thread"))?;
    let cp = p["checkpointId"]
        .as_str()
        .ok_or_else(|| reject("missing checkpoint"))?;
    let effect_id = format!("effect:{id}:provider-thread.rollback:{pt}:{cp}");
    p["providerThreadId"] = json!(pt);
    p["providerInstanceId"] = provider["providerInstanceId"].clone();
    p["requestId"] = json!(id);
    input.effects.push(OutboxDecision {
        effect_id,
        thread_id: tid.clone(),
        effect_type: OutboxEffectType::ProviderThreadRollback,
        payload: p,
    });
    Ok(())
}

// Run ordinals and native turn ordinals can diverge after retries. Reuse
// the exact native boundary used by the worker, inside the receipt transaction.
pub(in crate::event_sink) fn stage_turns(
    db: &Connection,
    input: &mut CommitCommandInput,
) -> Result<(), SqliteError> {
    let Some(effect) = input.command_id.strip_prefix("rollback-result:") else {
        return Ok(());
    };
    let Some(provider) = input
        .events
        .iter_mut()
        .find(|e| e.event_type == "provider-thread.updated")
    else {
        // A failed rewind only carries the failure metadata.
        return Ok(());
    };
    let tid = &input.aggregate_id;
    let raw: String = db.query_row(
        "SELECT payload_json FROM orchestration_v2_effect_outbox
         WHERE effect_id=?1 AND thread_id=?2 AND effect_type='provider-thread.rollback' AND status='running'",
        (effect, tid), |row| row.get(0),
    )?;
    let request: Value = serde_json::from_str(&raw).map_err(reject)?;
    let target = load_target(db, tid, &request, false)?;
    if provider.base.thread_id != *tid
        || target.provider["id"] != provider.payload["id"]
        || target.provider["id"] != request["providerThreadId"]
        || target.thread["rollbackRequestId"] != request["requestId"]
    {
        return Err(reject("rollback target changed"));
    }
    provider.payload["contextUsage"] = Value::Null;
    if let Some(fields) = provider.payload.as_object_mut() {
        fields.remove("postCompactionPending");
    }
    let mut turns = db.prepare(
        "SELECT v.payload_json, coalesce(a.run_id,n.run_id)
         FROM orchestration_v2_projection_provider_turns v
         LEFT JOIN orchestration_v2_projection_run_attempts a
           ON a.thread_id=v.thread_id AND a.attempt_id=v.run_attempt_id
         LEFT JOIN orchestration_v2_projection_nodes n
           ON n.thread_id=v.thread_id AND n.node_id=v.node_id
         WHERE v.thread_id=?1 AND v.provider_thread_id=?2 AND v.ordinal>?3
           AND v.status<>'rolled_back' ORDER BY v.ordinal",
    )?;
    let mut rows = turns.query((tid, target.provider["id"].as_str(), target.boundary))?;
    while let Some(row) = rows.next()? {
        let mut payload: Value = serde_json::from_str(&row.get::<_, String>(0)?).map_err(reject)?;
        payload["status"] = json!("rolled_back");
        payload["completedAt"] = json!(input.occurred_at);
        input.events.push(OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt:{}:turn:{}", input.command_id, input.events.len()),
                thread_id: tid.clone(),
                run_id: row.get(1)?,
                node_id: payload["nodeId"].as_str().map(str::to_owned),
                driver: target.provider["driver"].as_str().map(str::to_owned),
                provider_instance_id: target.provider["providerInstanceId"]
                    .as_str()
                    .map(str::to_owned),
                raw_event_id: None,
                occurred_at: input.occurred_at.clone(),
            },
            event_type: "provider-turn.updated".into(),
            payload,
        });
    }
    Ok(())
}

pub(crate) fn project(
    db: &Connection,
    event: &OrchestrationDomainEvent,
) -> Result<(), SqliteError> {
    let p = &event.payload;
    let tid = &event.base.thread_id;
    let count = if event.event_type == "checkpoint.captured" {
        db.execute(
            "UPDATE orchestration_v2_projection_checkpoints SET status='stale',payload_json=?3
          WHERE thread_id=?1 AND checkpoint_id=?2 AND status='ready'",
            (tid, p["id"].as_str(), p.to_string()),
        )?
    } else {
        db.execute("UPDATE orchestration_v2_projection_provider_threads SET status=?3,last_run_ordinal=?4,updated_at=?5,payload_json=?6
          WHERE thread_id=?1 AND provider_thread_id=?2 AND provider_thread_id=(SELECT active_provider_thread_id
          FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL)",
          (tid,p["id"].as_str(),p["status"].as_str(),p["lastRunOrdinal"].as_i64(),&event.base.occurred_at,p.to_string()))?
    };
    if count != 1 {
        return Err(reject("rollback target changed"));
    }
    Ok(())
}
