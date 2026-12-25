//! @layer L3
//! @purpose Read ordered, searchable timeline payloads and their thread revision.
//! @invariants A fork sees the runs it inherited even after a later rollback.
//! @public-surface load

use super::{Entry, Input, Result, Scan, render, unavailable};
use crate::GatewayError;
use coop_sqlite::SqliteKernel;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use tokio_util::sync::CancellationToken;

const REVISION: &str = "
    WITH RECURSIVE sources(id) AS (
      VALUES (?1)
      UNION
      SELECT json_extract(t.payload_json,'$.forkedFrom.threadId')
        FROM orchestration_v2_projection_threads t JOIN sources s ON t.thread_id=s.id
        WHERE json_extract(t.payload_json,'$.forkedFrom.type')='run'
    )
    SELECT COALESCE(MAX(sequence),0) FROM orchestration_events
    INDEXED BY idx_orch_events_stream_sequence
    WHERE aggregate_kind='thread' AND application_event_version=2
      AND stream_id IN (SELECT id FROM sources)";

const ITEMS: &str = "
    SELECT i.turn_item_id,i.type,i.run_id,i.payload_json
    FROM orchestration_v2_projection_turn_items i
    LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=i.thread_id AND r.run_id=i.run_id
    WHERE i.thread_id=?1
      AND i.type IN ('user_message','assistant_message','proposed_plan','user_input_request')
      AND (CASE WHEN ?2 IS NULL THEN r.status IS NOT 'rolled_back'
           WHEN i.run_id IS NULL THEN ?3
           ELSE r.ordinal<=?2 AND (r.status!='rolled_back' OR r.completed_at IS NULL
                                   OR julianday(r.completed_at)>=julianday(?4)) END)
      AND NOT (i.type='user_message' AND json_extract(i.payload_json,'$.inputIntent') IS 'queued_turn'
           AND (r.status IS 'queued' OR r.status IS 'cancelled' OR
                (r.status IS 'rolled_back' AND EXISTS (
                   SELECT 1 FROM orchestration_v2_projection_run_attempts a
                   WHERE a.run_id=i.run_id AND a.status='cancelled'))))
    ORDER BY i.ordinal,i.turn_item_id";

fn corrupt() -> GatewayError {
    unavailable("Invalid thread search projection")
}

fn db_error(_: rusqlite::Error) -> GatewayError {
    unavailable("Could not read thread search projection")
}

struct Source {
    id: String,
    through: Option<i64>,
    imported: bool,
    fork_time: Option<String>,
}

fn sources(conn: &Connection, thread: &str) -> Result<Vec<Source>> {
    let mut sources = Vec::new();
    let mut current = thread.to_owned();
    let mut boundary: Option<(String, String)> = None;
    let mut seen = HashSet::new();
    while seen.insert(current.clone()) {
        let (created,payload,pending): (String,String,bool) = conn.query_row(
            "SELECT t.created_at,t.payload_json,
                    EXISTS (SELECT 1 FROM orchestration_v2_legacy_imports l
                            WHERE l.thread_id=t.thread_id AND l.transcript_imported_at IS NULL)
             FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
             WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND p.deleted_at IS NULL",
            [&current],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))
        ).optional().map_err(db_error)?.ok_or_else(||GatewayError::NotFound{reason:"Thread not found".into()})?;
        if pending {
            return Err(unavailable(
                "Legacy transcript must be hydrated before search",
            ));
        }
        let t: Value = serde_json::from_str(&payload).map_err(|_| corrupt())?;
        let (through, fork_time) = if let Some((run, at)) = boundary.take() {
            let ordinal = conn.query_row(
                "SELECT ordinal FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
                (&current,run),|r|r.get(0)
            ).optional().map_err(db_error)?;
            if ordinal.is_none() {
                break;
            }
            (ordinal, Some(at))
        } else {
            (None, None)
        };
        sources.push(Source {
            id: current,
            through,
            imported: t["historyOrigin"] == "v1_import",
            fork_time,
        });
        let fork = &t["forkedFrom"];
        if fork["type"] != "run" || t["lineage"]["sideChat"] == true {
            break;
        }
        current = fork["threadId"].as_str().ok_or_else(corrupt)?.to_owned();
        boundary = Some((
            fork["runId"].as_str().ok_or_else(corrupt)?.to_owned(),
            created,
        ));
    }
    sources.reverse();
    Ok(sources)
}

struct Message {
    id: String,
    run: Option<String>,
    kind: String,
    text: String,
}

fn html_tool(name: &str) -> bool {
    matches!(name, "execute" | "html_render")
        || name
            .strip_prefix("mcp__")
            .and_then(|n| n.strip_suffix("__html_render"))
            .is_some_and(|server| {
                matches!(
                    server,
                    "coop-code"
                        | "coop_code"
                        | "coopcode"
                        | "coop-code-direct"
                        | "coop_code_direct"
                )
            })
}

fn embedded(conn: &Connection, thread: &str, run: &str) -> Result<bool> {
    let mut tools = conn
        .prepare_cached(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
         WHERE thread_id=?1 AND run_id=?2 AND type='dynamic_tool'
         AND (instr(payload_json,'htmlRender') OR instr(payload_json,'coopMcpApp'))",
        )
        .map_err(db_error)?;
    let mut rows = tools.query((thread, run)).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let item: Value = serde_json::from_str(&row.get::<_, String>(0).map_err(db_error)?)
            .map_err(|_| corrupt())?;
        let name = item["toolName"].as_str().unwrap_or_default();
        let output = &item["output"];
        if !output.is_object()
            || output.get("structuredContent").is_some()
            || output.get("content").is_some()
            || output["output"].is_string()
        {
            return Err(unavailable(
                "Unsupported embedded tool output for thread search",
            ));
        }
        let html = &output["htmlRender"];
        if item["status"] == "completed"
            && output["isError"] != true
            && output["is_error"] != true
            && output["error"].is_null()
            && output["_tag"] != "OrchestratorMcpFailure"
            && html["attachmentId"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 256)
            && html["title"].is_string()
            && html["height"].is_number()
        {
            if html_tool(name) {
                return Ok(true);
            }
            if name.ends_with("html_render") {
                return Err(unavailable("Unsupported HTML tool alias in thread search"));
            }
        }
        let app = &output["coopMcpApp"];
        if ["attachmentId", "server", "tool"].iter().all(|key| {
            app[*key]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 256)
        }) && app["resourceUri"]
            .as_str()
            .is_some_and(|s| s.starts_with("ui://") && s.encode_utf16().count() <= 4096)
            && let (Some(server), Some(tool)) = (app["server"].as_str(), app["tool"].as_str())
        {
            if name == format!("{server}.{tool}") || name == format!("mcp__{server}__{tool}") {
                return Ok(true);
            }
            if name.starts_with("mcp__") {
                return Err(unavailable("Unsupported MCP app alias in thread search"));
            }
        }
    }
    Ok(false)
}

fn read(
    conn: &Connection,
    input: &Input,
    cancel: &CancellationToken,
) -> Result<(u64, Vec<Message>)> {
    let mut messages = Vec::new();
    let mut folded = HashMap::new();
    let mut query = conn.prepare_cached(ITEMS).map_err(db_error)?;
    for source in sources(conn, &input.thread)? {
        let mut rows = query
            .query((
                &source.id,
                source.through,
                source.imported,
                &source.fork_time,
            ))
            .map_err(db_error)?;
        while let Some(row) = rows.next().map_err(db_error)? {
            if cancel.is_cancelled() {
                return Err(unavailable("Thread search cancelled"));
            }
            let id: String = row.get(0).map_err(db_error)?;
            let kind: String = row.get(1).map_err(db_error)?;
            let run: Option<String> = row.get(2).map_err(db_error)?;
            let mut item: Value = serde_json::from_str(&row.get::<_, String>(3).map_err(db_error)?)
                .map_err(|_| corrupt())?;
            if item["id"] != id
                || item["type"] != kind
                || item.get("runId").is_none()
                || item["runId"].as_str() != run.as_deref()
                || (!item["runId"].is_null() && run.is_none())
            {
                return Err(corrupt());
            }
            if kind == "user_input_request" {
                if let Some(request) = item["questionAnswer"]["requestId"].as_str() {
                    folded.insert(format!("async-answer:{request}"), run);
                }
                continue;
            }
            let plan = kind == "proposed_plan";
            let id = if plan {
                id
            } else {
                super::id(&item["messageId"])
                    .map_err(|_| corrupt())?
                    .to_owned()
            };
            let Value::String(mut text) = item[if plan { "markdown" } else { "text" }].take()
            else {
                return Err(corrupt());
            };
            if kind == "assistant_message"
                && text.is_empty()
                && !item["streaming"].as_bool().ok_or_else(corrupt)?
                && !run
                    .as_deref()
                    .map(|r| embedded(conn, &source.id, r))
                    .transpose()?
                    .unwrap_or(false)
            {
                text = "(empty response)".into();
            }
            messages.push(Message {
                id,
                run,
                kind,
                text,
            });
        }
    }
    messages.retain(|m| m.kind != "user_message" || folded.get(&m.id) != Some(&m.run));
    let sequence = conn
        .query_row(REVISION, [&input.thread], |r| r.get(0))
        .map_err(db_error)?;
    Ok((sequence, messages))
}

pub(super) fn load(
    sqlite: &SqliteKernel,
    input: Input,
    cancel: &CancellationToken,
) -> Result<Scan> {
    let (sequence, messages) = sqlite
        .read(|conn| Ok(read(conn, &input, cancel)))
        .map_err(|_| unavailable("Thread search reader unavailable"))??;
    let mut entries = Vec::with_capacity(messages.len());
    for m in messages {
        if cancel.is_cancelled() {
            return Err(unavailable("Thread search cancelled"));
        }
        let segments = render::segments(&m.kind, &m.text, &input.skills)?;
        entries.push(Entry {
            id: m.id,
            run: m.run,
            segments,
            count: None,
        });
    }
    Ok(Scan {
        sequence,
        entries,
        input,
    })
}
