//! Full SQLite hydration for OrchestrationV2 ShellSnapshot, ArchivedShellSnapshot, projects & batch-enriched threads
//! Single read-only transaction per snapshot; zero N+1 queries

use std::collections::HashSet;

use coop_sqlite::SqliteKernel;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Map, Value, json};

use crate::GatewayError;
use crate::auth::unix_now_secs;
use crate::auth_schema::format_unix_secs_rfc3339;
use crate::projection_sql_enrich::{
    PENDING_REQUESTS, build_enriched_shell_thread, load_enrichment_batch,
};
use crate::ws_rpc_shell_codec::{ProjectRow, ThreadRow, project_row_to_json};

pub const SHELL_SCHEMA_VERSION: u64 = 2;

/// Computes the global OrchestrationV2 application sequence from `orchestration_events`
/// maxed with `orchestration_v2_projection_metadata` (`event-log-deleted-through`) and
/// legacy `orchestration_v2_events` fallback.
pub fn read_application_sequence_conn(conn: &Connection) -> u64 {
    application_watermarks(conn)
        .map(|(high, _)| high)
        .unwrap_or(0)
}

pub(crate) fn application_watermarks(conn: &Connection) -> rusqlite::Result<(u64, u64)> {
    conn.query_row(
        "SELECT MAX(
            COALESCE((SELECT MAX(sequence) FROM orchestration_events
                INDEXED BY idx_orchestration_events_application_high_water
                WHERE aggregate_kind = 'project'
                    OR (application_event_version = 2 AND aggregate_kind = 'thread')), 0),
            COALESCE((SELECT MAX(sequence) FROM orchestration_v2_events), 0),
            COALESCE((SELECT MAX(last_sequence) FROM orchestration_v2_projection_metadata), 0)
        ), COALESCE((SELECT last_sequence FROM orchestration_v2_projection_metadata
                    WHERE projection_name='event-log-deleted-through'), 0)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

pub fn read_application_sequence(sqlite: &SqliteKernel) -> Result<u64, GatewayError> {
    sqlite
        .read(|conn| Ok(read_application_sequence_conn(conn)))
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })
}

pub(crate) fn query_non_deleted_projects(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    query_shell_projects(conn, None)
}

pub(crate) fn query_shell_projects(
    conn: &Connection,
    ids: Option<&[String]>,
) -> rusqlite::Result<Vec<Value>> {
    if ids.is_some_and(<[String]>::is_empty) {
        return Ok(Vec::new());
    }
    let filter = ids
        .map(|keys| format!("AND project_id IN ({})", vec!["?"; keys.len()].join(",")))
        .unwrap_or_default();
    let mut stmt = conn.prepare(&format!(
        "SELECT project_id, title, workspace_root, scripts_json, created_at, updated_at, \
         default_model_selection_json, default_thread_env_mode, favicon_path, auto_pull, \
         project_icon_json, pinned_at, archived_at, has_custom_title \
         FROM projection_projects \
         WHERE deleted_at IS NULL {filter} \
         ORDER BY created_at ASC, project_id ASC",
    ))?;
    let mut rows = stmt.query(params_from_iter(ids.unwrap_or_default()))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(project_row_to_json(ProjectRow {
            id: r.get(0)?,
            title: r.get(1)?,
            workspace_root: r.get(2)?,
            scripts_json: r.get(3)?,
            created_at: r.get(4)?,
            updated_at: r.get(5)?,
            default_model_json: r.get(6)?,
            default_thread_env_mode: r.get(7)?,
            favicon_path: r.get(8)?,
            auto_pull: r.get(9)?,
            project_icon_json: r.get(10)?,
            pinned_at: r.get(11)?,
            archived_at: r.get(12)?,
            has_custom_title: r.get(13)?,
        }));
    }
    Ok(out)
}

pub(crate) fn decode_full_app_thread(row: &ThreadRow) -> Value {
    Value::Object(decode_full_app_thread_map(row))
}

pub(crate) fn decode_full_app_thread_map(row: &ThreadRow) -> Map<String, Value> {
    let mut map = serde_json::from_str::<Map<String, Value>>(&row.payload_json).unwrap_or_default();
    let provider_id = row
        .provider_instance_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            map.get("providerInstanceId")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| {
            if row.default_provider.trim().is_empty() {
                "codex"
            } else {
                row.default_provider.as_str()
            }
        })
        .to_owned();
    map.entry(String::from("createdBy"))
        .or_insert_with(|| Value::String(String::from("user")));
    map.entry(String::from("creationSource"))
        .or_insert_with(|| Value::String(String::from("web")));
    map.insert(String::from("id"), Value::String(row.thread_id.clone()));
    map.insert(
        String::from("projectId"),
        Value::String(row.project_id.clone()),
    );
    let title = if row.title.trim().is_empty() {
        "New thread"
    } else {
        row.title.as_str()
    };
    map.insert(String::from("title"), Value::String(title.to_owned()));
    map.insert(
        String::from("providerInstanceId"),
        Value::String(provider_id.clone()),
    );
    map.entry(String::from("modelSelection"))
        .or_insert_with(|| {
            json!({
                "instanceId": provider_id,
                "model": crate::workspace_roots::default_model_for_provider(&provider_id),
                "options": []
            })
        });
    let runtime_mode = if row.runtime_mode.trim().is_empty() {
        "full-access"
    } else {
        row.runtime_mode.as_str()
    };
    map.insert(
        String::from("runtimeMode"),
        Value::String(runtime_mode.to_owned()),
    );
    let interaction_mode = if row.interaction_mode.trim().is_empty() {
        "default"
    } else {
        row.interaction_mode.as_str()
    };
    map.insert(
        String::from("interactionMode"),
        Value::String(interaction_mode.to_owned()),
    );
    map.entry(String::from("branch")).or_insert(Value::Null);
    map.entry(String::from("worktreePath"))
        .or_insert(Value::Null);
    map.insert(
        String::from("activeProviderThreadId"),
        row.active_provider_thread_id
            .as_ref()
            .map(|s| Value::String(s.clone()))
            .unwrap_or(Value::Null),
    );
    map.entry(String::from("lineage")).or_insert_with(|| {
        json!({ "parentThreadId": null, "relationshipToParent": null, "rootThreadId": row.thread_id })
    });
    map.entry(String::from("forkedFrom")).or_insert(Value::Null);
    map.insert(
        String::from("createdAt"),
        Value::String(row.created_at.clone()),
    );
    map.insert(
        String::from("updatedAt"),
        Value::String(row.updated_at.clone()),
    );
    map.insert(
        String::from("archivedAt"),
        row.archived_at
            .as_ref()
            .map(|s| Value::String(s.clone()))
            .unwrap_or(Value::Null),
    );
    map.entry(String::from("settledOverride"))
        .or_insert(Value::Null);
    map.entry(String::from("settledAt")).or_insert(Value::Null);
    map.entry(String::from("lastVisitedAt"))
        .or_insert(Value::Null);
    map.insert(
        String::from("deletedAt"),
        row.deleted_at
            .as_ref()
            .map(|s| Value::String(s.clone()))
            .unwrap_or(Value::Null),
    );
    map
}

fn query_thread_rows(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<ThreadRow>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(ThreadRow {
            thread_id: r.get(0)?,
            project_id: r.get(1)?,
            title: r.get(2)?,
            default_provider: r.get(3)?,
            runtime_mode: r.get(4)?,
            interaction_mode: r.get(5)?,
            active_provider_thread_id: r.get(6)?,
            created_at: r.get(7)?,
            updated_at: r.get(8)?,
            archived_at: r.get(9)?,
            deleted_at: r.get(10)?,
            payload_json: r.get(11)?,
            provider_instance_id: r.get(12)?,
        });
    }
    Ok(out)
}

fn enrich_thread_rows(conn: &Connection, rows: &[ThreadRow]) -> rusqlite::Result<Vec<Value>> {
    let ids: HashSet<String> = rows.iter().map(|r| r.thread_id.clone()).collect();
    let batch = load_enrichment_batch(conn, &ids)?;
    Ok(rows
        .iter()
        .map(|row| build_enriched_shell_thread(decode_full_app_thread_map(row), &batch))
        .collect())
}

pub(crate) fn build_shell_threads_for_ids(
    conn: &Connection,
    thread_ids: &[String],
) -> rusqlite::Result<Vec<Value>> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; thread_ids.len()].join(",");
    let sql = format!(
        "SELECT thread_id, project_id, title, default_provider, runtime_mode, \
         interaction_mode, active_provider_thread_id, created_at, updated_at, \
         archived_at, deleted_at, payload_json, provider_instance_id \
         FROM orchestration_v2_projection_threads \
         WHERE deleted_at IS NULL AND thread_id IN ({placeholders}) \
         ORDER BY updated_at DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut iter = stmt.query(params_from_iter(thread_ids.iter()))?;
    let mut rows = Vec::new();
    while let Some(r) = iter.next()? {
        rows.push(ThreadRow {
            thread_id: r.get(0)?,
            project_id: r.get(1)?,
            title: r.get(2)?,
            default_provider: r.get(3)?,
            runtime_mode: r.get(4)?,
            interaction_mode: r.get(5)?,
            active_provider_thread_id: r.get(6)?,
            created_at: r.get(7)?,
            updated_at: r.get(8)?,
            archived_at: r.get(9)?,
            deleted_at: r.get(10)?,
            payload_json: r.get(11)?,
            provider_instance_id: r.get(12)?,
        });
    }
    enrich_thread_rows(conn, &rows)
}

pub fn load_shell_snapshot(
    sqlite: &SqliteKernel,
    min_sequence: u64,
) -> Result<Value, GatewayError> {
    load_client_shell(sqlite, min_sequence, false)
}

pub(crate) fn load_client_shell(
    sqlite: &SqliteKernel,
    min_sequence: u64,
    omit_idle: bool,
) -> Result<Value, GatewayError> {
    load_client_shell_filtered(sqlite, min_sequence, omit_idle, false)
}

pub(crate) fn load_client_shell_filtered(
    sqlite: &SqliteKernel,
    min_sequence: u64,
    omit_idle: bool,
    omit_older_settled: bool,
) -> Result<Value, GatewayError> {
    sqlite
        .read(|conn| {
            let seq = application_watermarks(conn)?.0.max(min_sequence);
            let projects = query_non_deleted_projects(conn)?;
            // Family-aware clients fetch dormant children by root when a thread is opened.
            let idle_filter = if omit_idle {
                format!("AND (CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.lineage.relationshipToParent') END IS NOT 'subagent'
                OR thread_id IN (SELECT thread_id FROM orchestration_v2_projection_runs
                    WHERE status IN ('queued','preparing','starting','running','waiting')
                    UNION ALL SELECT thread_id FROM orchestration_v2_projection_runs
                    WHERE CASE WHEN json_valid(payload_json) THEN
                        json_extract(payload_json,'$.delegatedCompletion.disposition') IS 'open'
                        AND json_extract(payload_json,'$.delegatedCompletion.delivery') IS NOT NULL
                    ELSE 0 END)
                OR thread_id IN (SELECT q.thread_id {PENDING_REQUESTS}))")
            } else {
                String::new()
            };
            let older_before = omit_older_settled
                .then(|| format_unix_secs_rfc3339(unix_now_secs().saturating_sub(7 * 86_400)));
            let (rows, older_settled) = if let Some(before) = older_before {
                let mut count_stmt = conn.prepare(
                    "SELECT project_id, COUNT(*) FROM orchestration_v2_projection_threads \
                     WHERE deleted_at IS NULL AND archived_at IS NULL AND json_valid(payload_json) \
                       AND json_extract(payload_json,'$.lineage.relationshipToParent') IS NOT 'subagent' \
                       AND json_extract(payload_json,'$.lineage.sideChat') IS NOT 1 \
                       AND json_extract(payload_json,'$.settledOverride') = 'settled' \
                       AND json_extract(payload_json,'$.settledAt') IS NOT NULL \
                       AND json_extract(payload_json,'$.settledAt') < ?1 \
                     GROUP BY project_id",
                )?;
                let mut counts = Vec::new();
                let mut count_rows = count_stmt.query([&before])?;
                while let Some(r) = count_rows.next()? {
                    counts.push(json!({
                        "projectId": r.get::<_, String>(0)?,
                        "count": r.get::<_, u64>(1)?,
                    }));
                }
                let sql = format!(
                    "SELECT thread_id, project_id, title, default_provider, runtime_mode, \
                     interaction_mode, active_provider_thread_id, created_at, updated_at, \
                     archived_at, deleted_at, payload_json, provider_instance_id \
                     FROM orchestration_v2_projection_threads \
                     WHERE deleted_at IS NULL AND archived_at IS NULL {idle_filter} \
                       AND NOT (json_valid(payload_json) \
                         AND json_extract(payload_json,'$.lineage.relationshipToParent') IS NOT 'subagent' \
                         AND json_extract(payload_json,'$.lineage.sideChat') IS NOT 1 \
                         AND json_extract(payload_json,'$.settledOverride') = 'settled' \
                         AND json_extract(payload_json,'$.settledAt') IS NOT NULL \
                         AND json_extract(payload_json,'$.settledAt') < ?1) \
                     ORDER BY updated_at DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mut iter = stmt.query([&before])?;
                let mut rows = Vec::new();
                while let Some(r) = iter.next()? {
                    rows.push(ThreadRow {
                        thread_id: r.get(0)?,
                        project_id: r.get(1)?,
                        title: r.get(2)?,
                        default_provider: r.get(3)?,
                        runtime_mode: r.get(4)?,
                        interaction_mode: r.get(5)?,
                        active_provider_thread_id: r.get(6)?,
                        created_at: r.get(7)?,
                        updated_at: r.get(8)?,
                        archived_at: r.get(9)?,
                        deleted_at: r.get(10)?,
                        payload_json: r.get(11)?,
                        provider_instance_id: r.get(12)?,
                    });
                }
                (
                    rows,
                    Some(json!({ "before": before, "asOfSequence": seq, "counts": counts })),
                )
            } else {
                let rows = query_thread_rows(
                    conn,
                    &format!("SELECT thread_id, project_id, title, default_provider, runtime_mode, \
                     interaction_mode, active_provider_thread_id, created_at, updated_at, \
                     archived_at, deleted_at, payload_json, provider_instance_id \
                     FROM orchestration_v2_projection_threads \
                     WHERE deleted_at IS NULL AND archived_at IS NULL {idle_filter} \
                     ORDER BY updated_at DESC"),
                )?;
                (rows, None)
            };
            let threads = enrich_thread_rows(conn, &rows)?;
            let mut snapshot = json!({
                "schemaVersion": SHELL_SCHEMA_VERSION,
                "eventLogId": coop_sqlite::event_log_id(conn)?,
                "snapshotSequence": seq,
                "projects": projects,
                "threads": threads,
                "archivedThreads": [],
            });
            if let (Some(older), Some(obj)) = (older_settled, snapshot.as_object_mut()) {
                obj.insert(String::from("olderSettled"), older);
            }
            Ok(snapshot)
        })
        .map_err(|err| GatewayError::Internal { reason: err.to_string() })
}

pub fn load_archived_shell_snapshot(
    sqlite: &SqliteKernel,
    min_sequence: u64,
) -> Result<Value, GatewayError> {
    sqlite
        .read(|conn| {
            let seq = application_watermarks(conn)?.0.max(min_sequence);
            let projects = query_non_deleted_projects(conn)?;
            let rows = query_thread_rows(
                conn,
                "SELECT thread_id, project_id, title, default_provider, runtime_mode, \
                 interaction_mode, active_provider_thread_id, created_at, updated_at, \
                 archived_at, deleted_at, payload_json, provider_instance_id \
                 FROM orchestration_v2_projection_threads \
                 WHERE deleted_at IS NULL AND archived_at IS NOT NULL \
                 ORDER BY updated_at DESC",
            )?;
            let threads = enrich_thread_rows(conn, &rows)?;
            Ok(json!({
                "schemaVersion": SHELL_SCHEMA_VERSION,
                "eventLogId": coop_sqlite::event_log_id(conn)?,
                "snapshotSequence": seq,
                "projects": projects,
                "threads": threads,
            }))
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })
}

pub fn load_projects_snapshot(sqlite: &SqliteKernel) -> Result<Value, GatewayError> {
    sqlite
        .read(|conn| {
            let projects: Vec<Value> = query_non_deleted_projects(conn)?
                .into_iter()
                .map(|mut p| {
                    if let Some(obj) = p.as_object_mut() {
                        obj.insert(String::from("deletedAt"), Value::Null);
                    }
                    p
                })
                .collect();
            let updated_at = projects
                .iter()
                .filter_map(|p| p.get("updatedAt").and_then(Value::as_str))
                .max()
                .map(str::to_owned)
                .unwrap_or_else(|| format_unix_secs_rfc3339(unix_now_secs()));
            Ok(json!({ "projects": projects, "updatedAt": updated_at }))
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })
}

pub fn load_thread_titles(sqlite: &SqliteKernel, ids: &[String]) -> Result<Value, GatewayError> {
    if ids.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT thread_id, title FROM orchestration_v2_projection_threads \
         WHERE deleted_at IS NULL AND thread_id IN ({placeholders})"
    );
    sqlite
        .read(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(ids.iter()))?;
            let mut map = Map::new();
            while let Some(r) = rows.next()? {
                map.insert(
                    r.get::<_, String>(0)?,
                    Value::String(r.get::<_, String>(1)?),
                );
            }
            Ok(Value::Object(map))
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })
}

pub fn load_thread_link_metadata(
    sqlite: &SqliteKernel,
    ids: &[String],
) -> Result<Value, GatewayError> {
    if ids.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT thread_id, title, project_id FROM orchestration_v2_projection_threads \
         WHERE deleted_at IS NULL AND thread_id IN ({placeholders})"
    );
    sqlite
        .read(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(ids.iter()))?;
            let mut map = Map::new();
            while let Some(r) = rows.next()? {
                let tid: String = r.get(0)?;
                let title: String = r.get(1)?;
                let pid: String = r.get(2)?;
                map.insert(tid, json!({ "title": title, "projectId": pid }));
            }
            Ok(Value::Object(map))
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })
}
