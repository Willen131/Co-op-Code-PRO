//! Bind the entire local subtree while holding the receipt writer. The control
//! worker can then safely ignore an already stopped run or a later replacement.
use super::{CommitCommandInput, command::reject, deletion::Signals};
use crate::event_sink::recovery;
use coop_orchestrator::{CommandEnvelope, OutboxDecision, OutboxEffectType};
use coop_sqlite::SqliteError;
use rusqlite::Transaction;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub(in crate::event_sink) fn cascade(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    signals: &mut Signals,
) -> Result<(), SqliteError> {
    let root = &cmd.thread_id;
    let single = cmd.command.command_type == "subagent.stop";
    let fields = &cmd.command.fields;
    let mut stack = vec![root.clone()];
    let mut seen = HashSet::from([root.clone()]);
    let mut children = Vec::new();
    let mut edges=tx.prepare_cached("SELECT s.child_thread_id,s.subagent_id,
            s.status IN ('pending','running','waiting')
        FROM orchestration_v2_projection_subagents s
        JOIN orchestration_v2_projection_threads p ON p.thread_id=s.thread_id
        JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id AND c.project_id=p.project_id
        WHERE s.thread_id=?1 AND s.origin='app_owned' AND c.deleted_at IS NULL AND p.deleted_at IS NULL
          AND json_extract(c.payload_json,'$.lineage.parentThreadId')=s.thread_id
          AND json_extract(c.payload_json,'$.lineage.relationshipToParent')='subagent'
          AND json_extract(s.payload_json,'$.remoteChild') IS NULL
          AND (?2 IS NULL OR s.subagent_id=?2)
        ORDER BY s.subagent_id")?;
    while let Some(parent) = stack.pop() {
        let selected = single && parent == *root;
        let task = if selected {
            Some(
                fields["subagentId"]
                    .as_str()
                    .ok_or_else(|| reject("missing task"))?,
            )
        } else {
            None
        };
        let mut rows = edges.query((&parent, task))?;
        while let Some(row) = rows.next()? {
            let child: String = row.get(0)?;
            let id: String = row.get(1)?;
            if !seen.insert(child.clone()) {
                return Err(reject("invalid delegation tree"));
            }
            // Completed parents can still own live grandchildren.
            stack.push(child.clone());
            if !row.get::<_, bool>(2)? {
                continue;
            }
            if selected
                && (fields.get("childThreadId").is_some_and(|v| v != &child)
                    || fields
                        .get("executorRunId")
                        .is_some_and(|v| v.as_str().is_none()))
            {
                return Err(reject("child executor changed"));
            }
            let executor = fields
                .get("executorRunId")
                .and_then(Value::as_str)
                .filter(|_| selected);
            let valid:bool=tx.query_row("SELECT NOT EXISTS(
                SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
                  AND status NOT IN ('completed','interrupted','cancelled','failed','rolled_back')
                  AND (json_extract(payload_json,'$.delegatedTaskId')<>?2 OR
                       (?4 AND status<>'queued' AND json_extract(payload_json,'$.delegatedTaskId') IS NULL)))
                AND (?3 IS NULL OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
                  WHERE thread_id=?1 AND run_id=?3 AND json_extract(payload_json,'$.delegatedTaskId')=?2
                  AND status IN ('starting','running','waiting')))",(&child,&id,executor,single),|r|r.get(0))?;
            if !valid {
                return Err(reject("child executor changed"));
            }
            if parent == *root {
                children.push(child.clone());
            }
            let mut sub = CommitCommandInput {
                command_id: format!("{}:cascade:{child}", input.command_id),
                command_type: "thread.stop".into(),
                aggregate_kind: "thread".into(),
                aggregate_id: child.clone(),
                actor_kind: input.actor_kind.clone(),
                occurred_at: input.occurred_at.clone(),
                events: vec![],
                effects: vec![],
                barrier_threads: vec![],
                cancel_outbox: None,
            };
            recovery::stop_thread(tx, &mut sub, &Map::new(), true)?;
            for event in sub.events {
                if event.event_type == "run.updated"
                    && event.payload["status"] == "interrupted"
                    && let Some(run) = &event.base.run_id
                {
                    signals.interrupted_runs.push((child.clone(), run.clone()));
                }
                input.events.push(event);
            }
            if let Some(filter) = sub.cancel_outbox {
                let now = crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(
                    &input.occurred_at,
                );
                signals
                    .cancelled_effect_ids
                    .extend(crate::event_sink_sql::sql_cancel_outbox!(
                        tx,
                        filter,
                        now.as_str()
                    ));
            }
        }
    }
    if single
        && seen.len() == 1
        && input.events.iter().any(|event| {
            event.event_type == "subagent.updated"
                && event.payload["status"] == "cancelled"
                && event.payload["childThreadId"].is_string()
        })
    {
        return Err(reject("unverified delegated child"));
    }
    if !children.is_empty() && !single {
        input.effects.push(OutboxDecision {
            effect_id: format!("effect:{}:delegated-tasks.stop", input.command_id),
            thread_id: root.clone(),
            effect_type: OutboxEffectType::DelegatedTasksStop,
            payload: json!({"type":"delegated-tasks.stop","childThreadIds":children}),
        });
    }
    Ok(())
}
