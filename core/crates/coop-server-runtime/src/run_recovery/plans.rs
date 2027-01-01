//! Reconcile provider snapshots and task_plan updates under the projection write lock.
use super::*;
use rusqlite::OptionalExtension;
use std::collections::HashMap;

/// Attach elapsed times only when both the step ID and its label still identify the same work.
pub fn plan_durations(
    db: &Connection,
    previous: &Value,
    steps: &mut [Value],
    now: &str,
) -> Result<(), SqliteError> {
    let prior: HashMap<_, _> = previous["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s["id"].as_str()?, s)))
        .collect();
    let lookup = |s: &Value| {
        prior
            .get(s["id"].as_str()?)
            .copied()
            .filter(|p| p["text"] == s["text"])
    };
    let terminal = |s: &Value| matches!(s["status"].as_str(), Some("completed" | "failed" | "stopped"));
    let changed = steps
        .iter()
        .any(|s| terminal(s) && lookup(s).is_none_or(|p| p["status"] != s["status"]));
    let mut elapsed =
        db.prepare("SELECT round((unixepoch(?1,'subsec')-unixepoch(?2,'subsec'))*1000)")?;
    let mut consumed = false;
    for s in steps {
        let old = lookup(s);
        let same = old.is_some_and(|p| p["status"] == s["status"]);
        let anchor = old.and_then(|p| p["durationAnchorAt"].as_str());
        if let Some(obj) = s.as_object_mut() {
            obj.remove("durationAnchorAt");
            obj.remove("durationMs");
        }
        if !terminal(s) {
            let keep = same && (s["status"] == "running" || !changed);
            s["durationAnchorAt"] = json!(anchor.filter(|_| keep).unwrap_or(now));
        } else if same {
            if let Some(old) = old {
                for key in ["durationAnchorAt", "durationMs"] {
                    if let Some(v) = old.get(key) {
                        s[key] = v.clone()
                    }
                }
            }
        } else {
            let running = old.is_some_and(|p| p["status"] == "running");
            if let Some(anchor) = anchor.filter(|_| running || !consumed) {
                let ms = elapsed
                    .query_row([now, anchor], |r| r.get::<_, Option<f64>>(0))?
                    .unwrap_or_default() as i64;
                if ms > 0 {
                    s["durationMs"] = json!(ms)
                }
                if running {
                    s["durationAnchorAt"] = json!(anchor)
                }
            }
            consumed = true;
        }
    }
    Ok(())
}

pub(crate) fn close_todo(plan: &mut Value, terminal: &str) {
    let cancelled = matches!(terminal, "cancelled" | "canceled" | "superseded")
        || plan["status"] == "superseded";
    let mut empty = true;
    let mut complete = true;
    for step in plan["steps"].as_array_mut().into_iter().flatten() {
        empty = false;
        if matches!(step["status"].as_str(), Some("running" | "in_progress")) {
            step["status"] = json!("pending");
        }
        if step["status"] == "pending"
            && let Some(fields) = step.as_object_mut()
        {
            // A paused checklist must not charge the time between turns.
            fields.remove("durationAnchorAt");
        }
        complete &= step["status"] == "completed";
    }
    plan["status"] = json!(if cancelled || empty {
        "superseded"
    } else if complete {
        "completed"
    } else {
        "active"
    });
}

fn todo_event(event: &OrchestrationDomainEvent) -> bool {
    (event.event_type == "plan.updated" && event.payload["kind"] == "todo_list")
        || (event.event_type == "turn-item.updated" && event.payload["type"] == "todo_list")
}

// A task_plan update may have committed since the provider last emitted its in-memory copy.
// Rebuild the closing pair from the projection under the same lock that closes the run.
pub(crate) fn prepare_provider_plans(
    db: &Connection,
    input: &mut CommitCommandInput,
) -> Result<(), SqliteError> {
    if input.command_id.starts_with("direct:") {
        return Ok(());
    }
    if let Some((run, status)) = input.events.iter().find_map(|event| {
        if event.event_type != "run.updated" {
            return None;
        }
        let status = event.payload["status"].as_str()?;
        let run = event.base.run_id.as_ref()?;
        matches!(status, "completed" | "interrupted" | "failed" | "cancelled")
            .then(|| (run.clone(), status.to_owned()))
    }) {
        input
            .events
            .retain(|event| event.base.run_id.as_ref() != Some(&run) || !todo_event(event));
        return settle_direct_plan(db, input, &run, &status);
    }
    let Some(index) = input.events.iter().position(|event| {
        event.event_type == "plan.updated" && event.payload["kind"] == "todo_list"
    }) else {
        return Ok(());
    };
    let event = &input.events[index];
    let Some(run) = event.base.run_id.clone() else {
        return Ok(());
    };
    let id = event.payload["id"]
        .as_str()
        .ok_or_else(|| reject("missing plan id"))?
        .to_owned();
    let Some(card) = input.events.iter().position(|ev| {
        ev.event_type == "turn-item.updated"
            && ev.payload["type"] == "todo_list"
            && ev.payload["planId"] == id
            && ev.base.run_id.as_ref() == Some(&run)
    }) else {
        return Ok(());
    };
    let stopped: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND run_id=?2 AND status='completed')",
        (&input.aggregate_id, &run),
        |r| r.get(0),
    )?;
    if stopped {
        return Err(reject("plan owner already completed"));
    }
    let native = !input.events[card].payload["nativeItemRef"]["nativeId"]
        .as_str()
        .is_some_and(|id| id.starts_with("mcp:task_plan:"));
    if native && reconcile_native(db, input, &run, index, card)? {
        return Ok(());
    }
    let prior: Option<String> = db
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_plans
         WHERE thread_id=?1 AND run_id=?2 AND plan_id=?3 AND kind='todo_list'",
            (&input.aggregate_id, &run, &id),
            |r| r.get(0),
        )
        .optional()?;
    let previous: Value = prior
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(reject)?
        .unwrap_or_default();
    if native && previous["status"] == "superseded" && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_plans
         WHERE thread_id=?1 AND run_id=?2 AND kind='todo_list' AND status IN ('active','completed'))",
        (&input.aggregate_id, &run), |row| row.get::<_,bool>(0))? {
        // A delayed snapshot of an old provider key cannot revive it over its replacement.
        input.events.remove(index.max(card));
        input.events.remove(index.min(card));
        return Ok(());
    }
    let plan = &mut input.events[index].payload;
    if native && let Some(steps) = plan["steps"].as_array_mut() {
        plan_durations(db, &previous, steps, &input.occurred_at)?;
        if plan["status"] == "superseded" {
            close_todo(plan, "superseded");
        }
        input.events[card].payload["steps"] = plan["steps"].clone();
    }
    if input.events[index].payload["status"] != "superseded" && prior.is_none() {
        replace_active_plans(db, input, &run, &id)?;
    }
    Ok(())
}

// Native snapshots lack the MCP step IDs. Accept a matching checklist only when it
// advances progress, keeping the authoritative card, its node, and all step metadata.
fn reconcile_native(
    db: &Connection,
    input: &mut CommitCommandInput,
    run: &str,
    index: usize,
    card: usize,
) -> Result<bool, SqliteError> {
    let authoritative = db
        .query_row(
            "SELECT p.payload_json, i.payload_json, n.payload_json
         FROM orchestration_v2_projection_plans p
         JOIN orchestration_v2_projection_turn_items i ON i.thread_id=p.thread_id
          AND i.run_id=p.run_id AND i.node_id=p.node_id AND i.type='todo_list'
          AND json_extract(i.payload_json,'$.planId')=p.plan_id
         JOIN orchestration_v2_projection_nodes n ON n.thread_id=p.thread_id
          AND n.run_id=p.run_id AND n.node_id=p.node_id AND n.kind='todo_list'
         WHERE p.thread_id=?1 AND p.run_id=?2 AND p.kind='todo_list' AND p.status<>'superseded'
           AND json_extract(i.payload_json,'$.nativeItemRef.nativeId') GLOB 'mcp:task_plan:*'
         ORDER BY i.ordinal DESC LIMIT 1",
            (&input.aggregate_id, run),
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((raw, item, node)) = authoritative else {
        return Ok(false);
    };
    let mut plan: Value = serde_json::from_str(&raw).map_err(reject)?;
    let incoming = &input.events[index].payload;
    let rank = |step: &Value| match step["status"].as_str() {
        Some("completed") => 3,
        Some("failed") => 2,
        Some("running") => 1,
        _ => 0,
    };
    let mut steps = plan["steps"].as_array().cloned().unwrap_or_default();
    let next = incoming["steps"]
        .as_array()
        .ok_or_else(|| reject("missing plan steps"))?;
    if incoming["status"] == "superseded"
        || steps.len() != next.len()
        || steps
            .iter()
            .zip(next)
            .any(|(a, b)| a["text"] != b["text"] || rank(a) > rank(b))
        || steps.iter().zip(next).all(|(a, b)| rank(a) == rank(b))
    {
        input.events.remove(index.max(card));
        input.events.remove(index.min(card));
        return Ok(true);
    }
    for (step, update) in steps.iter_mut().zip(next) {
        step["status"] = update["status"].clone();
    }
    plan_durations(db, &plan, &mut steps, &input.occurred_at)?;
    let complete = steps.iter().all(|s| s["status"] == "completed");
    plan["status"] = json!(if complete { "completed" } else { "active" });
    plan["updatedAt"] = json!(input.occurred_at);
    plan["steps"] = Value::Array(steps);
    let mut item: Value = serde_json::from_str(&item).map_err(reject)?;
    item["steps"] = plan["steps"].clone();
    item["updatedAt"] = json!(input.occurred_at);
    if complete {
        let mut node: Value = serde_json::from_str(&node).map_err(reject)?;
        for child in [&mut node, &mut item] {
            child["status"] = json!("completed");
            child["completedAt"] = json!(input.occurred_at);
        }
        emit(input, "node.updated", run, node);
    }
    for (idx, payload) in [(index, plan), (card, item)] {
        input.events[idx].base.node_id = payload["nodeId"].as_str().map(str::to_owned);
        input.events[idx].payload = payload;
    }
    Ok(true)
}

fn replace_active_plans(
    db: &Connection,
    input: &mut CommitCommandInput,
    run: &str,
    id: &str,
) -> Result<(), SqliteError> {
    let mut stmt = db.prepare(
        "SELECT p.run_id,p.node_id,p.plan_id,p.payload_json FROM orchestration_v2_projection_plans p
         JOIN orchestration_v2_projection_runs r ON r.thread_id=p.thread_id AND r.run_id=p.run_id
         WHERE p.thread_id=?1 AND p.kind='todo_list' AND p.status='active' AND p.plan_id<>?3
            AND (p.run_id=?2 OR (r.status IN ('completed','interrupted','failed')
                AND r.ordinal<(SELECT ordinal FROM orchestration_v2_projection_runs
                    WHERE thread_id=?1 AND run_id=?2)))")?;
    let mut rows = stmt.query((&input.aggregate_id, run, id))?;
    while let Some(row) = rows.next()? {
        let old_run: String = row.get(0)?;
        let node: String = row.get(1)?;
        let old_id: String = row.get(2)?;
        let mut plan: Value = serde_json::from_str(&row.get::<_, String>(3)?).map_err(reject)?;
        close_todo(&mut plan, "superseded");
        plan["updatedAt"] = json!(input.occurred_at);
        if old_run == run {
            stage_direct_children(
                db,
                input,
                run,
                &node,
                &old_id,
                "interrupted",
                &plan["steps"],
            )?;
        }
        emit(input, "plan.updated", &old_run, plan);
    }
    Ok(())
}
