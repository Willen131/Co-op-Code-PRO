//! Writer-side steering admission and restoration. A finish receipt fences
//! promotion even while the worker is still preparing its terminal events.
use super::reject;
use crate::event_sink::{CommitCommandInput, EventSink};
use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::{CommandEnvelope, ThreadProjection};
use coop_sqlite::SqliteError;
use rusqlite::Transaction;
use serde_json::{Value, json};
use std::collections::HashMap;

fn finish_id(run: &str) -> String {
    format!("steering-finish:{run}")
}

pub(in crate::event_sink) fn queue_only(
    tx: &Transaction<'_>,
    cmd: &CommandEnvelope,
    state: &ThreadProjection,
    drivers: Option<&HashMap<String, &'static str>>,
) -> Result<bool, SqliteError> {
    let fields = &cmd.command.fields;
    let promote = cmd.command.command_type == "queued-message.promote-to-steer";
    let dispatch = cmd.command.command_type == "message.dispatch"
        && (fields["dispatchMode"]["type"] == "steer_active"
            || (fields["dispatchMode"]["type"] != "restart_active"
                && fields.get("deliveryIntent").and_then(Value::as_str) == Some("steer")));
    if !promote && !dispatch {
        return Ok(false);
    }
    let Some(target) = state.active_run() else {
        return Ok(false);
    };
    let instance = target["providerInstanceId"]
        .as_str()
        .ok_or_else(|| reject("missing provider instance"))?;
    let driver = drivers
        .and_then(|map| map.get(instance))
        .copied()
        .unwrap_or(instance);
    if !crate::provider_registry::built_in_provider_drivers()
        .iter()
        .find(|d| d.metadata().driver_kind == driver)
        .is_some_and(|d| {
            let turns = &d.metadata().capabilities.turns;
            turns.supports_active_steering || turns.supports_steering_by_interrupt_restart
        })
    {
        return Err(reject("provider does not support steering"));
    }
    // Pi and Muse consume only budget hints. Preserve the normal queue entry.
    let run = target["id"]
        .as_str()
        .ok_or_else(|| reject("missing steer target"))?;
    let closed = matches!(driver, "pi" | "muse")
        || tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts
          WHERE command_id=?1 AND aggregate_id=?2 AND command_type='provider.steering.finish'
            AND status='accepted')",
            (finish_id(run), &cmd.thread_id),
            |r| r.get::<_, bool>(0),
        )?;
    if promote && closed {
        return Err(reject(
            "turn cannot receive steering, message remains queued",
        ));
    }
    Ok(closed)
}

impl EventSink {
    pub(crate) fn settle_steering(
        &self,
        thread: &str,
        run: &str,
        refused: Option<&str>,
        occurred_at: String,
    ) -> Result<(), SqliteError> {
        let mut fields = serde_json::Map::from_iter([("runId".into(), json!(run))]);
        let (command_type, command_id) = if let Some(id) = refused {
            fields.insert("effectId".into(), json!(id));
            ("provider.steering.reject", format!("steering-reject:{id}"))
        } else {
            ("provider.steering.finish", finish_id(run))
        };
        self.decide_as(
            CommandEnvelope {
                command_id,
                thread_id: thread.into(),
                command: OrchestrationCommand {
                    command_type: command_type.into(),
                    fields,
                },
                occurred_at,
                existing_receipt: None,
                max_runtime_mode_ceiling: None,
                parent_read_only: false,
            },
            "provider",
        )?;
        Ok(())
    }
}

pub(in crate::event_sink) fn settle(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
) -> Result<(), SqliteError> {
    if input.actor_kind != "provider" {
        return Err(reject("provider steering receipt required"));
    }
    let target = cmd.command.fields["runId"]
        .as_str()
        .ok_or_else(|| reject("missing run"))?;
    let refused = cmd.command.fields.get("effectId").and_then(Value::as_str);
    let reason = if refused.is_some() {
        "Provider could not deliver steering"
    } else {
        "Turn ended before steering was confirmed"
    };
    let now =
        crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(&cmd.occurred_at);
    let mut stmt = tx.prepare_cached(
        "UPDATE orchestration_v2_effect_outbox SET status='failed',lease_owner=NULL,
           updated_at=?4,completed_at=?4,last_error=?5
         WHERE thread_id=?1 AND effect_type='provider-turn.steer'
           AND status IN ('pending','running') AND json_extract(payload_json,'$.runId')=?2
           AND (?3 IS NULL OR (effect_id=?3 AND status='running' AND lease_owner=?2))
         RETURNING payload_json",
    )?;
    let effects = stmt
        .query_map((&cmd.thread_id, target, refused, now, reason), |r| {
            r.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if refused.is_some() && effects.is_empty() {
        return Err(reject("stale steer receipt"));
    }
    for raw in effects {
        let effect = serde_json::from_str(&raw).map_err(reject)?;
        restore(tx, input, target, &effect, false)?;
    }
    Ok(())
}

pub(in crate::event_sink) fn restore(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    target: &str,
    effect: &Value,
    hold_queue: bool,
) -> Result<(), SqliteError> {
    let thread = &input.aggregate_id;
    let queued = effect["queuedRunId"]
        .as_str()
        .ok_or_else(|| reject("missing queued run"))?;
    let message = effect["messageId"]
        .as_str()
        .ok_or_else(|| reject("missing steer message"))?;
    let (run, msg, item): (String, String, String) = tx.query_row(
        "SELECT r.payload_json,m.payload_json,i.payload_json
         FROM orchestration_v2_projection_runs r
         JOIN orchestration_v2_projection_messages m ON m.thread_id=r.thread_id
           AND m.message_id=?3 AND m.run_id=?4 AND m.role='user'
         JOIN orchestration_v2_projection_turn_items i ON i.thread_id=r.thread_id
           AND i.run_id=?4 AND i.type='user_message' AND json_extract(i.payload_json,'$.messageId')=?3
         WHERE r.thread_id=?1 AND r.run_id=?2 AND r.status='cancelled'
           AND json_extract(r.payload_json,'$.userMessageId')=?3",
        (thread, queued, message, target), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut run: Value = serde_json::from_str(&run).map_err(reject)?;
    let mut msg: Value = serde_json::from_str(&msg).map_err(reject)?;
    let mut item: Value = serde_json::from_str(&item).map_err(reject)?;
    run["status"] = json!("queued");
    run["completedAt"] = Value::Null;
    run["queuePosition"] = effect["queuePosition"].clone();
    if hold_queue {
        run["queueHeld"] = json!(true);
    }
    run["steerFollowUpOfRunId"] = json!(target);
    for record in [&mut msg, &mut item] {
        record["runId"] = json!(queued);
        record["nodeId"] = run["rootNodeId"].clone();
        record["updatedAt"] = json!(input.occurred_at);
    }
    item["providerThreadId"] = run["providerThreadId"].clone();
    item["inputIntent"] = json!("queued_turn");
    let node_id = run["rootNodeId"].as_str().map(str::to_owned);
    let provider = run["providerInstanceId"].as_str().map(str::to_owned);
    let mut emit = |kind: &str, payload: Value| {
        input.events.push(OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt:{}:{}", input.command_id, input.events.len()),
                thread_id: thread.clone(),
                run_id: Some(queued.into()),
                node_id: node_id.clone(),
                provider_instance_id: provider.clone(),
                driver: None,
                raw_event_id: None,
                occurred_at: input.occurred_at.clone(),
            },
            event_type: kind.into(),
            payload,
        });
    };
    let attempt = run["activeAttemptId"].as_str().map(str::to_owned);
    emit("run.updated", run);
    if let Some(id) = attempt {
        let (a, n): (String, String) = tx.query_row(
            "SELECT a.payload_json,n.payload_json FROM orchestration_v2_projection_run_attempts a
             JOIN orchestration_v2_projection_nodes n ON n.thread_id=a.thread_id AND n.run_id=a.run_id
               AND n.node_id=?4 AND n.status='cancelled'
             WHERE a.thread_id=?1 AND a.run_id=?2 AND a.attempt_id=?3 AND a.status='cancelled'",
            (thread, queued, id, &node_id), |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (kind, raw) in [("run-attempt.updated", a), ("node.updated", n)] {
            let mut payload: Value = serde_json::from_str(&raw).map_err(reject)?;
            payload["status"] = json!("pending");
            payload["completedAt"] = Value::Null;
            emit(kind, payload);
        }
    }
    emit("message.updated", msg);
    emit("turn-item.updated", item);
    Ok(())
}
