//! Bind delayed control operations to the task and attempt visible in the write transaction.
use super::CommitCommandInput;
use coop_sqlite::SqliteError;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};

pub(crate) fn bind_stops(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
) -> Result<(), SqliteError> {
    for effect in &mut input.effects {
        if effect.effect_type != coop_orchestrator::OutboxEffectType::DelegatedTasksStop {
            continue;
        }
        let mut stmt=tx.prepare("SELECT s.child_thread_id,s.subagent_id,r.run_id
          FROM orchestration_v2_projection_subagents s
          JOIN orchestration_v2_projection_runs r ON r.thread_id=s.child_thread_id
          WHERE s.thread_id=?1 AND s.origin='app_owned' AND s.status IN ('pending','running','waiting')
          AND r.status IN ('pending','preparing','starting','running','waiting','compacting','releasing','interrupting')
          AND (json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
          OR (json_extract(r.payload_json,'$.delegatedTaskId') IS NULL AND EXISTS(
            SELECT 1 FROM orchestration_v2_projection_threads c WHERE c.thread_id=s.child_thread_id
            AND json_extract(c.payload_json,'$.lineage.parentThreadId')=s.thread_id
            AND json_extract(c.payload_json,'$.lineage.relationshipToParent')='subagent')))
          ORDER BY r.ordinal DESC")?;
        let mut targets = Vec::new();
        let mut rows = stmt.query([&effect.thread_id])?;
        while let Some(row) = rows.next()? {
            let child: String = row.get(0)?;
            if effect.payload["childThreadIds"]
                .as_array()
                .is_some_and(|ids| !ids.iter().any(|id| id == &child))
            {
                continue;
            }
            targets.push(
                json!({"child":child,"task":row.get::<_,String>(1)?,"run":row.get::<_,String>(2)?}),
            );
        }
        effect.payload["targets"] = Value::Array(targets);
    }
    Ok(())
}

pub(crate) fn refresh_waiting(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
) -> Result<(), SqliteError> {
    let mut keep = Vec::with_capacity(input.events.len());
    for mut ev in input.events.drain(..) {
        let id = &ev.base.id;
        if !id.ends_with(":wait-run")
            && !id.contains(":wait-subagent:")
            && !id.starts_with("evt:request-status:")
        {
            keep.push(ev);
            continue;
        }
        let tid = &ev.base.thread_id;
        let target = &ev.payload["status"];
        let entering = target == "waiting";
        let raw: Option<String> = if ev.event_type == "run.updated" {
            tx.query_row(
                "SELECT payload_json FROM orchestration_v2_projection_runs
                WHERE thread_id=?1 AND run_id=?2 AND status=?3
                AND json_extract(payload_json,'$.activeAttemptId')=?4",
                (
                    tid,
                    ev.base.run_id.as_deref(),
                    if entering { "running" } else { "waiting" },
                    ev.payload["activeAttemptId"].as_str(),
                ),
                |row| row.get(0),
            )
            .optional()?
        } else {
            let (table, column) = match ev.event_type.as_str() {
                "subagent.updated" => ("subagents", "subagent_id"),
                "node.updated" => ("nodes", "node_id"),
                "turn-item.updated" => ("turn_items", "node_id"),
                _ => {
                    keep.push(ev);
                    continue;
                }
            };
            tx.query_row(&format!("SELECT t.payload_json FROM orchestration_v2_projection_{table} t
                JOIN orchestration_v2_projection_subagents s ON s.thread_id=t.thread_id AND s.subagent_id=t.{column}
                WHERE s.thread_id=?1 AND s.subagent_id=?2 AND s.child_thread_id=?3 AND s.run_id IS ?4
                  AND s.origin='app_owned' AND json_extract(s.payload_json,'$.cancelledRunId') IS NULL
                  AND json_extract(s.payload_json,'$.result') IS NULL
                  AND ((?5 AND s.status IN ('pending','running')) OR (NOT ?5 AND s.status='waiting'))
                  AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs p WHERE p.thread_id=s.thread_id
                    AND p.run_id=s.run_id AND p.status IN ('interrupted','cancelled','failed','rolled_back'))"),
                (tid,ev.base.node_id.as_deref(),&input.aggregate_id,ev.base.run_id.as_deref(),entering),|row|row.get(0)).optional()?
        };
        let Some(raw) = raw else { continue };
        let mut current: Value = serde_json::from_str(&raw).map_err(super::command::reject)?;
        if current["id"] != ev.payload["id"] {
            continue;
        }
        current["status"] = target.clone();
        if matches!(
            ev.event_type.as_str(),
            "subagent.updated" | "turn-item.updated"
        ) {
            current["updatedAt"] = json!(ev.base.occurred_at);
        }
        ev.payload = current;
        keep.push(ev);
    }
    input.events = keep;
    Ok(())
}
