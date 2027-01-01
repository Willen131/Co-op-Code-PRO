//! Task status needs one child run and its prior visible reply, never its transcript.
use super::*;
use rusqlite::{Connection, Row};

fn payload(row: &Row<'_>) -> rusqlite::Result<Value> {
    serde_json::from_slice(row.get_ref(0)?.as_bytes()?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

// Keep the latest two matches (to distinguish a unique run), the preceding
// terminal match, and one newer unrelated pending run. Rollbacks have no reply.
fn relevant_runs(db: &Connection, tid: &str, id: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare_cached(
        "SELECT payload_json FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND (json_extract(payload_json,'$.delegatedTaskId')=?2
            OR (status NOT IN ('completed','failed','cancelled','interrupted','rolled_back')
                AND (status<>'queued' OR json_extract(payload_json,'$.queueHeld') IS NOT 1)))
         ORDER BY ordinal DESC",
    )?;
    let mut result = Vec::new();
    let mut matches = 0;
    let mut has_terminal = false;
    for row in stmt.query_map((tid, id), payload)? {
        let run = row?;
        if run["delegatedTaskId"] != id {
            if result.is_empty() {
                result.push(run);
            }
            continue;
        }
        let done = terminal(&run["status"]);
        if matches < 2 || done {
            result.push(run);
        }
        matches += 1;
        has_terminal |= done;
        if matches >= 2 && has_terminal {
            break;
        }
    }
    result.reverse();
    Ok(result)
}

fn snapshot(
    db: &Connection,
    tid: &str,
    task: &Value,
) -> rusqlite::Result<(Value, Option<progress::Progress>)> {
    let id = task["id"].as_str().ok_or(rusqlite::Error::InvalidQuery)?;
    let thread = db.query_row(
        "SELECT json_set(c.payload_json,'$.id',c.thread_id)
         FROM orchestration_v2_projection_threads c
         JOIN orchestration_v2_projection_subagents s ON s.child_thread_id=c.thread_id
         JOIN orchestration_v2_projection_threads p ON p.thread_id=s.thread_id AND p.project_id=c.project_id
         WHERE c.thread_id=?1 AND s.subagent_id=?2 AND s.thread_id=?3 AND s.origin='app_owned'
           AND c.deleted_at IS NULL AND p.deleted_at IS NULL",
        (tid, id, task["threadId"].as_str()), payload,
    )?;
    let runs = relevant_runs(db, tid, id)?;
    let mut matching = runs.iter().rev().filter(|r| r["delegatedTaskId"] == id);
    let run = matching
        .clone()
        .next()
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let run_id = run["id"].as_str().ok_or(rusqlite::Error::InvalidQuery)?;
    let mut messages = Vec::new();
    if let Some(previous) = matching.find(|r| terminal(&r["status"]))
        && let Some(reply) = db
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_messages
             WHERE thread_id=?1 AND run_id=?2 AND role='assistant' AND streaming=0
             ORDER BY created_at DESC,message_id DESC LIMIT 1",
                (tid, previous["id"].as_str()),
                payload,
            )
            .optional()?
    {
        messages.push(reply);
    }
    let mut subagents = Vec::new();
    if let Some(nested) = db.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_subagents
         WHERE thread_id=?1 AND origin='app_owned' AND status IN ('running','pending','waiting') LIMIT 1",
        [tid], payload,
    ).optional()? {
        subagents.push(nested);
    }
    let mut nodes = Vec::new();
    let mut requests = Vec::new();
    let mut stmt = db.prepare_cached(
        "SELECT q.payload_json,n.node_id FROM orchestration_v2_projection_runtime_requests q
         JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
         WHERE q.thread_id=?1 AND n.run_id=?2 AND q.status='pending'
         ORDER BY q.created_at,q.runtime_request_id",
    )?;
    let mut rows = stmt.query((tid, run_id))?;
    while let Some(row) = rows.next()? {
        nodes.push(json!({"threadId":tid,"runId":run_id,"id":row.get::<_,String>(1)?}));
        requests.push(payload(row)?);
    }
    let progress = if terminal(&run["status"]) || run["status"] == "rolled_back" {
        None
    } else {
        Some(progress::read(db, tid, run_id)?)
    };
    Ok((
        json!({
            "thread":thread, "runs":runs, "subagents":subagents, "messages":messages,
            "nodes":nodes, "runtimeRequests":requests
        }),
        progress,
    ))
}

pub(super) fn read(shell: &ShellStore, task: &Value, parent_review: bool) -> ResultValue {
    let tid = required(task, "childThreadId")?;
    // Release the pinned SQL snapshot before taking the output hub mutex.
    let (child, progress) = shell
        .sqlite()
        .read(|db| Ok(snapshot(db, tid, task)?))
        .map_err(|_| denied())?;
    let mut result = status(task, &child, parent_review)?;
    if let Some(progress) = progress {
        let progress = progress.merge(shell.event_sink().command_output_hub(), tid);
        if progress["activeToolCalls"] != 0 || progress["completedToolCalls"] != 0 {
            let advice = if progress["waitingReason"] == "build_lock" {
                "The child is waiting for a build lock. Wait for the lock to clear. Do not cancel the task just because it is quiet."
            } else {
                "Recent tool activity is progress. Do not cancel a task solely because no file has changed."
            };
            result["next"] = json!(format!("{} {advice}", required(&result, "next")?));
        }
        result["progress"] = progress;
    }
    Ok(result)
}
