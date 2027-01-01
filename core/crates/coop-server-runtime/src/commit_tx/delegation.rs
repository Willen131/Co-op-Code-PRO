//! Resolve delegation and approval ownership inside the receipt transaction.
use crate::event_sink::{CommitCommandInput, command::reject};
use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::{
    CommandEnvelope, OrchestratorDecider, OutboxDecision, OutboxEffectType, ThreadProjection,
};
use coop_sqlite::SqliteError;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

#[path = "delegation/paths.rs"]
mod paths;
#[path = "delegation/preset.rs"]
pub(crate) mod preset;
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

// Recheck both the spawning run and the current destination. A parent may
// have switched to Direct while a child was working.
pub(crate) const REQUEST_WAKE_ALLOWED: &str = "
    json_extract(s.payload_json,'$.completionWake') IS NOT 'never'
    AND json_extract(s.payload_json,'$.completionDelivery.state') IS NOT 'disposed'
    AND coalesce(s.run_id,'') NOT GLOB 'direct-run:*'
    AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runs owner
        WHERE owner.thread_id=s.thread_id AND owner.run_id=s.run_id
          AND json_extract(owner.payload_json,'$.modelSelection.model')='gemini-direct')
    AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_threads dest
        WHERE dest.thread_id=s.thread_id
          AND json_extract(dest.payload_json,'$.modelSelection.model')='gemini-direct')
    AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runs active
        WHERE active.thread_id=s.thread_id AND active.status IN ('starting','running','waiting','preparing')
          AND active.run_id GLOB 'direct-run:*')";

pub(super) fn direct_parent(run: &Value, thread: &Value) -> bool {
    run["id"]
        .as_str()
        .is_some_and(|id| id.starts_with("direct-run:"))
        || run["modelSelection"]["model"] == "gemini-direct"
        || thread["modelSelection"]["model"] == "gemini-direct"
}

type Result<T = ()> = std::result::Result<T, SqliteError>;

pub(super) fn request_node(node: &Value, request_id: &str) -> bool {
    node["kind"] != "root_turn"
        && (node["runtimeRequestId"] == request_id
            || (node["runtimeRequestId"].is_null()
                && matches!(
                    node["kind"].as_str(),
                    Some(
                        "approval"
                            | "user_input"
                            | "runtime_request"
                            | "approval_request"
                            | "user_input_request"
                    )
                )))
}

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
            if task["completionWake"] == "never"
                && matches!(
                    task["completionDelivery"]["state"].as_str(),
                    Some("pending" | "claimed")
                )
            {
                task["completionDelivery"] = json!({"state":"disposed","observedByRunId":null});
                cohort::update(tx, input, &mut task, false)?;
            } else if task["completionWake"] == "always"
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
            if matches!(
                task["status"].as_str(),
                Some("running" | "pending" | "waiting")
            ) {
                if !task["remoteChild"].is_null() {
                    return Err(reject("cannot stop a remote executor locally"));
                }
                task["completionDelivery"] = json!({"state":"disposed","observedByRunId":null});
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
        "delegated_task.request" => {
            let mut launch = cmd.clone();
            let preset = preset::for_child(&mut launch, state)?;
            spawn::request(tx, input, &launch, state, thread, &preset)
        }
        "runtime-request.respond"
        | "runtime-request.parent-respond"
        | "runtime-request.parent-review.takeover"
        | "thread.user-input.dismiss" => response::resolve(tx, input, cmd, state, thread),
        _ => task_update(tx, input, cmd),
    }
}
