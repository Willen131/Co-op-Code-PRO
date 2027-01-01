//! Projects SQLite snapshots and published events for cross-language Effect Schema decoding.
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{ProjectedTurnItem, ThreadProjection, WireProjector, cap_checkpoint_files};
use coop_server_runtime::SequencedEvent;
use coop_sqlite::SqliteKernel;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio::sync::broadcast;

use super::TestResult;

fn query_json_col(db: &rusqlite::Connection, sql: &str, tid: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query([tid])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let raw: String = r.get(0)?;
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            out.push(val);
        }
    }
    Ok(out)
}

struct ThreadRowFields {
    project_id: String,
    title: String,
    default_provider: String,
    runtime_mode: String,
    interaction_mode: String,
    active_pt: Option<String>,
    created_at: String,
    updated_at: String,
    archived_at: Option<String>,
    deleted_at: Option<String>,
    payload_json: String,
    provider_instance_id: Option<String>,
}

fn decode_thread_json(db: &rusqlite::Connection, tid: &str) -> rusqlite::Result<Value> {
    let row = db.query_row(
        "SELECT project_id, title, default_provider, runtime_mode, interaction_mode, \
         active_provider_thread_id, created_at, updated_at, archived_at, deleted_at, \
         payload_json, provider_instance_id \
         FROM orchestration_v2_projection_threads WHERE thread_id=?1",
        [tid],
        |r| {
            Ok(ThreadRowFields {
                project_id: r.get(0)?,
                title: r.get(1)?,
                default_provider: r.get(2)?,
                runtime_mode: r.get(3)?,
                interaction_mode: r.get(4)?,
                active_pt: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
                archived_at: r.get(8)?,
                deleted_at: r.get(9)?,
                payload_json: r.get(10)?,
                provider_instance_id: r.get(11)?,
            })
        },
    )?;
    let ThreadRowFields {
        project_id,
        title,
        default_provider,
        runtime_mode,
        interaction_mode,
        active_pt,
        created_at,
        updated_at,
        archived_at,
        deleted_at,
        payload_json,
        provider_instance_id,
    } = row;
    let mut map = serde_json::from_str::<Map<String, Value>>(&payload_json).unwrap_or_default();
    let inst = provider_instance_id
        .filter(|s| !s.trim().is_empty())
        .or_else(|| map.get("providerInstanceId").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| if default_provider.trim().is_empty() { "codex".into() } else { default_provider });
    map.entry(String::from("createdBy")).or_insert_with(|| json!("user"));
    map.entry(String::from("creationSource")).or_insert_with(|| json!("web"));
    map.insert(String::from("id"), json!(tid));
    map.insert(String::from("projectId"), json!(project_id));
    map.insert(String::from("title"), json!(if title.trim().is_empty() { "New thread" } else { &title }));
    map.insert(String::from("providerInstanceId"), json!(&inst));
    map.entry(String::from("modelSelection")).or_insert_with(|| json!({"instanceId": &inst, "model": "gpt-5.4", "options": []}));
    map.insert(String::from("runtimeMode"), json!(runtime_mode));
    map.insert(String::from("interactionMode"), json!(interaction_mode));
    map.entry(String::from("branch")).or_insert(Value::Null);
    map.entry(String::from("worktreePath")).or_insert(Value::Null);
    map.insert(String::from("activeProviderThreadId"), active_pt.map_or(Value::Null, Value::String));
    map.entry(String::from("lineage")).or_insert_with(|| json!({"parentThreadId": null, "relationshipToParent": null, "rootThreadId": tid}));
    map.entry(String::from("forkedFrom")).or_insert(Value::Null);
    map.insert(String::from("createdAt"), json!(created_at));
    map.insert(String::from("updatedAt"), json!(updated_at));
    map.insert(String::from("archivedAt"), archived_at.map_or(Value::Null, Value::String));
    map.entry(String::from("settledOverride")).or_insert(Value::Null);
    map.entry(String::from("settledAt")).or_insert(Value::Null);
    map.entry(String::from("lastVisitedAt")).or_insert(Value::Null);
    map.insert(String::from("deletedAt"), deleted_at.map_or(Value::Null, Value::String));
    Ok(Value::Object(map))
}

pub fn hydrate_wire_snapshot(kernel: &SqliteKernel, tid: &str) -> TestResult<Value> {
    let tid_owned = tid.to_owned();
    let (thread, proj) = kernel.read(|db| {
        let thread = decode_thread_json(db, &tid_owned)?;
        let mut p = ThreadProjection::empty(&tid_owned);
        p.exists = true;
        p.updated_at = thread["updatedAt"].as_str().unwrap_or("2026-06-01T00:00:00.000Z").into();
        p.runs = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal ASC, run_id ASC", &tid_owned)?;
        p.run_attempts = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 ORDER BY run_id ASC, attempt_ordinal ASC", &tid_owned)?;
        p.nodes = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_nodes WHERE thread_id=?1 ORDER BY node_id ASC", &tid_owned)?;
        p.subagents = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_subagents WHERE thread_id=?1 ORDER BY subagent_id ASC", &tid_owned)?;
        p.provider_sessions = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_provider_sessions WHERE thread_id=?1 ORDER BY provider_session_id ASC", &tid_owned)?;
        p.provider_threads = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 ORDER BY provider_thread_id ASC", &tid_owned)?;
        p.provider_turns = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1 ORDER BY provider_thread_id ASC, ordinal ASC", &tid_owned)?;
        p.runtime_requests = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 ORDER BY runtime_request_id ASC", &tid_owned)?;
        p.messages = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_messages WHERE thread_id=?1 ORDER BY created_at ASC, message_id ASC", &tid_owned)?;
        p.plans = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_plans WHERE thread_id=?1 ORDER BY plan_id ASC", &tid_owned)?;
        p.turn_items = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 ORDER BY ordinal ASC, turn_item_id ASC", &tid_owned)?;
        p.checkpoint_scopes = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id=?1 ORDER BY ordinal_within_parent ASC, scope_id ASC", &tid_owned)?;
        p.checkpoints = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1 ORDER BY checkpoint_id ASC", &tid_owned)?;
        p.context_handoffs = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1 ORDER BY rowid ASC", &tid_owned)?;
        p.context_transfers = query_json_col(db, "SELECT payload_json FROM orchestration_v2_projection_context_transfers WHERE source_thread_id=?1 OR target_thread_id=?1 ORDER BY rowid ASC", &tid_owned)?;
        p.visible_turn_items = p.turn_items.iter().enumerate().map(|(position, item)| ProjectedTurnItem {
            position,
            visibility: "local".into(),
            source_thread_id: tid_owned.clone(),
            source_item_id: item["id"].as_str().unwrap_or_default().into(),
            item: item.clone(),
        }).collect();
        Ok((thread, p))
    })?;
    Ok(projection_to_wire_json(thread, &WireProjector::project_for_wire(&proj)))
}

pub fn projection_to_wire_json(thread: Value, wire: &ThreadProjection) -> Value {
    json!({
        "thread": thread,
        "runs": wire.runs,
        "attempts": wire.run_attempts,
        "nodes": wire.nodes,
        "subagents": wire.subagents,
        "providerSessions": wire.provider_sessions,
        "providerThreads": wire.provider_threads,
        "providerTurns": wire.provider_turns,
        "runtimeRequests": wire.runtime_requests,
        "messages": wire.messages,
        "plans": wire.plans,
        "turnItems": wire.turn_items,
        "checkpointScopes": wire.checkpoint_scopes,
        "checkpoints": wire.checkpoints,
        "contextHandoffs": wire.context_handoffs,
        "contextTransfers": wire.context_transfers,
        "visibleTurnItems": wire.visible_turn_items,
        "updatedAt": wire.updated_at,
    })
}

pub fn project_live_event_for_wire(event: &OrchestrationDomainEvent) -> OrchestrationDomainEvent {
    let mut projected = event.clone();
    match projected.event_type.as_str() {
        "turn-item.updated" => {
            projected.payload = WireProjector::project_turn_item_for_wire(&projected.payload);
        }
        "checkpoint.captured" => {
            projected.payload = cap_checkpoint_files(&projected.payload);
        }
        "context-handoff.created" | "context-handoff.updated" => {
            projected.payload = WireProjector::project_context_handoff_for_wire(&projected.payload);
        }
        "context-transfer.created" | "context-transfer.updated" => {
            projected.payload = WireProjector::project_context_transfer_for_wire(&projected.payload);
        }
        _ => {}
    }
    projected
}

pub fn load_all_live_events(
    kernel: &SqliteKernel,
    mut published: broadcast::Receiver<Arc<SequencedEvent>>,
) -> TestResult<Vec<Value>> {
    // SQLite stores metadata patches; the sink publishes the complete thread
    // as it was at that sequence. Verify the stream covers every committed row.
    let committed = kernel.read(|db| {
        let mut stmt = db.prepare(
            "SELECT sequence FROM orchestration_events \
             WHERE aggregate_kind='thread' ORDER BY sequence ASC",
        )?;
        Ok(stmt.query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut out = Vec::with_capacity(committed.len());
    let mut received = Vec::with_capacity(committed.len());
    loop {
        let row = match published.try_recv() {
            Ok(row) => row,
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(err) => return Err(err.into()),
        };
        if row.aggregate_kind == "thread" {
            received.push(row.sequence.as_i64());
            out.push(serde_json::to_value(project_live_event_for_wire(&row.event))?);
        }
    }
    assert_eq!(received, committed);
    Ok(out)
}

/// Simulates poisoned legacy 3.86 GB DB rows passed through both snapshot and live `WireProjector` paths.
pub fn build_poisoned_legacy_golden() -> TestResult<(Value, Vec<Value>, Value)> {
    let now = "2026-05-01T12:00:00.000Z";
    let tid = "t-legacy-386gb";
    let thread = json!({
        "id": tid, "projectId": "p-legacy", "title": "Legacy 3.86GB Thread",
        "createdBy": "user", "creationSource": "web", "providerInstanceId": "codex",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5.4", "options": []},
        "runtimeMode": "approval-required", "interactionMode": "default",
        "branch": null, "worktreePath": null, "activeProviderThreadId": "pt-legacy-2",
        "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": tid},
        "forkedFrom": null, "createdAt": now, "updatedAt": now, "archivedAt": null,
        "settledOverride": null, "settledAt": null, "lastVisitedAt": null, "deletedAt": null
    });
    let poisoned_transfers = vec![
        // Missing sourcePoint, basePoint, createdBy, error + null sourceTokenUsage.
        json!({
            "id": "tx-poison-1", "type": "provider_handoff",
            "sourceThreadId": tid, "targetThreadId": tid,
            "sourceProviderInstanceId": "codex", "targetProviderInstanceId": "claudeAgent",
            "targetRunId": "run-legacy-2", "status": "resolved_portable", "resolution": null,
            "sourceTokenUsage": null, "createdAt": now, "updatedAt": now, "consumedAt": null
        }),
        // Explicit "createdBy": null and null sourcePoint for subagent_spawn.
        json!({
            "id": "tx-poison-2", "type": "subagent_spawn",
            "sourceThreadId": "t-parent-legacy", "targetThreadId": tid,
            "sourcePoint": null, "createdBy": null,
            "sourceProviderInstanceId": "codex", "targetProviderInstanceId": "codex",
            "targetRunId": null, "status": "pending", "resolution": null,
            "createdAt": now, "updatedAt": now, "consumedAt": null
        }),
    ];
    let poisoned_handoffs = vec![
        // Legacy status "applied", "delivery": null, sourceRunRange instead of coveredRunOrdinals.
        json!({
            "id": "ho-poison-1", "threadId": tid, "targetRunId": "run-legacy-2",
            "fromProviderThreadIds": ["pt-legacy-1"], "toProviderThreadId": "pt-legacy-2",
            "sourceRunRange": {"fromOrdinal": 1, "toOrdinal": 3},
            "strategy": "full_thread_summary", "status": "applied",
            "delivery": null, "history": null, "detailInTurnItem": false,
            "summaryText": "legacy recovery summary", "createdAt": now, "updatedAt": now
        }),
        // Zero-ordinal sourceRunRange + missing fromProviderThreadIds & summaryMessageId.
        json!({
            "id": "ho-poison-2", "threadId": tid, "targetRunId": "run-legacy-3",
            "toProviderThreadId": "pt-legacy-2",
            "sourceRunRange": {"fromOrdinal": 0, "toOrdinal": 0},
            "strategy": "full_thread_summary", "status": "applied",
            "createdAt": now, "updatedAt": now
        }),
    ];
    // Legacy handoffId instead of contextHandoffId + missing required handoff arrays + null optional keys.
    let poisoned_handoff_item = json!({
        "id": "ti-ho-poison-1", "type": "handoff", "threadId": tid,
        "runId": "run-legacy-2", "nodeId": "node-legacy-2",
        "providerThreadId": "pt-legacy-2", "providerTurnId": null,
        "nativeItemRef": null, "parentItemId": null, "ordinal": 2,
        "status": "completed", "title": "Recovered context",
        "handoffId": "ho-poison-1",
        "fromModelSelections": null, "toModel": null, "summary": null,
        "startedAt": now, "completedAt": now, "updatedAt": now
    });
    let mut proj = ThreadProjection::empty(tid);
    proj.exists = true;
    proj.updated_at = now.into();
    proj.context_transfers = poisoned_transfers.clone();
    proj.context_handoffs = poisoned_handoffs.clone();
    proj.turn_items = vec![poisoned_handoff_item.clone()];
    proj.visible_turn_items = vec![ProjectedTurnItem {
        position: 0,
        visibility: "local".into(),
        source_thread_id: tid.into(),
        source_item_id: "ti-ho-poison-1".into(),
        item: poisoned_handoff_item.clone(),
    }];
    let healed_snapshot = projection_to_wire_json(thread, &WireProjector::project_for_wire(&proj));
    let mk_live = |idx: usize, event_type: &str, payload: Value| -> TestResult<Value> {
        let ev = OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt-poison-{idx}"),
                thread_id: tid.into(),
                run_id: Some("run-legacy-2".into()),
                node_id: Some("node-legacy-2".into()),
                driver: Some("codex".into()),
                provider_instance_id: Some("codex".into()),
                raw_event_id: None,
                occurred_at: now.into(),
            },
            event_type: event_type.into(),
            payload,
        };
        Ok(serde_json::to_value(project_live_event_for_wire(&ev))?)
    };
    let live_events = vec![
        mk_live(0, "context-transfer.created", poisoned_transfers[0].clone())?,
        mk_live(1, "context-transfer.updated", poisoned_transfers[1].clone())?,
        mk_live(2, "context-handoff.updated", poisoned_handoffs[0].clone())?,
        mk_live(3, "context-handoff.updated", poisoned_handoffs[1].clone())?,
        mk_live(4, "turn-item.updated", poisoned_handoff_item.clone())?,
    ];
    let healed_detail_item = WireProjector::project_turn_item_for_detail(&poisoned_handoff_item);
    Ok((healed_snapshot, live_events, healed_detail_item))
}
