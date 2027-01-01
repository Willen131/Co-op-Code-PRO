//! Plan a family deletion from live, direct edges under the writer lock.
use super::{CommitCommandInput, import::emit};
use crate::event_sink::command::reject;
use coop_orchestrator::{CommandEnvelope, OrchestratorDecider, OutboxEffectType, ThreadProjection};
use coop_sqlite::SqliteError;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Default)]
pub(crate) struct Signals {
    pub(crate) cancelled_effect_ids: Vec<String>,
    pub(crate) interrupted_runs: Vec<(String, String)>,
}

pub(crate) fn check_not_deleted(tx: &Transaction<'_>, tid: &str) -> Result<(), SqliteError> {
    if tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_deleted_thread_ids WHERE thread_id=?1)",
        )?
        .query_row([tid], |r| r.get::<_, bool>(0))?
    {
        return Err(reject("thread id was deleted"));
    }
    Ok(())
}

enum Kind {
    Delegate,
    Attached,
    Independent,
}

struct Child {
    id: String,
    lineage: Value,
    kind: Kind,
}

fn children(tx: &Transaction<'_>) -> Result<HashMap<String, Vec<Child>>, SqliteError> {
    // Read only the edges once. Repeated scans by parent would be quadratic on deep trees.
    let mut stmt = tx.prepare(
        "SELECT json_extract(t.payload_json,'$.lineage.parentThreadId'), t.thread_id,
                json_extract(t.payload_json,'$.lineage'), json_extract(t.payload_json,'$.creationSource'),
                (SELECT s.origin FROM orchestration_v2_projection_subagents s
                 WHERE s.child_thread_id=t.thread_id
                   AND s.thread_id=json_extract(t.payload_json,'$.lineage.parentThreadId')
                 ORDER BY s.origin DESC LIMIT 1)
         FROM orchestration_v2_projection_threads t
         WHERE t.deleted_at IS NULL AND json_type(t.payload_json,'$.lineage.parentThreadId')='text'
         ORDER BY t.thread_id",
    )?;
    let mut rows = stmt.query([])?;
    let mut edges = HashMap::<String, Vec<Child>>::new();
    while let Some(row) = rows.next()? {
        let lineage: Value = serde_json::from_str(&row.get::<_, String>(2)?).map_err(reject)?;
        let source: Option<String> = row.get(3)?;
        let origin: Option<String> = row.get(4)?;
        let kind = match lineage["relationshipToParent"].as_str() {
            Some("sideChat" | "side_chat") => Kind::Attached,
            _ if lineage["sideChat"] == true => Kind::Attached,
            Some("subagent")
                if source.as_deref() == Some("provider")
                    || origin.as_deref() == Some("provider_native") =>
            {
                Kind::Attached
            }
            // Legacy threads can have a server-owned parent link without a task history row.
            Some("subagent") if matches!(origin.as_deref(), None | Some("app_owned")) => {
                Kind::Delegate
            }
            _ => Kind::Independent,
        };
        edges.entry(row.get(0)?).or_default().push(Child {
            id: row.get(1)?,
            lineage,
            kind,
        });
    }
    Ok(edges)
}

fn plan(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
) -> Result<Vec<String>, SqliteError> {
    let mut selected = HashSet::new();
    let ids = cmd.command.fields.get("delegatedThreadIds");
    if let Some(ids) = ids {
        for id in ids
            .as_array()
            .ok_or_else(|| reject("Expected delegated thread IDs"))?
        {
            let id = id
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| reject("Invalid child ID"))?;
            if id == cmd.thread_id || !selected.insert(id) {
                return Err(reject("Duplicate thread deletion"));
            }
        }
    }
    let cascade_all = input.command_type == "scratch.delete" && ids.is_none();
    let mut edges = children(tx)?;
    let mut delete = vec![cmd.thread_id.clone()];
    let mut queue = VecDeque::from([(cmd.thread_id.clone(), None::<String>, true, false)]);
    while let Some((parent, retained_root, in_family, selected_branch)) = queue.pop_front() {
        for Child {
            id,
            mut lineage,
            kind,
        } in edges.remove(&parent).unwrap_or_default()
        {
            if id == cmd.thread_id {
                return Err(reject("Cyclic thread lineage"));
            }
            let in_family = in_family && !matches!(kind, Kind::Independent);
            let remove = match kind {
                Kind::Attached => retained_root.is_none(),
                Kind::Delegate => {
                    let include = in_family && (cascade_all || selected.remove(id.as_str()));
                    // Sibling branches can be kept independently. Once a branch
                    // was selected, a newly appeared delegate requires reconfirmation.
                    if selected_branch && !include {
                        return Err(reject("Delegated descendant set changed; please reconfirm"));
                    }
                    include
                }
                Kind::Independent => false,
            };
            if remove {
                delete.push(id.clone());
                queue.push_back((
                    id,
                    None,
                    in_family,
                    selected_branch || matches!(kind, Kind::Delegate),
                ));
            } else {
                let root = retained_root.as_ref().unwrap_or(&id);
                if retained_root.is_none() {
                    lineage["parentThreadId"] = Value::Null;
                    lineage["relationshipToParent"] = Value::Null;
                    lineage["sideChat"] = json!(false);
                }
                lineage["rootThreadId"] = json!(root);
                emit(
                    input,
                    &id,
                    "thread.metadata-updated",
                    json!({"lineage": lineage, "updatedAt": cmd.occurred_at}),
                    &cmd.occurred_at,
                );
                queue.push_back((id.clone(), Some(root.clone()), in_family, false));
            }
        }
    }
    if !selected.is_empty() {
        return Err(reject("Delegated descendant set changed; please reconfirm"));
    }
    Ok(coop_orchestrator::deletion_execution_order(delete))
}

fn stop_and_cancel_thread_runs(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    tid: &str,
    signals: &mut Signals,
) -> Result<(), SqliteError> {
    let mut sub_input = CommitCommandInput {
        command_id: format!("{}:delstop:{tid}", input.command_id),
        command_type: "thread.stop".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: tid.to_owned(),
        occurred_at: input.occurred_at.clone(),
        actor_kind: input.actor_kind.clone(),
        events: Vec::new(),
        effects: Vec::new(),
        cancel_outbox: None,
        barrier_threads: Vec::new(),
    };
    let mut stop_fields = serde_json::Map::new();
    stop_fields.insert("stopDelegatedTasks".into(), json!(false));
    crate::event_sink::recovery::stop(tx, &mut sub_input, &stop_fields)?;
    // stop() also settles orphan attempts. Capture their run IDs while the projections exist.
    let mut active = HashSet::new();
    for event in sub_input.events {
        if event.payload["status"] != "queued"
            && let Some(run) = &event.base.run_id
            && active.insert(run.clone())
        {
            signals.interrupted_runs.push((tid.to_owned(), run.clone()));
        }
        input.events.push(event);
    }
    let mut q_stmt = tx.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND status='queued'",
    )?;
    for row in q_stmt.query_map([tid], |r| r.get::<_, String>(0))? {
        let raw = row?;
        let mut run: Value = serde_json::from_str(&raw).map_err(reject)?;
        run["status"] = json!("cancelled");
        run["completedAt"] = json!(input.occurred_at);
        emit(input, tid, "run.updated", run, &input.occurred_at.clone());
    }
    let outbox_now =
        crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(&input.occurred_at);
    if let Some(filter) = sub_input.cancel_outbox {
        signals
            .cancelled_effect_ids
            .extend(crate::event_sink_sql::sql_cancel_outbox!(
                tx,
                filter,
                outbox_now.as_str()
            ));
    }
    // Include leased work and effects outside the transient stop filter, including rollback.
    let mut cancel = tx.prepare(
        "UPDATE orchestration_v2_effect_outbox
         SET status='cancelled', lease_owner=NULL, lease_expires_at=NULL, updated_at=?2, completed_at=?2
         WHERE thread_id=?1 AND status IN ('pending','running') RETURNING effect_id",
    )?;
    for row in cancel.query_map((tid, outbox_now.as_str()), |r| r.get::<_, String>(0))? {
        signals.cancelled_effect_ids.push(row?);
    }
    Ok(())
}

pub(crate) fn delete_family(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    parent_state: &ThreadProjection,
    signals: &mut Signals,
) -> Result<(), SqliteError> {
    let delete_order = plan(tx, input, cmd)?;
    for tid in &delete_order {
        stop_and_cancel_thread_runs(tx, input, tid, signals)?;
        let mut t_state = if tid == &cmd.thread_id {
            parent_state.clone()
        } else {
            let raw: String = tx
                .query_row(
                    "SELECT payload_json FROM orchestration_v2_projection_threads \
                     WHERE thread_id=?1 AND deleted_at IS NULL",
                    [tid],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| reject("Descendant thread missing"))?;
            let mut st = ThreadProjection::empty(tid);
            st.exists = true;
            st.thread = serde_json::from_str(&raw).map_err(reject)?;
            st
        };
        t_state.runs.clear();
        t_state.messages.clear();
        let mut del_cmd = cmd.clone();
        del_cmd.thread_id = tid.clone();
        del_cmd.command.command_type = "thread.delete".into();
        del_cmd.command.fields.clear();
        if let Some(archived) = &t_state.thread.archived_at {
            del_cmd
                .command
                .fields
                .insert("archivedAt".into(), json!(archived));
        }
        let outcome = OrchestratorDecider::decide(&t_state, &del_cmd).map_err(reject)?;
        for mut event in outcome.events {
            event.base.id = format!("evt:{}:{}", cmd.command_id, input.events.len());
            input.events.push(event);
        }
        for mut effect in outcome.effects {
            if effect.effect_type == OutboxEffectType::DelegatedTasksStop {
                // The selected runs are stopped synchronously. Never stop retained children.
                effect.payload["childThreadIds"] = json!([]);
            }
            effect.effect_id = format!("eff:{}:{}", cmd.command_id, input.effects.len());
            input.effects.push(effect);
        }
    }
    Ok(())
}
