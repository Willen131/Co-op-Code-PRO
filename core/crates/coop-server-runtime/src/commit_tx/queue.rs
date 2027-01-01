//! Queue commands read the runnable records and their dependencies under the receipt transaction.
use coop_orchestrator::{CommandEnvelope, ThreadProjection};
use coop_sqlite::SqliteError;
use rusqlite::Transaction;
use serde_json::{Value, json};

#[path = "queue/live.rs"]
mod live;
pub(in crate::event_sink) use live::{
    check_pending_requests, compacted_run, merge_context, merge_live_usage,
};

#[cfg(test)]
#[path = "queue/tests.rs"]
mod tests;

pub(in crate::event_sink) fn project(
    tx: &Transaction<'_>,
    event: &coop_contracts::OrchestrationDomainEvent,
) -> Result<(), SqliteError> {
    let p = &event.payload;
    let tid = &event.base.thread_id;
    let now = &event.base.occurred_at;
    if event.event_type == "provider-thread.updated" {
        let mut payload = std::borrow::Cow::Borrowed(p);
        if p["contextUsage"].is_object() && p.get("postCompactionPending").is_some()
            && let Some(fields) = payload.to_mut().as_object_mut()
        {
            fields.remove("postCompactionPending");
        }
        tx.execute("INSERT INTO orchestration_v2_projection_provider_threads
           (provider_thread_id,thread_id,provider,status,first_run_ordinal,last_run_ordinal,updated_at,payload_json,driver,provider_instance_id)
           VALUES (?1,?2,coalesce(?3,?9),?4,?5,?6,?7,?8,?9,?3)
           ON CONFLICT(provider_thread_id) DO UPDATE SET status=excluded.status,updated_at=excluded.updated_at,
              driver=excluded.driver,last_run_ordinal=excluded.last_run_ordinal,
              payload_json=CASE WHEN driver=excluded.driver
                  AND json_extract(excluded.payload_json,'$.contextUsage') IS NULL
                  AND json_type(excluded.payload_json,'$.postCompactionPending') IS NOT 'true'
                THEN CASE
                  WHEN json_type(payload_json,'$.contextUsage')='object'
                    THEN json_set(excluded.payload_json,'$.contextUsage',json_extract(payload_json,'$.contextUsage'))
                  WHEN json_type(payload_json,'$.postCompactionPending')='true'
                    THEN json_set(excluded.payload_json,'$.postCompactionPending',json('true'))
                  ELSE excluded.payload_json END
                ELSE excluded.payload_json END
           WHERE thread_id=excluded.thread_id AND provider_instance_id IS excluded.provider_instance_id AND ?10",
           (p["id"].as_str(),tid,p["providerInstanceId"].as_str(),p["status"].as_str(),
            p["firstRunOrdinal"].as_i64(),p["lastRunOrdinal"].as_i64(),now,payload.to_string(),p["driver"].as_str(),event.base.driver.is_some()))?;
    } else {
        tx.execute("INSERT INTO orchestration_v2_projection_checkpoint_scopes
            (scope_id,thread_id,run_id,node_id,provider_thread_id,kind,ordinal_within_parent,advances_app_run_count,created_at,payload_json)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",(p["id"].as_str(),tid,p["runId"].as_str(),p["nodeId"].as_str(),
            p["providerThreadId"].as_str(),p["kind"].as_str(),p["ordinalWithinParent"].as_i64(),p["advancesAppRunCount"].as_bool(),now,p.to_string()))?;
    }
    Ok(())
}

fn reject(reason: impl ToString) -> SqliteError {
    SqliteError::WriteRejected {
        reason: reason.to_string(),
    }
}

pub(crate) fn metadata_continuation(
    db: &rusqlite::Connection, tid: &str, run: &str, message: &Value,
) -> Result<bool, SqliteError> {
    if message["createdBy"] != "agent" || message["creationSource"] != "mcp" || !message["senderThreadId"].is_null() {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts c
         JOIN orchestration_events e ON e.command_id=c.command_id AND e.stream_id=c.aggregate_id
         WHERE c.command_type='thread.metadata.update' AND c.aggregate_id=?1 AND c.status='accepted'
           AND e.event_type='run.created' AND json_extract(e.payload_json,'$.id')=?2
           AND json_extract(e.payload_json,'$.userMessageId')=?3)",
        (tid,run,message["id"].as_str()), |row| row.get(0))?)
}

pub(in crate::event_sink) fn apply(
    tx: &Transaction<'_>,
    cmd: &CommandEnvelope,
    state: &mut ThreadProjection,
) -> Result<(), SqliteError> {
    let ty = cmd.command.command_type.as_str();
    let prepared = ty.starts_with("prepared-run.");
    if !prepared
        && !matches!(
            ty,
            "queue.resume" | "queued-run.start" | "queued-message.promote-to-steer"
        )
    {
        return Ok(());
    }
    let tid = &cmd.thread_id;
    if let Some(after) = cmd.command.fields.get("afterCompletedRunId") {
        let current: bool=tx.query_row(
            "SELECT coalesce((SELECT run_id=?2 AND status='completed' FROM orchestration_v2_projection_runs
             WHERE thread_id=?1 AND status NOT IN ('queued','cancelled')
             ORDER BY completed_at DESC,ordinal DESC LIMIT 1),0)",
            (tid,after.as_str()),|r|r.get(0))?;
        if !current {
            return Err(reject("stale provider completion"));
        }
    }
    if ty == "prepared-run.release" {
        let cwd:Option<String>=tx.query_row("SELECT coalesce(json_extract(t.payload_json,'$.worktreePath'),p.workspace_root)
            FROM orchestration_v2_projection_threads t LEFT JOIN projection_projects p ON p.project_id=t.project_id
            AND p.deleted_at IS NULL AND p.archived_at IS NULL WHERE t.thread_id=?1",[tid],|r|r.get(0))?;
        state
            .thread
            .extra
            .insert("preparationCwd".into(), json!(cwd));
    }
    let run_id = cmd
        .command
        .fields
        .get("runId")
        .or_else(|| cmd.command.fields.get("afterCompletedRunId"))
        .and_then(Value::as_str);
    if let Some(reset) = cmd
        .command
        .fields
        .get("failure")
        .and_then(|v| v["resetAt"].as_str())
        && !tx.query_row("SELECT julianday(?1) IS NOT NULL", [reset], |r| {
            r.get::<_, bool>(0)
        })?
    {
        return Err(reject("invalid resetAt"));
    }
    let path:Option<String>=tx.query_row("SELECT json_extract(payload_json,'$.worktreePath') FROM orchestration_v2_projection_threads WHERE thread_id=?1",[tid],|r|r.get(0))?;
    state
        .thread
        .extra
        .insert("worktreePath".into(), json!(path));
    let mut runs=tx.prepare("SELECT run_id,status,payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1
        AND (status IN ('preparing','pending','starting','running','waiting','queued') OR run_id=?2
        OR ordinal=(SELECT MAX(ordinal) FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status NOT IN ('queued','cancelled'))
        OR (status IN ('failed','interrupted') AND json_extract(payload_json,'$.workspacePreparation.type')='worktree')) ORDER BY ordinal")?;
    let mut rows = runs.query((tid, run_id))?;
    while let Some(row) = rows.next()? {
        let run: Value = serde_json::from_str(&row.get::<_, String>(2)?).map_err(reject)?;
        if run["id"] != row.get::<_, String>(0)?
            || run["status"] != row.get::<_, String>(1)?
            || run["threadId"] != *tid
        {
            return Err(reject("inconsistent queue run"));
        }
        state.runs.push(run);
    }
    let load = |sql: &str, out: &mut Vec<Value>| -> Result<(), SqliteError> {
        let mut stmt = tx.prepare(sql)?;
        let mut rows = stmt.query((tid, run_id))?;
        while let Some(row) = rows.next()? {
            let v: Value = serde_json::from_str(&row.get::<_, String>(1)?).map_err(reject)?;
            if v["id"] != row.get::<_, String>(0)? {
                return Err(reject("inconsistent queue record"));
            }
            out.push(v);
        }
        Ok(())
    };
    load(
        "SELECT m.message_id,m.payload_json FROM orchestration_v2_projection_messages m
        JOIN orchestration_v2_projection_runs r ON r.thread_id=m.thread_id AND r.run_id=m.run_id
        WHERE m.thread_id=?1 AND (r.status='queued' OR r.run_id=?2) AND m.role='user'
        AND m.message_id=json_extract(r.payload_json,'$.userMessageId')",
        &mut state.messages,
    )?;
    load("SELECT i.turn_item_id,i.payload_json FROM orchestration_v2_projection_turn_items i
        JOIN orchestration_v2_projection_runs r ON r.thread_id=i.thread_id AND r.run_id=i.run_id
        WHERE i.thread_id=?1 AND ((i.type='user_message' AND (r.status='queued' OR r.run_id=?2))
         OR (i.type='command_execution' AND r.run_id=?2 AND json_extract(i.payload_json,'$.input')='Preparing workspace')
         OR (i.type='error' AND (r.run_id=?2 OR r.ordinal=(SELECT MAX(ordinal) FROM orchestration_v2_projection_runs
            WHERE thread_id=?1 AND status NOT IN ('queued','cancelled'))))) ORDER BY i.ordinal",&mut state.turn_items)?;
    load(
        "SELECT a.attempt_id,a.payload_json FROM orchestration_v2_projection_run_attempts a
        JOIN orchestration_v2_projection_runs r ON r.thread_id=a.thread_id AND r.run_id=a.run_id
        WHERE a.thread_id=?1 AND (r.status='queued' OR r.run_id=?2)
        AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')",
        &mut state.run_attempts,
    )?;
    load(
        "SELECT n.node_id,n.payload_json FROM orchestration_v2_projection_nodes n
        JOIN orchestration_v2_projection_runs r ON r.thread_id=n.thread_id AND r.run_id=n.run_id
        WHERE n.thread_id=?1 AND (r.status='queued' OR r.run_id=?2)
        AND n.node_id=json_extract(r.payload_json,'$.rootNodeId')",
        &mut state.nodes,
    )?;
    if prepared {
        load("SELECT p.provider_thread_id,p.payload_json FROM orchestration_v2_projection_provider_threads p
            JOIN orchestration_v2_projection_runs r ON r.thread_id=p.thread_id AND r.provider_thread_id=p.provider_thread_id
            WHERE p.thread_id=?1 AND r.run_id=?2",&mut state.provider_threads)?;
    }
    if ty == "prepared-run.fail" {
        let last: Option<i64> = tx.query_row(
            "SELECT MAX(ordinal) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",
            [tid],
            |r| r.get(0),
        )?;
        if let Some(ordinal) = last {
            state.turn_items.push(json!({"ordinal":ordinal}));
        }
    }
    Ok(())
}
