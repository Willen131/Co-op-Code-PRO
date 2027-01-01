//! Cross-provider dispatch switch resolution, valid last-seen ordinal, and workspace root validation
//! Pre-launch failed runs never advance target_last_seen_ordinal; workspace changes force a fresh provider thread

use std::path::Path;

use coop_orchestrator::{CommandEnvelope, ThreadProjection};
use coop_sqlite::SqliteError;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};

use crate::event_sink::commit_tx::branch::handoff_budget::{
    context_boundary_ordinal, latest_output, previous_selection,
};

#[derive(Debug, Clone)]
pub(crate) struct ProviderSwitchHint {
    pub context_boundary: i64,
    pub reused_target_pt: Option<String>,
    pub target_last_seen_ordinal: Option<i64>,
}

fn workspaces_match(a: &str, b: &str) -> bool {
    Path::new(a.trim()) == Path::new(b.trim())
}

fn effective_workspace_root(
    tx: &Transaction<'_>,
    tid: &str,
    thread: &Value,
) -> Result<Option<String>, SqliteError> {
    if let Some(wt) = thread["worktreePath"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(wt.to_owned()));
    }
    Ok(tx
        .query_row(
            "SELECT COALESCE(\
                NULLIF(TRIM(json_extract(t.payload_json, '$.worktreePath')), ''), \
                NULLIF(TRIM(j.workspace_root), '')\
             ) \
             FROM orchestration_v2_projection_threads t \
             LEFT JOIN projection_projects j ON j.project_id = t.project_id \
             WHERE t.thread_id = ?1",
            [tid],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

fn latest_valid_attempt_workspace(
    tx: &Transaction<'_>,
    tid: &str,
    provider_thread_id: &str,
    boundary: i64,
) -> Result<Option<String>, SqliteError> {
    Ok(tx
        .query_row(
            "SELECT NULLIF(TRIM(json_extract(a.payload_json, '$.nativeWorkspaceRoot')), '') \
             FROM orchestration_v2_projection_runs r \
             JOIN orchestration_v2_projection_run_attempts a \
               ON a.thread_id = r.thread_id \
              AND a.run_id = r.run_id \
              AND a.attempt_id = json_extract(r.payload_json, '$.activeAttemptId') \
             WHERE r.thread_id = ?1 \
               AND r.provider_thread_id = ?2 \
               AND a.provider_thread_id = r.provider_thread_id \
               AND r.ordinal >= ?3 \
               AND (\
                 r.status IN ('completed', 'interrupted') \
                 OR (\
                   r.status IN ('failed','cancelled') \
                   AND EXISTS (\
                     SELECT 1 FROM orchestration_v2_projection_provider_turns pt \
                     WHERE pt.thread_id = r.thread_id \
                       AND pt.provider_thread_id = r.provider_thread_id \
                       AND pt.run_attempt_id = a.attempt_id\
                   )\
                 )\
               ) \
               AND NULLIF(TRIM(json_extract(a.payload_json, '$.nativeWorkspaceRoot')), '') IS NOT NULL \
             ORDER BY r.ordinal DESC, a.attempt_ordinal DESC \
             LIMIT 1",
            (tid, provider_thread_id, boundary),
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

fn find_reusable_provider_thread(
    tx: &Transaction<'_>,
    tid: &str,
    target_instance: &str,
    boundary: i64,
    thread: &Value,
) -> Result<Option<(String, Option<i64>)>, SqliteError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT p.provider_thread_id \
             FROM orchestration_v2_projection_provider_threads p \
             WHERE p.thread_id=?1 AND p.provider_instance_id=?2 \
               AND COALESCE(p.last_run_ordinal, 0) >= ?3 \
               AND json_extract(p.payload_json,'$.nativeThreadRef.strength') = 'strong' \
               AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runs r \
                   LEFT JOIN orchestration_v2_projection_messages m \
                     ON m.thread_id=r.thread_id AND m.run_id=r.run_id \
                    AND m.message_id=json_extract(r.payload_json,'$.userMessageId') AND m.role='user' \
                   WHERE r.thread_id=p.thread_id AND r.ordinal=p.last_run_ordinal \
                     AND (json_type(r.payload_json,'$.oneOffModelSelection')='object' \
                       OR json_type(m.payload_json,'$.context.oneOffModelSelection')='object')) \
             ORDER BY p.last_run_ordinal DESC, p.updated_at DESC LIMIT 1",
            (tid, target_instance, boundary),
            |r| r.get(0),
        )
        .optional()?;
    let Some(reused_pt) = existing else {
        return Ok(None);
    };
    let eff_ws = effective_workspace_root(tx, tid, thread)?;
    let att_ws = latest_valid_attempt_workspace(tx, tid, &reused_pt, boundary)?;
    if let (Some(eff), Some(att)) = (eff_ws, att_ws)
        && !workspaces_match(&eff, &att)
    {
        return Ok(None);
    }
    let last_ord = latest_output(tx, tid, boundary, Some(&reused_pt))?.map(|(ord, _)| ord);
    Ok(Some((reused_pt, last_ord)))
}

pub(crate) fn resolve_dispatch_switch(
    tx: &Transaction<'_>,
    cmd: &mut CommandEnvelope,
    state: &mut ThreadProjection,
    thread: &Value,
) -> Result<Option<ProviderSwitchHint>, SqliteError> {
    if !matches!(
        cmd.command.command_type.as_str(),
        "message.dispatch" | "queue.resume" | "queued-run.start"
    ) || !state.exists
    {
        return Ok(None);
    }
    let tid = cmd.thread_id.as_str();
    let fresh = cmd.command.fields.get("freshContext") == Some(&Value::Bool(true));
    let boundary = context_boundary_ordinal(tx, tid)?;
    let target_sel = cmd
        .command
        .fields
        .get("modelSelection")
        .or_else(|| thread.get("modelSelection"))
        .cloned()
        .unwrap_or(Value::Null);
    let target_instance = target_sel["instanceId"]
        .as_str()
        .or(state.thread.provider_instance_id.as_deref())
        .unwrap_or("codex")
        .to_owned();
    let active_pt_instance: Option<String> = if let Some(pt_id) =
        state.thread.active_provider_thread_id.as_deref()
    {
        tx.query_row(
            "SELECT provider_instance_id FROM orchestration_v2_projection_provider_threads \
             WHERE thread_id=?1 AND provider_thread_id=?2",
            (tid, pt_id),
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT provider_instance_id FROM orchestration_v2_projection_runs \
             WHERE thread_id=?1 AND ordinal>=?2 AND status NOT IN ('queued','rolled_back') \
             ORDER BY ordinal DESC LIMIT 1",
            (tid, boundary),
            |r| r.get(0),
        )
        .optional()?
    };
    let previous = if fresh { None } else { previous_selection(tx, tid, boundary)? };
    // A failed launch can change the active provider thread without delivering
    // the handoff. Retrying that destination still needs the previous output.
    let retry_handoff = previous.as_ref().is_some_and(|p| p["instanceId"] != target_instance);
    if !fresh && (retry_handoff || active_pt_instance.as_deref().is_some_and(|prev| prev != target_instance)) {
        let reusable = find_reusable_provider_thread(tx, tid, &target_instance, boundary, thread)?;
        state.thread.provider_instance_id = Some(target_instance);
        if target_sel.is_object() {
            state.thread.model_selection = Some(target_sel);
        }
        cmd.command.fields.remove("modelSwitch");
        if let Some((reused_pt, last_ord)) = reusable {
            state.thread.active_provider_thread_id = Some(reused_pt.clone());
            return Ok(Some(ProviderSwitchHint {
                context_boundary: boundary,
                reused_target_pt: Some(reused_pt),
                target_last_seen_ordinal: last_ord,
            }));
        }
        state.thread.active_provider_thread_id = None;
        return Ok(Some(ProviderSwitchHint {
            context_boundary: boundary,
            reused_target_pt: None,
            target_last_seen_ordinal: None,
        }));
    }
    if cmd.command.command_type == "message.dispatch"
        && !cmd.command.fields.contains_key("modelSwitch")
        && target_sel.is_object()
    {
        let effective = cmd.command.fields.get("context")
            .and_then(|context| context.get("oneOffModelSelection"))
            .filter(|selection| selection.is_object())
            .unwrap_or(&target_sel);
        if !fresh && active_pt_instance.is_some()
            && effective["instanceId"] == target_instance
            && let Some(previous) = previous
            && previous["instanceId"] == target_instance
            && previous != *effective
        {
            let change = json!({ "from": previous, "to": effective });
            cmd.command.fields.insert("modelSwitch".into(), change);
        } else if cmd.command.fields.contains_key("modelSelection") {
            // Suppress the decider's preference-based fallback for a fresh session
            // or unchanged effective model. This working projection is command-local.
            state.thread.model_selection = Some(target_sel);
        }
    }
    Ok(None)
}
