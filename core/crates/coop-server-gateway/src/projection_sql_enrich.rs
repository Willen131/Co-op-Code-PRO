//! @layer L3
//! @purpose Zero-N+1 batch SQLite enrichment for OrchestrationV2 ShellSnapshot thread summaries
//! @invariants Single read-only connection pass; zero per-thread queries; zero unwrap/expect/todo; <= 600 LOC
//! @public-surface ThreadEnrichmentBatch, load_enrichment_batch, build_enriched_shell_thread

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;
use serde_json::{Map, Value, json};

#[derive(Default)]
struct RunSummary {
    latest_run: Option<Value>,
    active_run: Option<Value>,
    activity_run: Option<Value>,
    pending_delegated_wake: bool,
}

#[derive(Default)]
pub(crate) struct ThreadEnrichmentBatch {
    runs: HashMap<String, RunSummary>,
    pending_requests: HashMap<String, Value>,
    latest_user_at: HashMap<String, String>,
    latest_user_authored_at: HashMap<String, String>,
    latest_visible_msg: HashMap<String, Value>,
    actionable_plans: HashSet<String>,
    item_counts: HashMap<String, u64>,
    provider_history: HashMap<String, Vec<String>>,
    active_goals: HashMap<String, Value>,
    provider_errors: HashMap<String, String>,
}

fn is_active_run_status(status: &str) -> bool {
    matches!(status, "queued" | "preparing" | "starting" | "running" | "waiting")
}

fn is_activity_run_status(status: &str) -> bool {
    matches!(status, "preparing" | "starting" | "running" | "waiting")
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

pub(crate) fn load_enrichment_batch(
    conn: &Connection,
    thread_ids: &HashSet<String>,
) -> rusqlite::Result<ThreadEnrichmentBatch> {
    let mut batch = ThreadEnrichmentBatch::default();
    if thread_ids.is_empty() {
        return Ok(batch);
    }
    let ids = serde_json::to_string(thread_ids)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
    load_runs_and_requests(conn, &ids, &mut batch)?;
    load_messages_and_plans(conn, &ids, &mut batch)?;
    load_counts_and_providers(conn, &ids, &mut batch)?;
    Ok(batch)
}

fn load_runs_and_requests(
    conn: &Connection,
    ids: &str,
    batch: &mut ThreadEnrichmentBatch,
) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(
        "SELECT thread_id, status, run_id, requested_at, completed_at, \
                json_extract(payload_json,'$.startedAt'), \
                json_extract(payload_json,'$.delegatedCompletion.disposition') IS 'open' \
                  AND json_extract(payload_json,'$.delegatedCompletion.delivery') IS NOT NULL \
         FROM orchestration_v2_projection_runs \
         WHERE thread_id IN (SELECT value FROM json_each(?1)) AND json_valid(payload_json) \
         ORDER BY thread_id, ordinal DESC, run_id DESC",
    )?;
    let mut rows = stmt.query([ids])?;
    while let Some(r) = rows.next()? {
        let tid: String = r.get(0)?;
        let status: String = r.get(1)?;
        let entry = batch.runs.entry(tid).or_default();
        entry.pending_delegated_wake |= r.get::<_, bool>(6)?;
        let want_latest = entry.latest_run.is_none();
        let want_active = entry.active_run.is_none() && is_active_run_status(&status);
        let want_activity = entry.activity_run.is_none() && is_activity_run_status(&status);
        if !want_latest && !want_active && !want_activity {
            continue;
        }
        let val = json!({
            "id": r.get::<_, String>(2)?,
            "status": status,
            "requestedAt": r.get::<_, String>(3)?,
            "completedAt": r.get::<_, Option<String>>(4)?,
            "startedAt": r.get::<_, Option<String>>(5)?,
        });
        if want_latest {
            entry.latest_run = Some(val.clone());
        }
        if want_active {
            entry.active_run = Some(val.clone());
        }
        if want_activity {
            entry.activity_run = Some(val);
        }
    }
    load_pending_requests(conn, ids, batch)
}

fn load_pending_requests(
    conn: &Connection,
    ids: &str,
    batch: &mut ThreadEnrichmentBatch,
) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(
        "SELECT thread_id, runtime_request_id, kind, created_at, payload_json \
         FROM orchestration_v2_projection_runtime_requests \
         WHERE status = 'pending' AND thread_id IN (SELECT value FROM json_each(?1)) \
         ORDER BY thread_id, created_at DESC, runtime_request_id DESC",
    )?;
    let mut rows = stmt.query([ids])?;
    while let Some(r) = rows.next()? {
        let tid: String = r.get(0)?;
        if batch.pending_requests.contains_key(&tid) {
            continue;
        }
        let req_id: String = r.get(1)?;
        let kind: String = r.get(2)?;
        let created_at: String = r.get(3)?;
        let raw: String = r.get(4)?;
        let parsed = serde_json::from_str::<Value>(&raw).ok();
        let mut summary = json!({
            "id": req_id,
            "kind": kind,
            "createdAt": created_at,
        });
        if let (Some(obj), Some(p)) = (summary.as_object_mut(), parsed.as_ref()) {
            if let Some(st) = p.pointer("/parentReview/status").and_then(Value::as_str) {
                obj.insert(String::from("parentReviewStatus"), Value::String(st.to_owned()));
            }
            if let Some(q) = p.get("questionPreview").and_then(Value::as_str) {
                obj.insert(String::from("questionPreview"), Value::String(q.to_owned()));
            }
        }
        batch.pending_requests.insert(tid, summary);
    }
    Ok(())
}

fn load_messages_and_plans(
    conn: &Connection,
    ids: &str,
    batch: &mut ThreadEnrichmentBatch,
) -> rusqlite::Result<()> {
    {
        let mut stmt = conn.prepare(
            "SELECT thread_id, message_id, role, updated_at, rowid
             FROM orchestration_v2_projection_messages
             WHERE thread_id IN (SELECT value FROM json_each(?1))
             ORDER BY thread_id, updated_at DESC, created_at DESC, message_id DESC",
        )?;
        let mut preview = conn.prepare("SELECT payload_json FROM orchestration_v2_projection_messages WHERE rowid=?1")?;
        let mut rows = stmt.query([ids])?;
        while let Some(r) = rows.next()? {
            let tid: String = r.get(0)?;
            let role: String = r.get(2)?;
            if batch.latest_visible_msg.contains_key(&tid)
                && (role != "user" || batch.latest_user_authored_at.contains_key(&tid))
            {
                continue;
            }
            let msg_id: String = r.get(1)?;
            let updated_at: String = r.get(3)?;
            let raw: String = preview.query_row([r.get::<_, i64>(4)?], |row| row.get(0))?;
            let parsed = serde_json::from_str::<Value>(&raw).ok();
            let is_idle_compaction = parsed
                .as_ref()
                .and_then(|v| v.get("text"))
                .and_then(Value::as_str)
                .is_some_and(|t| t.trim() == "/compact");
            if !batch.latest_visible_msg.contains_key(&tid) && !is_idle_compaction {
                let text = parsed
                    .as_ref()
                    .and_then(|v| v.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                batch.latest_visible_msg.insert(
                    tid.clone(),
                    json!({
                        "id": msg_id,
                        "role": role,
                        "text": truncate_preview(text, 240),
                        "updatedAt": updated_at,
                    }),
                );
            }
            if role == "user" && !is_idle_compaction {
                batch
                    .latest_user_at
                    .entry(tid.clone())
                    .or_insert_with(|| updated_at.clone());
                let created_by = parsed
                    .as_ref()
                    .and_then(|v| v.get("createdBy"))
                    .and_then(Value::as_str)
                    .unwrap_or("user");
                if created_by == "user" {
                    batch
                        .latest_user_authored_at
                        .entry(tid)
                        .or_insert(updated_at);
                }
            }
        }
    }
    let mut stmt = conn.prepare(
        "SELECT DISTINCT thread_id FROM orchestration_v2_projection_plans \
         WHERE kind = 'proposed_plan' AND status = 'active' \
           AND thread_id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows = stmt.query([ids])?;
    while let Some(r) = rows.next()? {
        batch.actionable_plans.insert(r.get(0)?);
    }
    Ok(())
}

fn load_counts_and_providers(
    conn: &Connection,
    ids: &str,
    batch: &mut ThreadEnrichmentBatch,
) -> rusqlite::Result<()> {
    {
        let mut stmt = conn.prepare(
            "SELECT thread_id, item_count FROM orchestration_v2_projection_thread_item_counts \
             WHERE thread_id IN (SELECT value FROM json_each(?1))",
        )?;
        let mut rows = stmt.query([ids])?;
        while let Some(r) = rows.next()? {
            let cnt: i64 = r.get(1)?;
            batch.item_counts.insert(r.get(0)?, u64::try_from(cnt.max(0)).unwrap_or(0));
        }
    }
    {
        const PROVIDER_THREADS_BASE_SQL: &str =
            "SELECT thread_id, provider_thread_id, COALESCE(provider_instance_id, provider), \
                    CASE WHEN json_valid(payload_json) THEN payload_json -> '$.goal' END \
             FROM orchestration_v2_projection_provider_threads ";
        const PROVIDER_THREADS_TAIL_SQL: &str =
            "WHERE owner_node_id IS NULL AND thread_id IN (SELECT value FROM json_each(?1)) \
             ORDER BY thread_id, COALESCE(first_run_ordinal, 0) ASC, provider_thread_id ASC";
        let mut stmt = conn
            .prepare(&format!(
                "{PROVIDER_THREADS_BASE_SQL}INDEXED BY idx_v2_provider_threads_root_order {PROVIDER_THREADS_TAIL_SQL}"
            ))
            .or_else(|_| {
                conn.prepare(&format!("{PROVIDER_THREADS_BASE_SQL}{PROVIDER_THREADS_TAIL_SQL}"))
            })?;
        let mut rows = stmt.query([ids])?;
        while let Some(r) = rows.next()? {
            let tid: String = r.get(0)?;
            let ptid: String = r.get(1)?;
            let inst: String = r.get(2)?;
            let raw: Option<String> = r.get(3)?;
            let hist = batch.provider_history.entry(tid.clone()).or_default();
            if !inst.trim().is_empty() && !hist.contains(&inst) {
                hist.push(inst);
            }
            if let Some(goal) = raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
                && !goal.is_null()
            {
                batch.active_goals.insert(ptid, goal);
            }
        }
    }
    {
        let mut stmt = conn.prepare(
            "SELECT thread_id, CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.lastError') END \
             FROM orchestration_v2_projection_provider_sessions \
             WHERE thread_id IN (SELECT value FROM json_each(?1)) \
             ORDER BY thread_id, updated_at DESC, provider_session_id DESC",
        )?;
        let mut rows = stmt.query([ids])?;
        while let Some(r) = rows.next()? {
            let tid: String = r.get(0)?;
            if batch.provider_errors.contains_key(&tid) {
                continue;
            }
            if let Ok(err) = r.get_ref(1)?.as_str()
                && !err.trim().is_empty()
            {
                batch.provider_errors.insert(tid, err.to_owned());
            }
        }
    }
    Ok(())
}

pub(crate) fn build_enriched_shell_thread(
    mut map: Map<String, Value>,
    batch: &ThreadEnrichmentBatch,
) -> Value {
    let tid = map
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("thread_unknown")
        .to_owned();
    let active_ptid = map
        .get("activeProviderThreadId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let run_summary = batch.runs.get(&tid);
    let latest_run = run_summary.and_then(|s| s.latest_run.as_ref());
    let active_run = run_summary.and_then(|s| s.active_run.as_ref());
    let activity_run = run_summary.and_then(|s| s.activity_run.as_ref());
    let status = latest_run
        .and_then(|r| r.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("idle");
    let item_count = batch.item_counts.get(&tid).copied().unwrap_or(0);
    map.insert(
        String::from("latestRunId"),
        latest_run.and_then(|r| r.get("id")).cloned().unwrap_or(Value::Null),
    );
    map.insert(
        String::from("latestRunRequestedAt"),
        latest_run.and_then(|r| r.get("requestedAt")).cloned().unwrap_or(Value::Null),
    );
    map.insert(
        String::from("latestRunStartedAt"),
        latest_run.and_then(|r| r.get("startedAt")).cloned().unwrap_or(Value::Null),
    );
    map.insert(
        String::from("latestRunCompletedAt"),
        latest_run.and_then(|r| r.get("completedAt")).cloned().unwrap_or(Value::Null),
    );
    map.insert(
        String::from("activeRunId"),
        active_run.and_then(|r| r.get("id")).cloned().unwrap_or(Value::Null),
    );
    map.insert(
        String::from("activityRunStatus"),
        activity_run.and_then(|r| r.get("status")).cloned().unwrap_or(Value::Null),
    );
    map.insert(
        String::from("activityRunStartedAt"),
        activity_run
            .and_then(|r| r.get("startedAt").or_else(|| r.get("requestedAt")))
            .cloned()
            .unwrap_or(Value::Null),
    );
    map.insert(String::from("status"), Value::String(status.to_owned()));
    if let Some(err) = batch.provider_errors.get(&tid) {
        map.insert(String::from("lastError"), Value::String(err.clone()));
    }
    map.insert(
        String::from("pendingRuntimeRequest"),
        batch.pending_requests.get(&tid).cloned().unwrap_or(Value::Null),
    );
    map.insert(
        String::from("pendingDelegatedWake"),
        Value::Bool(run_summary.is_some_and(|s| s.pending_delegated_wake)),
    );
    map.insert(
        String::from("latestVisibleMessage"),
        batch.latest_visible_msg.get(&tid).cloned().unwrap_or(Value::Null),
    );
    map.insert(
        String::from("latestUserMessageAt"),
        batch
            .latest_user_at
            .get(&tid)
            .map(|s| Value::String(s.clone()))
            .unwrap_or(Value::Null),
    );
    map.insert(
        String::from("latestUserAuthoredMessageAt"),
        batch
            .latest_user_authored_at
            .get(&tid)
            .map(|s| Value::String(s.clone()))
            .unwrap_or(Value::Null),
    );
    map.insert(
        String::from("hasActionableProposedPlan"),
        Value::Bool(batch.actionable_plans.contains(&tid)),
    );
    map.insert(String::from("pendingBackgroundTasks"), json!([]));
    map.insert(
        String::from("providerInstanceHistory"),
        json!(batch.provider_history.get(&tid).cloned().unwrap_or_default()),
    );
    map.insert(
        String::from("goal"),
        active_ptid
            .and_then(|id| batch.active_goals.get(&id).cloned())
            .unwrap_or(Value::Null),
    );
    map.insert(String::from("itemCount"), json!(item_count));
    map.insert(String::from("visibleItemCount"), json!(item_count));
    Value::Object(map)
}
