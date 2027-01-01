//! Settle abandoned provider work using the normal event and projection transaction.
//! A stale stop or late provider write cannot change the next run.
#[path = "run_recovery/boot_fence.rs"]
mod boot_fence;
#[path = "run_recovery/cancellation.rs"]
pub(super) mod cancellation;
#[path = "run_recovery/plans.rs"]
mod plans;
#[path = "run_recovery/steering.rs"]
mod steering;
pub use plans::plan_durations;
pub(crate) use plans::{close_todo, prepare_provider_plans};
#[cfg(test)]
#[path = "run_recovery/plan_tests.rs"]
mod plan_tests;
#[path = "run_recovery/sweep.rs"]
mod sweep;
#[cfg(test)]
#[path = "run_recovery/tests.rs"]
mod tests;
#[path = "run_recovery/usage.rs"]
pub(super) mod usage;

pub use boot_fence::{BootRecoveryHandle, BootRecoveryMode, RECOVERY_PARTIAL_INDEXES};

use super::{
    CommitCommandInput, CommitCommandResult, EventSink, OutboxCancelFilter, command::reject,
    commit_tx::requests,
};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_sqlite::{SqliteError, SqliteKernel};
use rusqlite::{Connection, Transaction};
use serde_json::{Map, Value, json};
use std::sync::Arc;

const ACTIVE: &str = "('pending','preparing','starting','running','waiting','compacting','releasing','interrupting')";
const ACTIVE_PROVIDER_THREADS: &str = "('active','starting','running','compacting','releasing')";
const ACTIVE_PROVIDER_SESSIONS: &str = "('starting','running','waiting','compacting','releasing')";
const TRANSIENT_OUTBOX_TYPES: &str = "(\
    'provider-session.apply-model-selection','provider-session.apply-runtime-policy',\
    'provider-session.apply-thread-title','provider-turn.start','provider-turn.interrupt',\
    'provider-turn.steer','provider-turn.restart','provider-runtime.continue',\
    'runtime-request.respond','provider-thread.rollback'\
)";

fn recover_boot_outbox(tx: &Transaction<'_>, now: &str) -> Result<(), SqliteError> {
    let now_ms = crate::effect_outbox_store::effect_outbox_sql::parse_ms_timestamp(now);
    // Server continuations also require a live runtime. Retain the stricter
    // server policy before reconciling the remaining replayable work.
    tx.execute(&format!(
        "UPDATE orchestration_v2_effect_outbox SET status='cancelled',lease_owner=NULL,lease_expires_at=NULL,updated_at=?1,completed_at=?1 \
         WHERE status IN ('pending','running') AND effect_type IN {TRANSIENT_OUTBOX_TYPES}"
    ),[now_ms.to_string()])?;
    crate::effect_outbox_store::OutboxStore::reconcile_in_tx(tx, now_ms)?;
    Ok(())
}

pub(super) fn check_owner(db: &Connection, input: &CommitCommandInput) -> Result<(), SqliteError> {
    if let Some(effect) = input.command_id.strip_prefix("rollback-result:") {
        let owned:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1 AND effect_id=?2 AND effect_type='provider-thread.rollback' AND status='running')",(&input.aggregate_id,effect),|r|r.get(0))?;
        return if owned {
            Ok(())
        } else {
            Err(reject("rollback no longer active"))
        };
    }
    let mut seen = std::collections::HashSet::new();
    for event in &input.events {
        let Some(id) = event.base.run_id.as_deref() else {
            continue;
        };
        let tid = &event.base.thread_id;
        if !seen.insert((tid, id)) {
            continue;
        }
        check_run(db, tid, id)?;
    }
    Ok(())
}

pub(super) fn check_run(db: &Connection, tid: &str, id: &str) -> Result<(), SqliteError> {
    let stopped:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
        WHERE thread_id=?1 AND run_id=?2 AND status IN ('interrupted','cancelled','failed','rolled_back'))",
        (tid,id),|r|r.get(0))?;
    if stopped {
        return Err(reject("provider run already stopped"));
    }
    Ok(())
}

fn emit(input: &mut CommitCommandInput, kind: &str, run: &str, payload: Value) {
    let node = match kind {
        "node.updated" => &payload["id"],
        "run.updated" | "run-attempt.updated" => &payload["rootNodeId"],
        _ => &payload["nodeId"],
    };
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:settle:{}", input.command_id, input.events.len()),
            thread_id: input.aggregate_id.clone(),
            run_id: (!run.is_empty()).then(|| run.into()),
            node_id: node.as_str().map(str::to_owned),
            driver: payload["driver"].as_str().map(str::to_owned),
            provider_instance_id: payload["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: input.occurred_at.clone(),
        },
        event_type: kind.into(),
        payload,
    });
}

fn stage_direct_children(
    db: &Connection,
    input: &mut CommitCommandInput,
    run: &str,
    node_id: &str,
    plan_id: &str,
    terminal: &str,
    steps: &Value,
) -> Result<(), SqliteError> {
    let mut stmt = db.prepare(&format!(
        "SELECT 'node.updated', payload_json FROM orchestration_v2_projection_nodes
         WHERE thread_id=?1 AND run_id=?2 AND node_id=?3 AND kind='todo_list' AND status IN {ACTIVE}
         UNION ALL
         SELECT 'turn-item.updated', payload_json FROM orchestration_v2_projection_turn_items
         WHERE thread_id=?1 AND run_id=?2 AND node_id=?3 AND status IN {ACTIVE}
           AND type='todo_list' AND json_extract(payload_json,'$.planId')=?4"
    ))?;
    let mut rows = stmt.query((&input.aggregate_id, run, node_id, plan_id))?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let mut p: Value = serde_json::from_str(&row.get::<_, String>(1)?).map_err(reject)?;
        if input
            .events
            .iter()
            .any(|ev| ev.event_type == kind && ev.payload["id"] == p["id"])
        {
            continue;
        }
        p["status"] = json!(terminal);
        p["completedAt"] = json!(input.occurred_at);
        if kind == "turn-item.updated" {
            p["updatedAt"] = json!(input.occurred_at);
        }
        emit(input, &kind, run, p);
    }
    // Recovery can have staged the card already. Keep its terminal state and sync its steps.
    for card in &mut input.events {
        if card.event_type == "turn-item.updated"
            && card.base.run_id.as_deref() == Some(run)
            && card.payload["type"] == "todo_list"
            && card.payload["nodeId"] == node_id
            && card.payload["planId"] == plan_id
        {
            card.payload["steps"] = steps.clone();
        }
    }
    Ok(())
}

// A completed proposal stays actionable. Only drafts still streaming need to close.
fn close_drafts(
    db: &Connection,
    input: &mut CommitCommandInput,
    run: &str,
) -> Result<(), SqliteError> {
    let mut stmt = db.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_plans
         WHERE thread_id=?1 AND run_id=?2 AND kind='proposed_plan' AND status='draft'",
    )?;
    for row in stmt.query_map((&input.aggregate_id, run), |r| r.get::<_, String>(0))? {
        let mut plan: Value = serde_json::from_str(&row?).map_err(reject)?;
        plan["status"] = json!("superseded");
        plan["updatedAt"] = json!(input.occurred_at);
        emit(input, "plan.updated", run, plan);
    }
    Ok(())
}

// Older runs can contain competing native and MCP snapshots. Prefer the same card as
// task_plan and the watch projection, including a completed authoritative checklist.
pub(super) fn settle_direct_plan(
    db: &Connection,
    input: &mut CommitCommandInput,
    run: &str,
    terminal: &str,
) -> Result<(), SqliteError> {
    let mut stmt = db.prepare(
        "SELECT p.plan_id,p.node_id,p.payload_json,p.status FROM orchestration_v2_projection_plans p
         LEFT JOIN orchestration_v2_projection_turn_items i ON i.thread_id=p.thread_id AND i.run_id=p.run_id
            AND i.node_id=p.node_id AND i.type='todo_list' AND json_extract(i.payload_json,'$.planId')=p.plan_id
         WHERE p.thread_id=?1 AND p.run_id=?2 AND p.kind='todo_list' AND p.status IN ('active','completed')
         GROUP BY p.plan_id
         ORDER BY max(json_extract(i.payload_json,'$.nativeItemRef.nativeId') GLOB 'mcp:task_plan:*') DESC,
                  max(i.ordinal) DESC,p.rowid DESC",
    )?;
    let mut rows = stmt.query((&input.aggregate_id, run))?;
    let mut first = true;
    while let Some(row) = rows.next()? {
        let replaced = !first;
        first = false;
        if row.get::<_, String>(3)? == "completed" {
            continue;
        }
        let plan_id: String = row.get(0)?;
        let node_id: String = row.get(1)?;
        let mut plan: Value = serde_json::from_str(&row.get::<_, String>(2)?).map_err(reject)?;
        if !replaced && terminal == "completed" && input.command_id.starts_with("direct:") {
            // An explicit direct-session completion also completes its remaining checklist.
            let previous = plan.clone();
            if let Some(steps) = plan["steps"].as_array_mut() {
                for step in steps.iter_mut() {
                    step["status"] = json!("completed");
                }
                plan_durations(db, &previous, steps, &input.occurred_at)?;
            }
        }
        close_todo(&mut plan, if replaced { "superseded" } else { terminal });
        let child_status = if terminal == "completed" && plan["status"] != "completed" {
            "interrupted"
        } else {
            terminal
        };
        stage_direct_children(
            db,
            input,
            run,
            &node_id,
            &plan_id,
            child_status,
            &plan["steps"],
        )?;
        plan["updatedAt"] = json!(input.occurred_at);
        emit(input, "plan.updated", run, plan);
    }
    Ok(())
}

fn settle(
    db: &Connection,
    input: &mut CommitCommandInput,
    id: &str,
    failure: Option<&str>,
) -> Result<(), SqliteError> {
    let tid = input.aggregate_id.clone();
    let terminal = if failure.is_some() {
        "failed"
    } else {
        "interrupted"
    };
    for (table, kind, filter) in [
        ("runs", "run.updated", "run_id=?2"),
        ("run_attempts", "run-attempt.updated", "run_id=?2"),
        // Pending request cards are settled with their request. Async questions
        // can outlive a turn and must remain answerable.
        ("nodes", "node.updated", "run_id=?2 AND NOT (kind='subagent' AND EXISTS (
            SELECT 1 FROM orchestration_v2_projection_subagents s WHERE s.thread_id=?1
              AND s.subagent_id=orchestration_v2_projection_nodes.node_id AND s.origin='app_owned'))
            AND NOT EXISTS (
            SELECT 1 FROM orchestration_v2_projection_runtime_requests q
            WHERE q.thread_id=?1 AND q.status='pending' AND q.node_id=orchestration_v2_projection_nodes.node_id
              AND (q.runtime_request_id=orchestration_v2_projection_nodes.runtime_request_id
                OR orchestration_v2_projection_nodes.kind IN ('approval_request','user_input_request','runtime_request','approval','user_input')))"),
        ("turn_items", "turn-item.updated", "run_id=?2 AND NOT (type='subagent' AND EXISTS (
            SELECT 1 FROM orchestration_v2_projection_subagents s WHERE s.thread_id=?1
              AND s.subagent_id=orchestration_v2_projection_turn_items.node_id AND s.origin='app_owned'))
            AND NOT (
            type IN ('approval_request','user_input_request') AND EXISTS (
                SELECT 1 FROM orchestration_v2_projection_runtime_requests q WHERE q.thread_id=?1
                AND q.status='pending' AND q.runtime_request_id=json_extract(orchestration_v2_projection_turn_items.payload_json,'$.requestId')))"),
        (
            "provider_turns",
            "provider-turn.updated",
            "node_id IN (SELECT node_id FROM orchestration_v2_projection_nodes WHERE thread_id=?1 AND run_id=?2)",
        ),
        ("messages", "message.updated", "run_id=?2"),
        (
            "subagents",
            "subagent.updated",
            "run_id=?2 AND origin='provider_native'",
        ),
    ] {
        let condition = if table == "messages" {
            "streaming=1".to_owned()
        } else {
            format!("status IN {ACTIVE}")
        };
        let mut stmt=db.prepare(&format!("SELECT payload_json FROM orchestration_v2_projection_{table} WHERE thread_id=?1 AND {filter} AND {condition}"))?;
        for row in stmt.query_map((&tid, id), |r| r.get::<_, String>(0))? {
            let mut p: Value = serde_json::from_str(&row?).map_err(reject)?;
            match table {
                "messages" => {
                    p["streaming"] = json!(false);
                    p["updatedAt"] = json!(input.occurred_at);
                }
                _ => {
                    p["status"] = json!(terminal);
                    p["completedAt"] = json!(input.occurred_at);
                    if table == "subagents" {
                        p["updatedAt"] = json!(input.occurred_at);
                        if failure.is_none() {
                            p["status"] = json!("cancelled");
                        }
                    }
                    if table == "turn_items" {
                        p["updatedAt"] = json!(input.occurred_at);
                        if p["type"] == "run_interrupt_result"
                            && p["interruptSource"].is_null()
                            && input.actor_kind != "agent"
                            && failure.is_none()
                        {
                            p["interruptSource"] = json!(cancellation::source(input, None));
                        }
                        if p.get("streaming").is_some() {
                            p["streaming"] = json!(false);
                        }
                    }
                    if table == "runs"
                        && let Some(reason) = failure
                    {
                        p["failure"] = json!({"class":"provider_error","code":null,"retryable":true,"message":reason});
                        let ordinal: i64 = db.query_row(
                            "SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",
                            [&tid], |row| row.get(0),
                        )?;
                        emit(
                            input,
                            "turn-item.updated",
                            id,
                            json!({
                                "id":format!("start-error:{id}"),"type":"error","threadId":tid,"runId":id,
                                "nodeId":p["rootNodeId"],"providerThreadId":p["providerThreadId"],
                                "providerTurnId":null,"nativeItemRef":null,"parentItemId":null,
                                "ordinal":ordinal,"status":"failed","title":"Turn failed to start","failure":p["failure"],
                                "startedAt":input.occurred_at,"completedAt":input.occurred_at,"updatedAt":input.occurred_at
                            }),
                        );
                    }
                }
            }
            emit(input, kind, id, p);
        }
    }
    settle_direct_plan(db, input, id, terminal)?;
    close_drafts(db, input, id)?;
    Ok(())
}

// Boot recovery cancels transient effects separately, after checking its live-effect fence.
fn cancel_run_effects(
    db: &Connection,
    input: &mut CommitCommandInput,
    id: &str,
) -> Result<(), SqliteError> {
    let tid = &input.aggregate_id;
    let mut stmt=db.prepare("SELECT effect_id FROM orchestration_v2_effect_outbox WHERE thread_id=?1
        AND status IN ('pending','running') AND effect_type IN ('provider-turn.start','provider-turn.interrupt','provider-turn.steer','provider-turn.restart','provider-runtime.continue','runtime-request.respond')
        AND (json_extract(payload_json,'$.runId')=?2 OR json_extract(payload_json,'$.targetRunId')=?2
        OR json_extract(payload_json,'$.providerSessionId') IN (SELECT 'codex-run:'||attempt_id FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 AND run_id=?2))")?;
    let filter = input
        .cancel_outbox
        .get_or_insert_with(|| OutboxCancelFilter {
            thread_id: tid.clone(),
            effect_ids: vec![],
            effect_types: vec![],
        });
    for row in stmt.query_map((tid, id), |r| r.get::<_, String>(0))? {
        filter.effect_ids.push(row?);
    }
    Ok(())
}

pub(super) fn stop(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    fields: &Map<String, Value>,
) -> Result<(), SqliteError> {
    stop_thread(tx, input, fields, false)
}

pub(super) fn stop_thread(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    fields: &Map<String, Value>,
    descendant: bool,
) -> Result<(), SqliteError> {
    let tid = input.aggregate_id.clone();
    let mut stmt=tx.prepare(&format!("SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status IN {ACTIVE} ORDER BY ordinal DESC"))?;
    let mut ids = stmt
        .query_map([&tid], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if fields
        .get("runId")
        .is_some_and(|r| ids.first().is_none_or(|id| r != id))
    {
        return Err(reject("active run has changed"));
    }
    let failure = fields.get("failure").and_then(Value::as_str);
    if matches!(input.command_type.as_str(), "thread.stop" | "run.interrupt") {
        requests::orphans(tx, input)?;
    }
    if input.command_type == "thread.stop" {
        let mut orphan=tx.prepare(&format!("SELECT run_id FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 AND status IN {ACTIVE}
            UNION SELECT run_id FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL
            UNION SELECT run_id FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL"))?;
        for row in orphan.query_map([&tid], |r| r.get::<_, String>(0))? {
            let id = row?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    let hold =
        input.command_type == "thread.stop" || fields.get("holdQueue") == Some(&Value::Bool(true));
    for id in &ids {
        settle(tx, input, id, failure)?;
        // A stop can settle several stale runs, but only one owns this command's result.
        if input.actor_kind == "agent"
            && input.command_type == "run.interrupt"
            && fields.get("runId").and_then(Value::as_str) == Some(id.as_str())
        {
            cancellation::annotate(tx, input, id, fields)?;
        }
        cancel_run_effects(tx, input, id)?;
    }
    steering::before_stop(tx, input, &ids, hold, descendant)?;
    for (table, kind, states, status) in [
        (
            "provider_threads",
            "provider-thread.updated",
            ACTIVE_PROVIDER_THREADS,
            "idle",
        ),
        (
            "provider_sessions",
            "provider-session.updated",
            ACTIVE_PROVIDER_SESSIONS,
            "stopped",
        ),
    ] {
        let payload = if table == "provider_threads" {
            "json_set(payload_json, '$.id', provider_thread_id,
                '$.driver', coalesce(json_extract(payload_json,'$.driver'), driver, provider),
                '$.providerInstanceId', provider_instance_id)"
        } else {
            "payload_json"
        };
        let mut stmt=tx.prepare(&format!("SELECT {payload} FROM orchestration_v2_projection_{table} WHERE thread_id=?1 AND status IN {states}"))?;
        for row in stmt.query_map([&tid], |r| r.get::<_, String>(0))? {
            let mut p: Value = serde_json::from_str(&row?).map_err(reject)?;
            // Expiring the owning request removes these private reply registrations.
            if table == "provider_sessions"
                && p["id"].as_str().is_some_and(|id| {
                    id.starts_with("live:native-input:") || id.starts_with("live:codex-request:")
                })
            {
                continue;
            }
            p["status"] = json!(status);
            p["updatedAt"] = json!(input.occurred_at);
            if table == "provider_threads" {
                p["pendingBackgroundTasks"] = json!([]);
            }
            emit(input, kind, "", p);
        }
    }
    if hold {
        let filter = input
            .cancel_outbox
            .get_or_insert_with(|| OutboxCancelFilter {
                thread_id: tid.clone(),
                effect_ids: vec![],
                effect_types: vec![],
            });
        use coop_orchestrator::OutboxEffectType::*;
        filter.effect_types.extend([
            ProviderTurnStart,
            ProviderTurnInterrupt,
            ProviderTurnSteer,
            ProviderTurnRestart,
            ProviderRuntimeContinue,
            RuntimeRequestRespond,
        ]);
        let mut stmt=tx.prepare("SELECT run_id,payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status='queued'")?;
        let mut rows = stmt.query([&tid])?;
        while let Some(row) = rows.next()? {
            let mut run: Value = serde_json::from_str(&row.get::<_, String>(1)?).map_err(reject)?;
            if descendant {
                run["status"] = json!("cancelled");
                run["completedAt"] = json!(input.occurred_at);
                run["queuePosition"] = Value::Null;
                run["queueHeld"] = json!(false);
            } else if run["queueHeld"] == true {
                continue;
            } else {
                run["queueHeld"] = json!(true);
            }
            emit(input, "run.updated", &row.get::<_, String>(0)?, run);
        }
    }
    Ok(())
}

impl EventSink {
    /// Non-blocking cold-boot recovery entrypoint. Runs fast indexed recovery (<5ms) if all 7
    /// partial recovery indexes exist; otherwise records the O(1) boot watermark and activates
    /// per-thread <1ms lazy orphan settlement + fenced background sweep.
    pub fn prepare_boot_recovery(
        kernel: &Arc<SqliteKernel>,
    ) -> Result<BootRecoveryHandle, SqliteError> {
        boot_fence::prepare_boot_recovery(kernel)
    }

    pub(super) fn ensure_threads_settled(&self, threads: &[String]) -> Result<(), SqliteError> {
        let Some(fence) = boot_fence::lookup_fence(&self.kernel) else {
            return Ok(());
        };
        for tid in threads {
            if !tid.is_empty() {
                sweep::settle_thread_lazy(self, tid, &fence)?;
            }
        }
        Ok(())
    }

    // The registry is process-wide. Only live sinks retain the publication handle.
    pub(super) fn attach_recovery_publisher(&mut self) {
        if let Some(fence) = boot_fence::lookup_fence(self.kernel()) {
            let mut slot = fence.publisher.lock();
            if self.async_observer.is_none() && slot.strong_count() != 0 {
                return;
            }
            self.recovery_publisher = None;
            let publisher = Arc::new(self.clone());
            *slot = Arc::downgrade(&publisher);
            self.recovery_publisher = Some(publisher);
        }
    }

    pub(super) fn record_live_commit(&self, result: &CommitCommandResult, effects: Vec<String>) {
        if let Some(fence) = boot_fence::lookup_fence(&self.kernel) {
            fence.record_live_commit(result, effects);
        }
    }

    /// Only called after acquiring the database owner lock, before any workers or subscribers exist.
    pub fn recover_orphaned_runs(kernel: &SqliteKernel) -> Result<usize, SqliteError> {
        let dirty: bool = kernel.read(|db| {
            let orphan_requests = requests::orphan_threads(false);
            Ok(db.query_row(
                &format!(
                    "SELECT \
                     EXISTS({orphan_requests}) OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE status IN {ACTIVE}) \
                     OR EXISTS(SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE status IN {ACTIVE}) \
                     OR EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL) \
                     OR EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL) \
                     OR EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE status IN ('pending','running')) \
                     OR EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE status IN {ACTIVE_PROVIDER_THREADS}) \
                     OR EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_sessions WHERE status IN {ACTIVE_PROVIDER_SESSIONS})"
                ),
                [],
                |r| r.get(0),
            )?)
        })?;
        if !dirty {
            return Ok(0);
        }
        kernel.submit_write(|tx| {
            let now:String=tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",[],|r|r.get(0))?;
            let mut stmt=tx.prepare(&format!("SELECT thread_id,run_id FROM orchestration_v2_projection_runs WHERE status IN {ACTIVE}
                UNION SELECT thread_id,run_id FROM orchestration_v2_projection_run_attempts WHERE status IN {ACTIVE}
                UNION SELECT thread_id,run_id FROM orchestration_v2_projection_turn_items WHERE type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL
                UNION SELECT thread_id,run_id FROM orchestration_v2_projection_subagents WHERE origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL"))?;
            let runs=stmt.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<Result<Vec<_>,_>>()?;
            steering::boot(tx, &now)?;
            for (tid,id) in &runs {
                let mut input=sweep::recovery_input(tid, &now, "recover");
                settle(tx,&mut input,id,None)?;
                Self::stage_command(tx,input,None,None)?;
            }
            for tid in sweep::request_threads(tx)? {
                sweep::settle_requests(tx, &tid, &now, "recover")?;
            }
            recover_boot_outbox(tx, &now)?;
            tx.execute(&format!(
                "UPDATE orchestration_v2_projection_provider_threads SET status='idle',updated_at=?1, \
                 payload_json=json_set(payload_json,'$.status','idle','$.updatedAt',?1,'$.pendingBackgroundTasks',json('[]')) \
                 WHERE status IN {ACTIVE_PROVIDER_THREADS}"
            ),[&now])?;
            tx.execute(&format!(
                "UPDATE orchestration_v2_projection_provider_sessions SET status='stopped',updated_at=?1, \
                 payload_json=json_set(payload_json,'$.status','stopped','$.updatedAt',?1) \
                 WHERE status IN {ACTIVE_PROVIDER_SESSIONS}"
            ),[&now])?;
            Ok(runs.len())
        })
    }
}
