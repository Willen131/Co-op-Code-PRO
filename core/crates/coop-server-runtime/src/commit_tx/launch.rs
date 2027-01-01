//! Only the single SQLite writer can decide whether a launch is still current.
use super::*;
use coop_contracts::EventBase;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

const QUEUED: &str = "queued_for_slot";

pub(super) fn project(db: &Connection, input: &mut CommitCommandInput) -> Result<(), SqliteError> {
    if input.command_type == "provider.launch" {
        refresh(db, input)?;
    }
    let mut parents = Vec::new();
    for event in &mut input.events {
        let run = &mut event.payload;
        if event.event_type == "subagent.updated" {
            if input.command_type == "delegated_task.request" && run["origin"] == "app_owned" {
                run["launchPhase"] = json!(QUEUED);
            } else if !matches!(run["status"].as_str(), Some("pending" | "running")) {
                clear(run);
            }
            continue;
        }
        if !matches!(event.event_type.as_str(), "run.created" | "run.updated") {
            continue;
        }
        if run["status"] != "starting" {
            clear(run);
        } else if input.command_type != "provider.launch"
            && input.effects.iter().any(|e| {
                e.effect_type == coop_orchestrator::OutboxEffectType::ProviderTurnStart
                    && e.payload["runId"] == run["id"]
            })
        {
            run["launchPhase"] = json!(QUEUED);
        }
        let Some(task) = event.payload["delegatedTaskId"].as_str() else {
            continue;
        };
        if input.command_type != "delegated_task.request"
            && let Some(parent) = parent_phase(db, task, event)?
        {
            parents.push(parent);
        }
    }
    for event in parents {
        if !input
            .events
            .iter()
            .any(|e| e.event_type == "subagent.updated" && e.payload["id"] == event.payload["id"])
        {
            input.events.push(event);
        }
    }
    Ok(())
}

fn clear(payload: &mut Value) {
    if let Some(map) = payload.as_object_mut() {
        map.remove("launchPhase");
    }
}

fn refresh(db: &Connection, input: &mut CommitCommandInput) -> Result<(), SqliteError> {
    let [event] = input.events.as_mut_slice() else {
        return Err(command::reject("expected a single launch update"));
    };
    let phase = &event.payload["launchPhase"];
    let raw = db.query_row(
        "SELECT payload_json, strftime('%Y-%m-%dT%H:%M:%fZ','now') FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND run_id=?2 AND status='starting'
           AND json_extract(payload_json,'$.activeAttemptId')=?3",
        (&event.base.thread_id,&event.base.run_id,event.payload["activeAttemptId"].as_str()),
        |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))
    ).optional()?;
    let (raw, now) = raw.ok_or_else(|| command::reject("launch already ended"))?;
    input.occurred_at = now.clone();
    event.base.occurred_at = now;
    let mut run: Value = serde_json::from_str(&raw).map_err(command::reject)?;
    if run["launchPhase"] == *phase || run["launchPhase"] == "starting" {
        return Err(command::reject("stale launch phase"));
    }
    run["launchPhase"] = phase.clone();
    event.payload = run;
    Ok(())
}

fn parent_phase(
    db: &Connection,
    task: &str,
    event: &OrchestrationDomainEvent,
) -> Result<Option<OrchestrationDomainEvent>, SqliteError> {
    let record = db.query_row(
        "SELECT thread_id,run_id,payload_json FROM orchestration_v2_projection_subagents
         WHERE subagent_id=?1 AND child_thread_id=?2 AND origin='app_owned'
           AND status IN ('running','pending') AND json_extract(payload_json,'$.cancelledRunId') IS NULL",
        (task,&event.base.thread_id), |r| Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?))
    ).optional()?;
    let Some((thread_id, run_id, raw)) = record else {
        return Ok(None);
    };
    let mut payload: Value = serde_json::from_str(&raw).map_err(command::reject)?;
    let phase = &event.payload["launchPhase"];
    if payload["launchPhase"] == *phase {
        return Ok(None);
    }
    if phase.is_null() {
        clear(&mut payload);
    } else {
        payload["launchPhase"] = phase.clone();
    }
    payload["updatedAt"] = json!(event.base.occurred_at);
    Ok(Some(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("{}:launch-parent", event.base.id),
            thread_id,
            run_id,
            node_id: Some(task.into()),
            ..event.base.clone()
        },
        event_type: "subagent.updated".into(),
        payload,
    }))
}
