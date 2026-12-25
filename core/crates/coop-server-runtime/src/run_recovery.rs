//! @layer L3
//! @purpose Settle abandoned provider work using the normal event and projection transaction.
//! @invariants A stale stop or late provider write cannot change the next run.
//! @public-surface EventSink::recover_orphaned_runs
use super::{CommitCommandInput, EventSink, OutboxCancelFilter, command::reject};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_sqlite::{SqliteError, SqliteKernel};
use rusqlite::{Connection, Transaction};
use serde_json::{Map, Value, json};

const ACTIVE: &str = "('pending','preparing','starting','running','waiting','compacting','releasing','interrupting')";

pub(super) fn check_owner(db: &Connection, input: &CommitCommandInput) -> Result<(), SqliteError> {
    if let Some(effect) = input.command_id.strip_prefix("rollback-result:") {
        let owned:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1 AND effect_id=?2 AND effect_type='provider-thread.rollback' AND status='running')",(&input.aggregate_id,effect),|r|r.get(0))?;
        return if owned {
            Ok(())
        } else {
            Err(reject("rollback no longer active"))
        };
    }
    let mut seen = std::collections::HashSet::new();
    for event in &input.events {
        let Some(id) = event.base.run_id.as_deref() else {
            continue;
        };
        let tid = &event.base.thread_id;
        if !seen.insert((tid, id)) {
            continue;
        }
        check_run(db, tid, id)?;
    }
    Ok(())
}

pub(super) fn check_run(db: &Connection, tid: &str, id: &str) -> Result<(), SqliteError> {
    let stopped:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
        WHERE thread_id=?1 AND run_id=?2 AND status IN ('interrupted','cancelled','failed','rolled_back'))",
        (tid,id),|r|r.get(0))?;
    if stopped {
        return Err(reject("provider run already stopped"));
    }
    Ok(())
}

fn emit(input: &mut CommitCommandInput, kind: &str, run: &str, payload: Value) {
    let node = match kind {
        "node.updated" => &payload["id"],
        "run.updated" | "run-attempt.updated" => &payload["rootNodeId"],
        _ => &payload["nodeId"],
    };
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:{}", input.command_id, input.events.len()),
            thread_id: input.aggregate_id.clone(),
            run_id: (!run.is_empty()).then(|| run.into()),
            node_id: node.as_str().map(str::to_owned),
            driver: payload["driver"].as_str().map(str::to_owned),
            provider_instance_id: payload["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: input.occurred_at.clone(),
        },
        event_type: kind.into(),
        payload,
    });
}

fn settle(
    db: &Connection,
    input: &mut CommitCommandInput,
    id: &str,
    failure: Option<&str>,
) -> Result<(), SqliteError> {
    let tid = input.aggregate_id.clone();
    let terminal = if failure.is_some() {
        "failed"
    } else {
        "interrupted"
    };
    for (table, kind, filter) in [
        ("runs", "run.updated", "run_id=?2"),
        ("run_attempts", "run-attempt.updated", "run_id=?2"),
        ("nodes", "node.updated", "run_id=?2"),
        ("turn_items", "turn-item.updated", "run_id=?2"),
        (
            "provider_turns",
            "provider-turn.updated",
            "node_id IN (SELECT node_id FROM orchestration_v2_projection_nodes WHERE thread_id=?1 AND run_id=?2)",
        ),
        (
            "runtime_requests",
            "runtime-request.updated",
            "node_id IN (SELECT node_id FROM orchestration_v2_projection_nodes WHERE thread_id=?1 AND run_id=?2)",
        ),
        ("messages", "message.updated", "run_id=?2"),
        (
            "subagents",
            "subagent.updated",
            "run_id=?2 AND origin='provider_native'",
        ),
    ] {
        let condition = if table == "messages" {
            "streaming=1".to_owned()
        } else {
            format!("status IN {ACTIVE}")
        };
        let mut stmt=db.prepare(&format!("SELECT payload_json FROM orchestration_v2_projection_{table} WHERE thread_id=?1 AND {filter} AND {condition}"))?;
        for row in stmt.query_map((&tid, id), |r| r.get::<_, String>(0))? {
            let mut p: Value = serde_json::from_str(&row?).map_err(reject)?;
            match table {
                "runtime_requests" => {
                    p["status"] = json!("expired");
                    p["resolvedAt"] = json!(input.occurred_at);
                }
                "messages" => {
                    p["streaming"] = json!(false);
                    p["updatedAt"] = json!(input.occurred_at);
                }
                _ => {
                    p["status"] = json!(terminal);
                    p["completedAt"] = json!(input.occurred_at);
                    if table == "subagents" {
                        p["updatedAt"] = json!(input.occurred_at);
                        if failure.is_none() {
                            p["status"] = json!("cancelled");
                        }
                    }
                    if table == "turn_items" {
                        p["updatedAt"] = json!(input.occurred_at);
                        if p.get("streaming").is_some() {
                            p["streaming"] = json!(false);
                        }
                    }
                    if table == "runs"
                        && let Some(reason) = failure
                    {
                        p["failure"] = json!({"class":"provider_error","code":null,"retryable":true,"message":reason});
                        let ordinal: i64 = db.query_row(
                            "SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",
                            [&tid], |row| row.get(0),
                        )?;
                        emit(input, "turn-item.updated", id, json!({
                            "id":format!("start-error:{id}"),"type":"error","threadId":tid,"runId":id,
                            "nodeId":p["rootNodeId"],"providerThreadId":p["providerThreadId"],
                            "providerTurnId":null,"nativeItemRef":null,"parentItemId":null,
                            "ordinal":ordinal,"status":"failed","title":"Turn failed to start","failure":p["failure"],
                            "startedAt":input.occurred_at,"completedAt":input.occurred_at,"updatedAt":input.occurred_at
                        }));
                    }
                }
            }
            emit(input, kind, id, p);
        }
    }
    let mut stmt=db.prepare("SELECT effect_id FROM orchestration_v2_effect_outbox WHERE thread_id=?1
        AND status IN ('pending','running') AND effect_type IN ('provider-turn.start','provider-turn.interrupt','provider-turn.steer','provider-turn.restart','provider-runtime.continue','runtime-request.respond')
        AND (json_extract(payload_json,'$.runId')=?2 OR json_extract(payload_json,'$.targetRunId')=?2
        OR json_extract(payload_json,'$.providerSessionId') IN (SELECT 'codex-run:'||attempt_id FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 AND run_id=?2))")?;
    let filter = input
        .cancel_outbox
        .get_or_insert_with(|| OutboxCancelFilter {
            thread_id: tid.clone(),
            effect_ids: vec![],
            effect_types: vec![],
        });
    for row in stmt.query_map((&tid, id), |r| r.get::<_, String>(0))? {
        filter.effect_ids.push(row?);
    }
    Ok(())
}

pub(super) fn stop(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    fields: &Map<String, Value>,
) -> Result<(), SqliteError> {
    let tid = input.aggregate_id.clone();
    let mut stmt=tx.prepare(&format!("SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status IN {ACTIVE} ORDER BY ordinal DESC"))?;
    let mut ids = stmt
        .query_map([&tid], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if fields
        .get("runId")
        .is_some_and(|r| ids.first().is_none_or(|id| r != id))
    {
        return Err(reject("active run has changed"));
    }
    let failure = fields.get("failure").and_then(Value::as_str);
    if input.command_type == "thread.stop" {
        let mut orphan=tx.prepare(&format!("SELECT run_id FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 AND status IN {ACTIVE}
            UNION SELECT run_id FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL
            UNION SELECT run_id FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL"))?;
        for row in orphan.query_map([&tid], |r| r.get::<_, String>(0))? {
            let id = row?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    for id in ids {
        settle(tx, input, &id, failure)?;
    }
    for (table, kind, states, status) in [
        (
            "provider_threads",
            "provider-thread.updated",
            "('active','starting','running','compacting','releasing')",
            "idle",
        ),
        (
            "provider_sessions",
            "provider-session.updated",
            "('starting','running','waiting','compacting','releasing')",
            "stopped",
        ),
    ] {
        let payload = if table == "provider_threads" {
            "json_set(payload_json, '$.id', provider_thread_id,
                '$.driver', coalesce(json_extract(payload_json,'$.driver'), driver, provider),
                '$.providerInstanceId', provider_instance_id)"
        } else {
            "payload_json"
        };
        let mut stmt=tx.prepare(&format!("SELECT {payload} FROM orchestration_v2_projection_{table} WHERE thread_id=?1 AND status IN {states}"))?;
        for row in stmt.query_map([&tid], |r| r.get::<_, String>(0))? {
            let mut p: Value = serde_json::from_str(&row?).map_err(reject)?;
            p["status"] = json!(status);
            p["updatedAt"] = json!(input.occurred_at);
            if table == "provider_threads" {
                p["pendingBackgroundTasks"] = json!([]);
            }
            emit(input, kind, "", p);
        }
    }
    if input.command_type == "thread.stop" || fields.get("holdQueue") == Some(&Value::Bool(true)) {
        let filter = input
            .cancel_outbox
            .get_or_insert_with(|| OutboxCancelFilter {
                thread_id: tid.clone(),
                effect_ids: vec![],
                effect_types: vec![],
            });
        use coop_orchestrator::OutboxEffectType::*;
        filter.effect_types.extend([
            ProviderTurnStart,
            ProviderTurnInterrupt,
            ProviderTurnSteer,
            ProviderTurnRestart,
            ProviderRuntimeContinue,
            RuntimeRequestRespond,
        ]);
        let mut stmt=tx.prepare("SELECT run_id,payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status='queued'")?;
        let mut rows = stmt.query([&tid])?;
        while let Some(row) = rows.next()? {
            let mut run: Value = serde_json::from_str(&row.get::<_, String>(1)?).map_err(reject)?;
            if run["queueHeld"] == true {
                continue;
            }
            run["queueHeld"] = json!(true);
            emit(input, "run.updated", &row.get::<_, String>(0)?, run);
        }
    }
    if input.command_type == "thread.stop"
        && fields.get("stopDelegatedTasks") != Some(&Value::Bool(false))
    {
        let mut child_stmt = tx.prepare(
            "SELECT DISTINCT child_thread_id FROM orchestration_v2_projection_subagents \
             WHERE thread_id=?1 AND origin='app_owned' AND status IN ('pending','running','waiting') \
               AND child_thread_id IS NOT NULL ORDER BY child_thread_id",
        )?;
        let children: Vec<String> = child_stmt
            .query_map([&tid], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if !children.is_empty() {
            input.effects.push(coop_orchestrator::OutboxDecision {
                effect_id: format!("effect:{}:delegated-tasks.stop", input.command_id),
                thread_id: tid.clone(),
                effect_type: coop_orchestrator::OutboxEffectType::DelegatedTasksStop,
                payload: json!({
                    "type": "delegated-tasks.stop",
                    "childThreadIds": children,
                }),
            });
        }
    }
    Ok(())
}

impl EventSink {
    /// Only called after acquiring the database owner lock, before any workers or subscribers exist.
    pub fn recover_orphaned_runs(kernel: &SqliteKernel) -> Result<usize, SqliteError> {
        kernel.submit_write(|tx| {
            let now:String=tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",[],|r|r.get(0))?;
            let mut stmt=tx.prepare(&format!("SELECT thread_id,run_id FROM orchestration_v2_projection_runs WHERE status IN {ACTIVE}
                UNION SELECT thread_id,run_id FROM orchestration_v2_projection_run_attempts WHERE status IN {ACTIVE}
                UNION SELECT thread_id,run_id FROM orchestration_v2_projection_turn_items WHERE type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL
                UNION SELECT thread_id,run_id FROM orchestration_v2_projection_subagents WHERE origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL"))?;
            let runs=stmt.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<Result<Vec<_>,_>>()?;
            for (tid,id) in &runs {
                let mut input=CommitCommandInput{command_id:format!("recover:{:032x}",rand::random::<u128>()),
                    command_type:"run.interrupt".into(),aggregate_kind:"thread".into(),aggregate_id:tid.clone(),occurred_at:now.clone(),
                    actor_kind:"system".into(),events:vec![],effects:vec![],cancel_outbox:None,barrier_threads:vec![]};
                settle(tx,&mut input,id,None)?;
                Self::stage_command(tx,input,None,None)?;
            }
            let outbox_now = crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(&now);
            tx.execute("UPDATE orchestration_v2_effect_outbox SET status='cancelled',lease_owner=NULL,lease_expires_at=NULL,updated_at=?1,completed_at=?1
                WHERE status IN ('pending','running') AND effect_type IN (
                    'provider-session.apply-model-selection','provider-session.apply-runtime-policy','provider-session.apply-thread-title',
                    'provider-turn.start','provider-turn.interrupt','provider-turn.steer','provider-turn.restart',
                    'provider-runtime.continue','runtime-request.respond','provider-thread.rollback'
                )",[&outbox_now])?;
            tx.execute("UPDATE orchestration_v2_projection_provider_threads SET status='idle',updated_at=?1,
                payload_json=json_set(payload_json,'$.status','idle','$.updatedAt',?1,'$.pendingBackgroundTasks',json('[]'))
                WHERE status IN ('active','starting','running','compacting','releasing')",[&now])?;
            tx.execute("UPDATE orchestration_v2_projection_provider_sessions SET status='stopped',updated_at=?1,
                payload_json=json_set(payload_json,'$.status','stopped','$.updatedAt',?1)
                WHERE status IN ('starting','running','waiting','compacting','releasing')",[&now])?;
            Ok(runs.len())
        })
    }
}
