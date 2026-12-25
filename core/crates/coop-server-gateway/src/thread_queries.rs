//! @layer L3
//! @purpose Read on-demand thread groups, settled pages and native child work from projections.
//! @invariants Read rows, enrichment and the application sequence in a single SQLite snapshot.
//! @public-surface dispatch

use std::collections::HashMap;

use coop_sqlite::SqliteKernel;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::GatewayError;
use crate::projection_sql_shell::build_shell_threads_for_ids;
use crate::ws_rpc_shell_codec::required_str;

#[cfg(test)]
mod tests;

pub fn dispatch(
    method: &str,
    payload: &Value,
    sqlite: &SqliteKernel,
) -> Result<Value, GatewayError> {
    match method {
        "orchestration.getThreadFamily" => {
            let id = required_str(payload, "threadId")?;
            let archived = payload
                .get("includeArchived")
                .map(|v| {
                    v.as_bool()
                        .ok_or_else(|| bad_request("includeArchived must be a boolean"))
                })
                .transpose()?
                .unwrap_or(false);
            read(sqlite, |conn| {
                let mut stmt = conn.prepare(
                    "SELECT thread_id FROM orchestration_v2_projection_threads
                     WHERE deleted_at IS NULL AND (?2 OR archived_at IS NULL)
                       AND CASE WHEN json_valid(payload_json)
                         THEN json_extract(payload_json, '$.lineage.rootThreadId') END = COALESCE(
                           (SELECT json_extract(payload_json, '$.lineage.rootThreadId')
                            FROM orchestration_v2_projection_threads WHERE thread_id = ?1),
                           (SELECT thread_id FROM orchestration_v2_deleted_thread_ids WHERE thread_id = ?1))
                     ORDER BY updated_at, thread_id")?;
                let ids = stmt
                    .query_map(params![id, archived], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                shell_rows(conn, &ids)
            })
        }
        "orchestration.getWorktreeThreadIds" => {
            let path = required_str(payload, "worktreePath")?;
            read(sqlite, |conn| {
                let mut stmt = conn.prepare(
                    "SELECT thread_id FROM orchestration_v2_projection_threads
                     WHERE deleted_at IS NULL AND archived_at IS NULL
                       AND CASE WHEN json_valid(payload_json)
                         THEN json_extract(payload_json, '$.worktreePath') END = ?1
                     ORDER BY updated_at, thread_id",
                )?;
                let ids = stmt
                    .query_map([path], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(json!({"threadIds":ids}))
            })
        }
        "orchestration.getOlderSettledThreads" => older_settled(payload, sqlite),
        "orchestration.getNativeChildWork" => {
            native_child_work(&required_str(payload, "threadId")?, sqlite)
        }
        _ => Err(GatewayError::UnknownMethod {
            method: method.into(),
        }),
    }
}

fn bad_request(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}

fn read<T>(
    sqlite: &SqliteKernel,
    query: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send,
) -> Result<T, GatewayError> {
    sqlite
        .read(|conn| Ok(query(conn)?))
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })
}

fn shell_rows(conn: &Connection, ids: &[String]) -> rusqlite::Result<Value> {
    // Unrelated projection checkpoints can be ahead of the application event stream.
    let sequence: u64 = conn.query_row(
        "SELECT MAX(COALESCE((SELECT MAX(sequence) FROM orchestration_events
            INDEXED BY idx_orchestration_events_application_high_water
            WHERE aggregate_kind = 'project' OR (application_event_version = 2 AND aggregate_kind = 'thread')), 0),
            COALESCE((SELECT last_sequence FROM orchestration_v2_projection_metadata
            WHERE projection_name = 'event-log-deleted-through'), 0))", [], |r| r.get(0))?;
    let mut threads = Vec::with_capacity(ids.len());
    // The shared hydrator orders by updated_at DESC and binds one SQL parameter per id.
    for chunk in ids.chunks(500) {
        let order: HashMap<_, _> = chunk
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        let mut rows = build_shell_threads_for_ids(conn, chunk)?;
        rows.sort_unstable_by_key(|row| row["id"].as_str().and_then(|id| order.get(id)).copied());
        threads.extend(rows);
    }
    Ok(json!({"snapshotSequence":sequence,"threads":threads}))
}

const OLDER: &str = "
    WITH older AS (
        SELECT thread_id, project_id, json_extract(payload_json, '$.settledAt') AS settled_at
        FROM orchestration_v2_projection_threads
        WHERE deleted_at IS NULL AND archived_at IS NULL
          AND json_extract(payload_json, '$.lineage.relationshipToParent') IS NOT 'subagent'
          AND json_extract(payload_json, '$.lineage.sideChat') IS NOT 1
          AND json_extract(payload_json, '$.settledOverride') = 'settled'
          AND (?3 IS NULL OR project_id IN (SELECT value FROM json_each(?3)))
    ), page AS (
        SELECT * FROM older
        WHERE settled_at < ?1 OR (settled_at = ?1 AND thread_id > ?2)
    )";

fn older_settled(payload: &Value, sqlite: &SqliteKernel) -> Result<Value, GatewayError> {
    let before = &payload["before"];
    let settled_at = before["settledAt"]
        .as_str()
        .ok_or_else(|| bad_request("before.settledAt must be a string"))?;
    let cursor = before
        .get("threadId")
        .map(|_| required_str(before, "threadId"))
        .transpose()?;
    let limit = payload["limit"]
        .as_u64()
        .filter(|&n| n <= 50)
        .ok_or_else(|| bad_request("limit must be an integer between 0 and 50"))?;
    let projects = if let Some(value) = payload.get("projectIds") {
        let ids = value
            .as_array()
            .ok_or_else(|| bad_request("projectIds must be an array"))?
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| bad_request("projectIds must contain non-blank ids"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Some(json!(ids).to_string())
    } else {
        None
    };
    read(sqlite, |conn| {
        let mut ids = Vec::new();
        let mut counts = Vec::new();
        if limit == 0 {
            let mut stmt = conn.prepare(&format!(
                "{OLDER} SELECT project_id, COUNT(*) FROM page GROUP BY project_id"
            ))?;
            let mut rows = stmt.query(params![settled_at, cursor, projects])?;
            while let Some(row) = rows.next()? {
                counts.push(
                    json!({"projectId":row.get::<_,String>(0)?,"count":row.get::<_,u64>(1)?}),
                );
            }
        } else {
            let mut stmt = conn.prepare(&format!(
                "{OLDER} SELECT thread_id FROM page ORDER BY settled_at DESC, thread_id LIMIT ?4"
            ))?;
            ids = stmt
                .query_map(params![settled_at, cursor, projects, limit], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
        let mut page = shell_rows(conn, &ids)?;
        page["counts"] = Value::Array(counts);
        Ok(page)
    })
}

fn native_child_work(id: &str, sqlite: &SqliteKernel) -> Result<Value, GatewayError> {
    let state = read(sqlite, |conn| {
        conn.query_row(
            "WITH child AS (
                SELECT thread_id, json_extract(payload_json, '$.forkedFrom.nodeId') AS node_id,
                  CASE WHEN json_extract(payload_json, '$.lineage.relationshipToParent') = 'subagent'
                        AND json_extract(payload_json, '$.creationSource') = 'provider'
                        AND json_extract(payload_json, '$.forkedFrom.type') = 'node'
                       THEN json_extract(payload_json, '$.lineage.parentThreadId') END AS parent_id
                FROM orchestration_v2_projection_threads WHERE thread_id = ?1
             )
             SELECT child.parent_id IS NOT NULL AND parent.thread_id IS NULL,
                    COALESCE(json_extract(a.payload_json, '$.nativeThreadId'),
                             json_extract(pt.payload_json, '$.nativeThreadRef.nativeId'), '') <> ''
             FROM child
             LEFT JOIN orchestration_v2_projection_threads parent ON parent.thread_id = child.parent_id
             LEFT JOIN orchestration_v2_projection_subagents s
               ON s.thread_id = parent.thread_id AND s.subagent_id = child.node_id
              AND s.child_thread_id = child.thread_id AND s.origin = 'provider_native'
              AND COALESCE(s.driver, json_extract(s.payload_json, '$.driver')) = 'antigravity'
              AND json_extract(s.payload_json, '$.nativeTaskRef.nativeId') <> ''
             LEFT JOIN orchestration_v2_projection_runs r
               ON r.thread_id = parent.thread_id AND r.run_id = s.run_id
             LEFT JOIN orchestration_v2_projection_provider_threads pt
               ON pt.provider_thread_id = r.provider_thread_id
              AND (pt.thread_id = parent.thread_id OR EXISTS (
                     SELECT 1 FROM orchestration_v2_projection_nodes n
                     WHERE n.node_id = pt.owner_node_id AND n.thread_id = parent.thread_id
                   ) OR EXISTS (
                     SELECT 1 FROM orchestration_v2_projection_subagents owner
                     WHERE owner.provider_thread_id = pt.provider_thread_id AND owner.thread_id = parent.thread_id
                   ))
              AND COALESCE(pt.provider_instance_id, json_extract(pt.payload_json, '$.providerInstanceId'), pt.provider)
                = COALESCE(s.provider_instance_id, json_extract(s.payload_json, '$.providerInstanceId'), s.provider)
             LEFT JOIN orchestration_v2_projection_run_attempts a
               ON pt.provider_thread_id IS NOT NULL AND a.thread_id = parent.thread_id
              AND a.attempt_id = json_extract(r.payload_json, '$.activeAttemptId')",
            [id], |r| Ok((r.get::<_,bool>(0)?,r.get::<_,bool>(1)?))
        ).optional()
    })?;
    match state {
        None | Some((true,_)) => Err(GatewayError::NotFound { reason: "Thread or its native parent was not found".into() }),
        Some((false,true)) => Err(GatewayError::ServiceUnavailable {
            reason: "Antigravity child work requires provider session files outside the SQLite projection".into()
        }),
        Some((false,false)) => Ok(json!({"children":[]})),
    }
}
