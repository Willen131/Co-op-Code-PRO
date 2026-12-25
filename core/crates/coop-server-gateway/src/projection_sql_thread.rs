//! @layer L3
//! @purpose Full 16-table SQLite hydration for OrchestrationV2 ThreadProjection, visibleTurnItems & fork ancestor splicing
//! @invariants Single read-only transaction per request; cycle-guarded fork splicing; zero unwrap/expect/todo; <= 600 LOC
//! @public-surface load_thread_projection, load_turn_item

use std::collections::{HashMap, HashSet};

use coop_orchestrator::{WireProjector, cap_checkpoint_files};
use coop_sqlite::SqliteKernel;
use rusqlite::{Connection, OptionalExtension, Params};
use serde_json::{Value, json};

use crate::GatewayError;
use crate::projection_sql_shell::{decode_full_app_thread, read_application_sequence_conn};
use crate::ws_rpc_shell_codec::ThreadRow;

const MAX_FORK_ANCESTOR_DEPTH: usize = 8;

pub(crate) struct RawThreadTables {
    pub thread: Value,
    pub runs: Vec<Value>,
    pub attempts: Vec<Value>,
    pub nodes: Vec<Value>,
    pub subagents: Vec<Value>,
    pub provider_sessions: Vec<Value>,
    pub provider_threads: Vec<Value>,
    pub provider_turns: Vec<Value>,
    pub runtime_requests: Vec<Value>,
    pub messages: Vec<Value>,
    pub plans: Vec<Value>,
    pub turn_items: Vec<Value>,
    pub checkpoint_scopes: Vec<Value>,
    pub checkpoints: Vec<Value>,
    pub context_handoffs: Vec<Value>,
    pub context_transfers: Vec<Value>,
}

/// Loads a full OrchestrationV2 ThreadProjection for `thread_id` in a single read-only transaction.
/// Returns `GatewayError::NotFound` if the thread is missing or soft-deleted.
pub fn load_thread_projection(
    sqlite: &SqliteKernel,
    thread_id: &str,
    min_sequence: u64,
) -> Result<(u64, Value), GatewayError> {
    let tid = thread_id.to_owned();
    let result = sqlite
        .read(|conn| {
            let seq = read_application_sequence_conn(conn).max(min_sequence);
            let mut visited = HashSet::new();
            let proj = load_thread_projection_conn(conn, &tid, &mut visited, 0)?;
            Ok((seq, proj))
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })?;
    match result {
        (seq, Some(proj)) => Ok((seq, proj)),
        (_, None) => Err(GatewayError::NotFound {
            reason: format!("thread `{thread_id}` not found"),
        }),
    }
}

/// Loads a single turn item by `(thread_id, item_id)` from `orchestration_v2_projection_turn_items`.
pub fn load_turn_item(
    sqlite: &SqliteKernel,
    thread_id: &str,
    item_id: &str,
) -> Result<Value, GatewayError> {
    let tid = thread_id.to_owned();
    let iid = item_id.to_owned();
    let item = sqlite
        .read(|conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM orchestration_v2_projection_threads \
                     WHERE thread_id = ?1 AND deleted_at IS NULL LIMIT 1",
                    [&tid],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Ok(None);
            }
            let raw: Option<String> = conn
                .query_row(
                    "SELECT payload_json FROM orchestration_v2_projection_turn_items \
                     WHERE thread_id = ?1 AND turn_item_id = ?2 LIMIT 1",
                    (&tid, &iid),
                    |r| r.get(0),
                )
                .optional()?;
            Ok(Some(
                raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .map(|v| WireProjector::project_turn_item_for_detail(&v)),
            ))
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })?;
    match item {
        Some(val) => Ok(json!({ "item": val })),
        None => Err(GatewayError::NotFound {
            reason: format!("thread `{thread_id}` not found"),
        }),
    }
}

fn query_json_params<P: Params>(conn: &Connection, sql: &str, params: P) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        if let Ok(val) = serde_json::from_slice::<Value>(r.get_ref(0)?.as_bytes()?) {
            out.push(val);
        }
    }
    Ok(out)
}

fn query_json_rows(conn: &Connection, sql: &str, thread_id: &str) -> rusqlite::Result<Vec<Value>> {
    query_json_params(conn, sql, [thread_id])
}

fn window_id_json(items: &[Value], field: &str) -> String {
    let ids: HashSet<&str> = items.iter().filter_map(|r| r["item"][field].as_str()).collect();
    serde_json::to_string(&ids).unwrap_or_else(|_| String::from("[]"))
}

pub(crate) fn load_raw_thread_tables(
    conn: &Connection,
    thread_id: &str,
    window: Option<&[Value]>,
) -> rusqlite::Result<Option<RawThreadTables>> {
    let thread_row = {
        let mut stmt = conn.prepare(
            "SELECT thread_id, project_id, title, default_provider, runtime_mode, \
             interaction_mode, active_provider_thread_id, created_at, updated_at, \
             archived_at, deleted_at, payload_json, provider_instance_id \
             FROM orchestration_v2_projection_threads \
             WHERE thread_id = ?1 AND deleted_at IS NULL LIMIT 1",
        )?;
        let mut rows = stmt.query([thread_id])?;
        if let Some(r) = rows.next()? {
            Some(ThreadRow {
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
            })
        } else {
            None
        }
    };
    let Some(row) = thread_row else {
        return Ok(None);
    };
    let thread = decode_full_app_thread(&row);
    let (runs, attempts, nodes, provider_turns, messages, turn_items, checkpoints) = if let Some(items) = window {
        let win_runs = window_id_json(items, "runId");
        let runs = query_json_params(conn,
            "SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 \
             AND (run_id IN (SELECT value FROM json_each(?2)) OR status IN ('queued','preparing','starting','running','waiting') \
             OR ordinal=(SELECT MAX(ordinal) FROM orchestration_v2_projection_runs WHERE thread_id=?1)) ORDER BY ordinal ASC, run_id ASC",
            (thread_id, &win_runs))?;
        let loaded_runs = serde_json::to_string(&runs.iter().filter_map(|r| r["id"].as_str()).collect::<HashSet<_>>()).unwrap_or_else(|_| String::from("[]"));
        let attempts = query_json_params(conn,
            "SELECT payload_json FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 \
             AND run_id IN (SELECT value FROM json_each(?2)) ORDER BY run_id ASC, attempt_ordinal ASC, attempt_id ASC",
            (thread_id, &loaded_runs))?;
        let loaded_attempts = serde_json::to_string(&attempts.iter().filter_map(|a| a["id"].as_str()).collect::<HashSet<_>>()).unwrap_or_else(|_| String::from("[]"));
        let nodes = query_json_params(conn,
            "SELECT payload_json FROM orchestration_v2_projection_nodes WHERE thread_id=?1 \
             AND (completed_at IS NULL OR node_id IN (SELECT value FROM json_each(?2)) OR run_id IN (SELECT value FROM json_each(?3))) \
             ORDER BY COALESCE(started_at,''), node_id",
            (thread_id, window_id_json(items, "nodeId"), &loaded_runs))?;
        let provider_turns = query_json_params(conn,
            "SELECT payload_json FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1 \
             AND (status IN ('idle','pending','starting','running','waiting') OR provider_turn_id IN (SELECT value FROM json_each(?2)) \
             OR run_attempt_id IN (SELECT value FROM json_each(?3))) ORDER BY provider_thread_id ASC, ordinal ASC, provider_turn_id ASC",
            (thread_id, window_id_json(items, "providerTurnId"), &loaded_attempts))?;
        let messages = query_json_params(conn,
            "SELECT payload_json FROM ( \
               SELECT payload_json, created_at, message_id FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND streaming=1 \
               UNION \
               SELECT payload_json, created_at, message_id FROM orchestration_v2_projection_messages \
               WHERE thread_id=?1 AND message_id IN (SELECT value FROM json_each(?2)) \
             ) ORDER BY created_at, message_id",
            (thread_id, window_id_json(items, "messageId")))?;
        let turn_items = items.iter().filter(|r| r["visibility"] == "local").map(|r| r["item"].clone()).collect();
        let checkpoints = query_json_params(conn,
            "SELECT payload_json FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1 \
             AND (checkpoint_id IN (SELECT value FROM json_each(?2)) OR run_id IN (SELECT value FROM json_each(?3))) \
             ORDER BY scope_id ASC, ordinal_within_scope ASC, checkpoint_id ASC",
            (thread_id, window_id_json(items, "checkpointId"), &loaded_runs))?;
        (runs, attempts, nodes, provider_turns, messages, turn_items, checkpoints)
    } else {
        (
            query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal ASC, run_id ASC", thread_id)?,
            query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 ORDER BY run_id ASC, attempt_ordinal ASC, attempt_id ASC", thread_id)?,
            query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_nodes WHERE thread_id=?1 ORDER BY COALESCE(started_at,'') ASC, node_id ASC", thread_id)?,
            query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1 ORDER BY provider_thread_id ASC, ordinal ASC, provider_turn_id ASC", thread_id)?,
            query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_messages WHERE thread_id=?1 ORDER BY created_at ASC, message_id ASC", thread_id)?,
            query_json_rows(conn, "SELECT ti.payload_json FROM orchestration_v2_projection_turn_items ti LEFT JOIN orchestration_v2_turn_item_positions p ON p.thread_id=ti.thread_id AND p.turn_item_id=ti.turn_item_id WHERE ti.thread_id=?1 ORDER BY COALESCE(p.ordinal, ti.ordinal) ASC, ti.ordinal ASC, ti.turn_item_id ASC", thread_id)?,
            query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1 ORDER BY scope_id ASC, ordinal_within_scope ASC, checkpoint_id ASC", thread_id)?,
        )
    };
    let subagents = query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_subagents WHERE thread_id=?1 ORDER BY COALESCE(started_at,'') ASC, subagent_id ASC", thread_id)?;
    let provider_sessions = query_json_rows(conn, "SELECT s.payload_json FROM orchestration_v2_projection_provider_sessions s WHERE s.thread_id=?1 OR s.provider_session_id IN (SELECT provider_session_id FROM orchestration_v2_projection_provider_session_bindings WHERE thread_id=?1) ORDER BY s.updated_at ASC, s.provider_session_id ASC", thread_id)?;
    let provider_threads = query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 ORDER BY COALESCE(first_run_ordinal,0) ASC, provider_thread_id ASC", thread_id)?;
    let runtime_requests = query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 ORDER BY created_at ASC, runtime_request_id ASC", thread_id)?;
    let plans = query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_plans WHERE thread_id=?1 ORDER BY plan_id ASC", thread_id)?;
    let checkpoint_scopes = query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id=?1 ORDER BY ordinal_within_parent ASC, scope_id ASC", thread_id)?;
    let context_handoffs = query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1 ORDER BY rowid ASC", thread_id)?;
    let context_transfers = query_json_rows(conn, "SELECT payload_json FROM orchestration_v2_projection_context_transfers WHERE source_thread_id=?1 OR target_thread_id=?1 ORDER BY rowid ASC", thread_id)?;
    Ok(Some(RawThreadTables {
        thread,
        runs,
        attempts,
        nodes,
        subagents,
        provider_sessions,
        provider_threads,
        provider_turns,
        runtime_requests,
        messages,
        plans,
        turn_items,
        checkpoint_scopes,
        checkpoints,
        context_handoffs,
        context_transfers,
    }))
}

fn is_turn_item_visible(
    item: &Value,
    run_statuses: &HashMap<&str, &str>,
    superseded_roots: &HashMap<&str, HashSet<&str>>,
    interrupt_request_runs: &HashSet<&str>,
) -> bool {
    let run_id = item.get("runId").and_then(Value::as_str);
    let status = run_id.and_then(|id| run_statuses.get(id).copied());
    if status == Some("rolled_back") {
        return false;
    }
    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
    if matches!(status, Some("queued" | "cancelled"))
        && item_type == "user_message"
        && item.get("inputIntent").and_then(Value::as_str) == Some("queued_turn")
    {
        return false;
    }
    if item_type == "run_interrupt_result"
        && let (Some(rid), Some(nid)) = (run_id, item.get("nodeId").and_then(Value::as_str))
        && superseded_roots.get(rid).is_some_and(|set| set.contains(nid))
        && !interrupt_request_runs.contains(rid)
    {
        return false;
    }
    true
}

fn build_local_visible_items(
    runs: &[Value],
    attempts: &[Value],
    turn_items: &[Value],
) -> Vec<Value> {
    let mut run_statuses: HashMap<&str, &str> = HashMap::new();
    for run in runs {
        if let (Some(id), Some(st)) = (
            run.get("id").and_then(Value::as_str),
            run.get("status").and_then(Value::as_str),
        ) {
            run_statuses.insert(id, st);
        }
    }
    let mut superseded_roots: HashMap<&str, HashSet<&str>> = HashMap::new();
    for attempt in attempts {
        if attempt.get("status").and_then(Value::as_str) == Some("superseded")
            && let (Some(rid), Some(root)) = (
                attempt.get("runId").and_then(Value::as_str),
                attempt.get("rootNodeId").and_then(Value::as_str),
            )
        {
            superseded_roots.entry(rid).or_default().insert(root);
        }
    }
    let mut interrupt_request_runs: HashSet<&str> = HashSet::new();
    if !superseded_roots.is_empty() {
        for item in turn_items {
            if item.get("type").and_then(Value::as_str) == Some("run_interrupt_request")
                && let Some(rid) = item.get("runId").and_then(Value::as_str)
            {
                interrupt_request_runs.insert(rid);
            }
        }
    }
    turn_items
        .iter()
        .filter(|item| {
            is_turn_item_visible(item, &run_statuses, &superseded_roots, &interrupt_request_runs)
        })
        .enumerate()
        .map(|(position, item)| {
            let source_thread_id = item
                .get("threadId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let source_item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
            json!({
                "position": position,
                "visibility": "local",
                "sourceThreadId": source_thread_id,
                "sourceItemId": source_item_id,
                "item": item,
            })
        })
        .collect()
}

fn inherited_run_fork(thread: &Value) -> Option<(String, String)> {
    if thread.pointer("/lineage/sideChat").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let fork = thread.get("forkedFrom")?;
    if fork.get("type").and_then(Value::as_str) != Some("run") {
        return None;
    }
    let src_tid = fork.get("threadId").and_then(Value::as_str)?.to_owned();
    let src_rid = fork.get("runId").and_then(Value::as_str)?.to_owned();
    Some((src_tid, src_rid))
}

fn make_fork_marker_turn_item(thread: &Value, source_thread_id: &str, source_run_id: &str) -> Value {
    let tid = thread.get("id").and_then(Value::as_str).unwrap_or("");
    let created_at = thread
        .get("createdAt")
        .and_then(Value::as_str)
        .unwrap_or("2026-01-01T00:00:00Z");
    json!({
        "id": format!("turn-item:fork:{tid}"),
        "threadId": tid,
        "runId": null,
        "nodeId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 0,
        "status": "completed",
        "title": "Forked from conversation",
        "startedAt": null,
        "completedAt": created_at,
        "updatedAt": created_at,
        "type": "fork",
        "source": {
            "type": "run",
            "threadId": source_thread_id,
            "runId": source_run_id,
        },
        "targetThreadId": tid,
    })
}

fn visible_items_through_run(
    source_proj: &Value,
    source_run_id: &str,
    fork_created_at: &str,
) -> Vec<Value> {
    let runs = source_proj
        .get("runs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let Some(source_ordinal) = runs.iter().find_map(|r| {
        (r.get("id").and_then(Value::as_str) == Some(source_run_id))
            .then(|| r.get("ordinal").and_then(Value::as_i64))
            .flatten()
    }) else {
        return Vec::new();
    };
    let mut allowed_runs: HashMap<&str, i64> = HashMap::new();
    for r in runs {
        let Some(rid) = r.get("id").and_then(Value::as_str) else { continue };
        let Some(ord) = r.get("ordinal").and_then(Value::as_i64) else { continue };
        let rolled_back_before = r.get("status").and_then(Value::as_str) == Some("rolled_back")
            && r.get("completedAt")
                .and_then(Value::as_str)
                .is_some_and(|at| at < fork_created_at);
        if !rolled_back_before && ord <= source_ordinal {
            allowed_runs.insert(rid, ord);
        }
    }
    let is_v1_import =
        source_proj.pointer("/thread/historyOrigin").and_then(Value::as_str) == Some("v1_import");
    let mut inherited = Vec::new();
    if let Some(vis) = source_proj.get("visibleTurnItems").and_then(Value::as_array) {
        for row in vis {
            let visibility = row.get("visibility").and_then(Value::as_str).unwrap_or("");
            if visibility != "local" {
                let mut cloned = row.clone();
                if let Some(obj) = cloned.as_object_mut() {
                    obj.insert(String::from("visibility"), Value::String(String::from("inherited")));
                }
                inherited.push(cloned);
            } else {
                let item_run_id = row.pointer("/item/runId").and_then(Value::as_str);
                let include = match item_run_id {
                    None => is_v1_import,
                    Some(rid) => allowed_runs.contains_key(rid),
                };
                if include {
                    let mut cloned = row.clone();
                    if let Some(obj) = cloned.as_object_mut() {
                        obj.insert(
                            String::from("visibility"),
                            Value::String(String::from("inherited")),
                        );
                    }
                    inherited.push(cloned);
                }
            }
        }
    }
    inherited
}

fn load_thread_projection_conn(
    conn: &Connection,
    thread_id: &str,
    visited: &mut HashSet<String>,
    depth: usize,
) -> rusqlite::Result<Option<Value>> {
    if !visited.insert(thread_id.to_owned()) {
        return Ok(None);
    }
    let Some(raw) = load_raw_thread_tables(conn, thread_id, None)? else {
        return Ok(None);
    };
    let local_visible = build_local_visible_items(&raw.runs, &raw.attempts, &raw.turn_items);
    let visible_turn_items = if depth < MAX_FORK_ANCESTOR_DEPTH
        && let Some((src_tid, src_rid)) = inherited_run_fork(&raw.thread)
        && let Some(source_proj) = load_thread_projection_conn(conn, &src_tid, visited, depth + 1)?
    {
        let fork_created_at = raw
            .thread
            .get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or("9999-12-31T23:59:59Z");
        let mut combined = visible_items_through_run(&source_proj, &src_rid, fork_created_at);
        let marker = make_fork_marker_turn_item(&raw.thread, &src_tid, &src_rid);
        let marker_id = marker.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        combined.push(json!({
            "position": 0,
            "visibility": "synthetic",
            "sourceThreadId": src_tid,
            "sourceItemId": marker_id,
            "item": marker,
        }));
        combined.extend(local_visible);
        for (idx, row) in combined.iter_mut().enumerate() {
            if let Some(obj) = row.as_object_mut() {
                obj.insert(String::from("position"), json!(idx));
            }
        }
        combined
    } else {
        local_visible
    };
    assemble_projection(conn, thread_id, raw, visible_turn_items, depth)
}

pub(crate) fn project_projection_for_wire(projection: &mut Value) {
    if let Some(items) = projection.get_mut("turnItems").and_then(Value::as_array_mut) {
        for item in items.iter_mut() {
            *item = WireProjector::project_turn_item_for_wire(item);
        }
    }
    if let Some(cps) = projection.get_mut("checkpoints").and_then(Value::as_array_mut) {
        for cp in cps.iter_mut() {
            *cp = cap_checkpoint_files(cp);
        }
    }
    if let Some(handoffs) = projection.get_mut("contextHandoffs").and_then(Value::as_array_mut) {
        for handoff in handoffs.iter_mut() {
            *handoff = WireProjector::project_context_handoff_for_wire(handoff);
        }
    }
    if let Some(rows) = projection.get_mut("visibleTurnItems").and_then(Value::as_array_mut) {
        for row in rows.iter_mut() {
            if let Some(item) = row.get("item") {
                row["item"] = WireProjector::project_turn_item_for_wire(item);
            }
        }
    }
}

pub(crate) fn assemble_projection(conn: &Connection, thread_id: &str, raw: RawThreadTables, visible_turn_items: Vec<Value>, depth: usize) -> rusqlite::Result<Option<Value>> {
    let updated_at = raw
        .thread
        .get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or("2026-01-01T00:00:00Z")
        .to_owned();
    let mut projection = json!({
        "thread": raw.thread,
        "runs": raw.runs,
        "attempts": raw.attempts,
        "nodes": raw.nodes,
        "subagents": raw.subagents,
        "providerSessions": raw.provider_sessions,
        "providerThreads": raw.provider_threads,
        "providerTurns": raw.provider_turns,
        "runtimeRequests": raw.runtime_requests,
        "messages": raw.messages,
        "plans": raw.plans,
        "turnItems": raw.turn_items,
        "checkpointScopes": raw.checkpoint_scopes,
        "checkpoints": raw.checkpoints,
        "contextHandoffs": raw.context_handoffs,
        "contextTransfers": raw.context_transfers,
        "visibleTurnItems": visible_turn_items,
        "updatedAt": updated_at,
    });
    for session in projection["providerSessions"].as_array_mut().into_iter().flatten() {
        if let Some(sessions)=session.pointer_mut("/capabilities/sessions").and_then(Value::as_object_mut) {
            sessions.insert("supportsProviderSwitchingViaHandoff".into(),json!(true));
        }
    }
    if depth == 0 {
        projection["telemetry"] = thread_telemetry(conn, thread_id)?;
    }
    Ok(Some(projection))
}

fn thread_telemetry(conn: &Connection, id: &str) -> rusqlite::Result<Value> {
    conn.prepare_cached(include_str!("thread_telemetry.sql"))?.query_row([id], |row| {
        let count = |key: &str| row.get::<_, i64>(key).map(|n| n.max(0));
        let mut telemetry = json!({
            "turnCount": count("turn_count")?,
            "stepCount": count("step_count")?,
            "totalInputTokens": count("total_input_tokens")?,
            "totalCachedInputTokens": count("total_cached_input_tokens")?,
            "totalOutputTokens": count("total_output_tokens")?,
            "totalOutputDurationMs": count("total_output_duration_ms")?,
            "timedOutputTokens": count("timed_output_tokens")?,
            "compactionCount": count("compaction_count")?,
            "subagentInputTokens": count("subagent_input_tokens")?,
            "subagentCachedInputTokens": count("subagent_cached_input_tokens")?,
            "subagentOutputTokens": count("subagent_output_tokens")?,
            "subagentCount": count("subagent_count")?,
        });
        if let Some(raw) = row.get::<_, Option<String>>("latest_compaction")?
            && let Ok(value) = serde_json::from_str::<Value>(&raw)
        {
            telemetry["latestCompaction"] = value;
        }
        Ok(telemetry)
    })
}
