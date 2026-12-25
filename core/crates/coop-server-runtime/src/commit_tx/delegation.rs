//! Resolve delegation and approval ownership inside the receipt transaction.
use crate::event_sink::{CommitCommandInput, command::reject};
use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::{
    CommandEnvelope, OrchestratorDecider, OutboxDecision, OutboxEffectType, ThreadProjection,
};
use coop_sqlite::SqliteError;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

#[path = "delegation/response.rs"]
mod response;
#[path = "delegation/spawn.rs"]
mod spawn;
pub(super) use spawn::encode;
#[path = "delegation/cohort.rs"]
mod cohort;
pub(crate) use cohort::prepare_wake;
#[path = "delegation/completion.rs"]
mod completion;
pub(crate) use completion::settle;

type Result<T = ()> = std::result::Result<T, SqliteError>;

fn key<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| reject(format!("invalid {k}")))
}

pub(crate) fn project(tx: &Connection, ev: &OrchestrationDomainEvent) -> Result {
    let p = &ev.payload;
    let tid = &ev.base.thread_id;
    if p.get("threadId").is_some_and(|v| v != tid) {
        return Err(reject("projection owner mismatch"));
    }
    let id = key(p, "id")?;
    let status = key(p, "status")?;
    let now = &ev.base.occurred_at;
    let changed=match ev.event_type.as_str(){
        "subagent.updated"=>tx.execute("INSERT INTO orchestration_v2_projection_subagents
            (subagent_id,thread_id,run_id,parent_node_id,provider,provider_thread_id,child_thread_id,origin,status,
             started_at,completed_at,updated_at,payload_json,driver,provider_instance_id,completion_delivery_state)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?5,?14,?15)
            ON CONFLICT(subagent_id) DO UPDATE SET status=excluded.status,updated_at=excluded.updated_at,
             completed_at=excluded.completed_at, payload_json=excluded.payload_json,
             completion_delivery_state=excluded.completion_delivery_state
             WHERE thread_id=excluded.thread_id AND child_thread_id IS excluded.child_thread_id
               AND origin=excluded.origin AND run_id IS excluded.run_id",
            params![id,tid,p["runId"].as_str(),key(p,"parentNodeId")?,key(p,"driver")?,
                p["providerThreadId"].as_str(),p["childThreadId"].as_str(),key(p,"origin")?,status,
                p["startedAt"].as_str(),p["completedAt"].as_str(),p["updatedAt"].as_str().unwrap_or(now),
                p.to_string(),key(p,"providerInstanceId")?,p["completionDelivery"]["state"].as_str()])?,
        "runtime-request.updated"=>tx.execute("INSERT INTO orchestration_v2_projection_runtime_requests
            (runtime_request_id,thread_id,node_id,provider_turn_id,kind,status,created_at,resolved_at,payload_json)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
            ON CONFLICT(runtime_request_id) DO UPDATE SET status=excluded.status,resolved_at=excluded.resolved_at,
            payload_json=excluded.payload_json WHERE thread_id=excluded.thread_id AND node_id=excluded.node_id AND kind=excluded.kind",
            (id,tid,key(p,"nodeId")?,p["providerTurnId"].as_str(),key(p,"kind")?,status,
                key(p,"createdAt")?,p["resolvedAt"].as_str(),p.to_string()))?,
        _=>return Err(reject("invalid delegation projection")),
    };
    if changed != 1 {
        return Err(reject("cannot reassign delegation or request"));
    }
    Ok(())
}

fn emit(input: &mut CommitCommandInput, cmd: &CommandEnvelope, kind: &str, p: Value) {
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:delegation:{}", cmd.command_id, input.events.len()),
            thread_id: p["threadId"].as_str().unwrap_or(&cmd.thread_id).into(),
            run_id: p["runId"].as_str().map(str::to_owned),
            node_id: match kind {
                "node.updated" | "subagent.updated" => &p["id"],
                _ => &p["nodeId"],
            }
            .as_str()
            .map(str::to_owned),
            driver: p["driver"].as_str().map(str::to_owned),
            provider_instance_id: p["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: cmd.occurred_at.clone(),
        },
        event_type: kind.into(),
        payload: p,
    });
}

fn task_update(tx: &Connection, input: &mut CommitCommandInput, cmd: &CommandEnvelope) -> Result {
    let kind = cmd.command.command_type.as_str();
    let f = &cmd.command.fields;
    let tid = &cmd.thread_id;
    let stop = kind == "subagent.stop";
    let id = f[if stop { "subagentId" } else { "taskId" }]
        .as_str()
        .ok_or_else(|| reject("missing task"))?;
    let raw: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_subagents
        WHERE thread_id=?1 AND subagent_id=?2",
            (tid, id),
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| reject("task not found"))?;
    let mut task: Value = serde_json::from_str(&raw).map_err(reject)?;
    if task["id"] != id || task["threadId"] != *tid || task["origin"] != "app_owned" {
        return Err(reject("not an app-owned task of this thread"));
    }
    let now = json!(cmd.occurred_at);
    let mut changed = true;
    match kind {
        "delegated_task.wake-policy" => {
            if task["completionWake"] == f["completionWake"] {
                return Err(reject("wake policy unchanged"));
            }
            task["completionWake"] = f["completionWake"].clone();
            if task["completionWake"] == "always"
                && task["completionDelivery"]["state"] == "pending"
                && matches!(
                    task["status"].as_str(),
                    Some("completed" | "failed" | "interrupted" | "cancelled")
                )
            {
                cohort::update(tx, input, &mut task, true)?;
            }
        }
        "subagent.stop" => {
            if task["runId"] != f["runId"] {
                return Err(reject("task run mismatch"));
            }
            let child = key(&task, "childThreadId")?;
            let bound:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads t
                WHERE thread_id=?1 AND deleted_at IS NULL AND (json_extract(t.payload_json,'$.forkedFrom.nodeId')=?2 OR
                EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND json_extract(payload_json,'$.delegatedTaskId')=?2)))",
                (child,id),|r|r.get(0))?;
            if matches!(
                task["status"].as_str(),
                Some("running" | "pending" | "waiting")
            ) {
                if bound {
                    if let Some(active)=f.get("executorRunId").and_then(Value::as_str)
                        && f.get("childThreadId").is_some_and(|v|v==child)
                        && tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads t
                             JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
                             JOIN orchestration_v2_effect_outbox o ON o.thread_id=t.thread_id AND o.effect_type='provider-turn.start'
                                AND o.status='running' AND json_extract(o.payload_json,'$.runId')=r.run_id
                             WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND json_extract(t.payload_json,'$.lineage.parentThreadId')=?2
                               AND json_extract(t.payload_json,'$.lineage.relationshipToParent')='subagent'
                               AND json_extract(r.payload_json,'$.delegatedTaskId')=?3 AND r.run_id=?4
                               AND r.status IN ('starting','running','waiting'))",(child,tid,id,active),|r|r.get::<_,bool>(0))?{
                        task["cancelledRunId"]=json!(active);
                        task["completionDelivery"]=json!({"state":"disposed","observedByRunId":null});
                        task["updatedAt"]=now;
                        emit(input,cmd,"subagent.updated",task);
                        return Ok(());
                    }
                    let row=tx.query_row("SELECT r.payload_json,a.payload_json,n.payload_json,o.effect_id
                      FROM orchestration_v2_projection_threads t
                      JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
                      JOIN orchestration_v2_projection_run_attempts a ON a.run_id=r.run_id AND a.thread_id=r.thread_id
                        AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId') AND a.status='pending'
                      JOIN orchestration_v2_projection_nodes n ON n.node_id=a.root_node_id AND n.thread_id=r.thread_id
                        AND n.run_id=r.run_id AND n.status='pending'
                      JOIN orchestration_v2_effect_outbox o ON o.thread_id=t.thread_id AND o.status='pending'
                        AND o.effect_type='provider-turn.start' AND o.attempt_count=0 AND json_extract(o.payload_json,'$.runId')=r.run_id
                      WHERE t.thread_id=?1 AND json_extract(t.payload_json,'$.lineage.parentThreadId')=?2
                        AND json_extract(t.payload_json,'$.lineage.relationshipToParent')='subagent'
                        AND json_extract(r.payload_json,'$.delegatedTaskId')=?3 AND r.status='starting'",
                        (child,tid,id),|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))
                        .optional()?.ok_or_else(||reject("stop the bound child run through its active executor"))?;
                    let mut state = ThreadProjection::empty(child);
                    state.exists = true;
                    state
                        .runs
                        .push(serde_json::from_str(&row.0).map_err(reject)?);
                    state
                        .run_attempts
                        .push(serde_json::from_str(&row.1).map_err(reject)?);
                    state
                        .nodes
                        .push(serde_json::from_str(&row.2).map_err(reject)?);
                    let mut stop = cmd.clone();
                    stop.thread_id = child.to_owned();
                    stop.command = OrchestrationCommand {
                        command_type: "run.interrupt".into(),
                        fields: serde_json::from_value(json!({
                            "runId":state.runs[0]["id"],"unclaimedStart":true
                        }))
                        .map_err(reject)?,
                    };
                    let outcome = OrchestratorDecider::decide(&state, &stop).map_err(reject)?;
                    input.events.extend(outcome.events);
                    input.cancel_outbox = Some(crate::event_sink::OutboxCancelFilter {
                        thread_id: child.to_owned(),
                        effect_ids: vec![row.3],
                        effect_types: Vec::new(),
                    });
                }
                task["status"] = json!("cancelled");
                task["completedAt"] = now.clone();
                for (ty, sql) in [
                    (
                        "node.updated",
                        "SELECT payload_json FROM orchestration_v2_projection_nodes WHERE thread_id=?1 AND node_id=?2 AND kind='subagent'",
                    ),
                    (
                        "turn-item.updated",
                        "SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND node_id=?2 AND type='subagent'",
                    ),
                ] {
                    if let Some(record) = tx
                        .query_row(sql, (tid, id), |r| r.get::<_, String>(0))
                        .optional()?
                    {
                        let mut p: Value = serde_json::from_str(&record).map_err(reject)?;
                        p["status"] = json!("cancelled");
                        p["completedAt"] = now.clone();
                        if ty == "turn-item.updated" {
                            p["updatedAt"] = now.clone();
                        }
                        emit(input, cmd, ty, p);
                    }
                }
            } else {
                changed = false;
            }
        }
        "delegated_task.completion-delivery.acknowledge"
        | "delegated_task.completion-delivery.dispose" => {
            let ack = kind.ends_with(".acknowledge");
            let target = if ack { "acknowledged" } else { "disposed" };
            let observer = f.get("observedByRunId").and_then(Value::as_str);
            if ack && observer.is_none() {
                if task["completionDelivery"]["state"] != "pending"
                    || !matches!(
                        task["status"].as_str(),
                        Some("completed" | "failed" | "cancelled" | "interrupted")
                    )
                {
                    return Ok(());
                }
                let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2 AND status IN ('starting','running','waiting','preparing'))",
                    (tid,task["runId"].as_str()),|r|r.get(0))?;
                if active {
                    return Ok(());
                }
                cohort::update(tx, input, &mut task, true)?;
                if task["completionDelivery"]["state"] != "pending" {
                    task["updatedAt"] = now;
                    emit(input, cmd, "subagent.updated", task);
                }
                return Ok(());
            }
            if let Some(run) = observer {
                let owned:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2)",(tid,run),|r|r.get(0))?;
                if !owned {
                    return Err(reject("invalid observing run"));
                }
            }
            let prior = &task["completionDelivery"]["state"];
            if prior == target || prior == "disposed" {
                changed = false;
            } else {
                task["completionDelivery"] = json!({"state":target,"observedByRunId":observer});
                cohort::update(tx, input, &mut task, false)?;
            }
        }
        _ => return Err(reject("unknown task command")),
    }
    if changed {
        task["updatedAt"] = now;
    }
    emit(input, cmd, "subagent.updated", task);
    Ok(())
}

pub(crate) fn apply(
    tx: &Connection,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    state: &ThreadProjection,
    thread: &Value,
) -> Result {
    match cmd.command.command_type.as_str() {
        "delegated_task.request" => spawn::request(tx, input, cmd, state, thread),
        "runtime-request.respond"
        | "runtime-request.parent-respond"
        | "runtime-request.parent-review.takeover"
        | "thread.user-input.dismiss" => response::resolve(tx, input, cmd, state, thread),
        _ => task_update(tx, input, cmd),
    }
}
