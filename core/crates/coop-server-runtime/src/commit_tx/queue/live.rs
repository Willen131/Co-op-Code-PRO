//! Revalidate queued provider writes against their owner before appending events.
use super::reject;
use crate::CommitCommandInput;
use coop_contracts::OrchestrationDomainEvent;
use coop_orchestrator::projection::reducer::merge_context_meter;
use coop_sqlite::SqliteError;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};

pub(in crate::event_sink) fn compacted_run(input: &CommitCommandInput) -> Option<String> {
    let metering = matches!(
        input.command_type.as_str(),
        "provider.live-usage" | "provider.interrupted-usage"
    );
    input
        .events
        .iter()
        .find(|event| {
            (metering
                && event.event_type == "provider-thread.updated"
                && event.payload["compacted"] == true)
                || (event.event_type == "turn-item.updated"
                    && event.payload["type"] == "compaction"
                    && event.payload["status"] == "completed")
        })
        .and_then(|event| event.base.run_id.clone())
}

pub(in crate::event_sink) fn merge_context(
    tx: &Transaction<'_>,
    event: &mut OrchestrationDomainEvent,
    compacted: bool,
) -> Result<(), SqliteError> {
    let p = &mut event.payload;
    if p["postCompactionPending"] == true && p["contextUsage"].is_null() {
        return Ok(());
    }
    let raw: Option<String> = tx.prepare_cached(
        "SELECT payload_json FROM orchestration_v2_projection_provider_threads
         WHERE provider_thread_id=?1 AND thread_id=?2 AND provider_instance_id IS ?3 AND driver IS ?4",
    )?.query_row(
        (p["id"].as_str(), &event.base.thread_id, p["providerInstanceId"].as_str(), p["driver"].as_str()),
        |row| row.get(0),
    ).optional()?;
    let Some(raw) = raw else { return Ok(()) };
    let mut current: Value = serde_json::from_str(&raw).map_err(reject)?;
    if p["contextUsage"].is_object() {
        merge_context_meter(&current["contextUsage"], &mut p["contextUsage"], compacted);
        if let Some(fields) = p.as_object_mut() {
            fields.remove("postCompactionPending");
        }
    } else if current["contextUsage"].is_object() && !compacted {
        p["contextUsage"] = current["contextUsage"].take();
    } else if current["postCompactionPending"] == true || compacted {
        p["postCompactionPending"] = json!(true);
    }
    Ok(())
}

pub(in crate::event_sink) fn check_pending_requests(
    tx: &Transaction<'_>,
    input: &CommitCommandInput,
) -> Result<(), SqliteError> {
    // A dropped approval future can leave a blocking writer in flight. Reject the
    // entire batch, including the parent's waiting indicators, if the turn ended.
    for request in input.events.iter().filter(|event| {
        event.event_type == "runtime-request.updated" && event.payload["status"] == "pending"
    }) {
        let Some(run) = request.base.run_id.as_deref() else {
            continue;
        };
        let attempt = input
            .events
            .iter()
            .find(|event| {
                event.event_type == "run.updated"
                    && event.base.thread_id == request.base.thread_id
                    && event.base.run_id == request.base.run_id
                    && event.payload["status"] == "waiting"
            })
            .and_then(|event| event.payload["activeAttemptId"].as_str());
        let live: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
             WHERE thread_id=?1 AND run_id=?2 AND status IN ('running','waiting')
               AND (?3 IS NULL OR json_extract(payload_json,'$.activeAttemptId')=?3))",
            (&request.base.thread_id, run, attempt),
            |row| row.get(0),
        )?;
        if !live {
            return Err(reject("provider request owner is no longer active"));
        }
    }
    Ok(())
}

pub(in crate::event_sink) fn merge_live_usage(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
) -> Result<(), SqliteError> {
    let [turn, thread] = input.events.as_mut_slice() else {
        return Err(reject("expected a paired usage update"));
    };
    let tid = &input.aggregate_id;
    if input.actor_kind != "provider"
        || input.aggregate_kind != "thread"
        || !input.effects.is_empty()
        || input.cancel_outbox.is_some()
        || turn.event_type != "provider-turn.updated"
        || thread.event_type != "provider-thread.updated"
        || turn.base.thread_id != *tid
        || thread.base.thread_id != *tid
        || turn.base.run_id != thread.base.run_id
        || turn.base.driver != thread.base.driver
        || turn.base.provider_instance_id != thread.base.provider_instance_id
        || turn.payload["providerThreadId"] != thread.payload["id"]
        || turn.payload["status"] != "running"
        || (!thread.payload["contextUsage"].is_object()
            && !turn.payload["turnTokenUsage"].is_object())
    {
        return Err(reject("invalid live usage update"));
    }
    let raw: Option<String> = tx
        .prepare_cached(
            "SELECT p.payload_json FROM orchestration_v2_projection_provider_threads p
         JOIN orchestration_v2_projection_runs r
           ON r.thread_id=p.thread_id AND r.provider_thread_id=p.provider_thread_id
         JOIN orchestration_v2_projection_provider_turns t
           ON t.thread_id=p.thread_id AND t.provider_thread_id=p.provider_thread_id
         WHERE p.thread_id=?1 AND p.provider_thread_id=?2 AND p.provider_instance_id=?3
           AND r.run_id=?4 AND r.status IN ('running','waiting','compacting')
           AND json_extract(r.payload_json,'$.activeAttemptId')=?5
           AND t.run_attempt_id=?5 AND t.provider_turn_id=?6 AND t.status='running'",
        )?
        .query_row(
            (
                tid,
                thread.payload["id"].as_str(),
                thread.base.provider_instance_id.as_deref(),
                turn.base.run_id.as_deref(),
                turn.payload["runAttemptId"].as_str(),
                turn.payload["id"].as_str(),
            ),
            |row| row.get(0),
        )
        .optional()?;
    let raw = raw.ok_or_else(|| reject("live usage owner changed"))?;
    let mut current: Value = serde_json::from_str(&raw).map_err(reject)?;
    let mut usage = thread.payload["contextUsage"].take();
    let compacted = thread.payload["compacted"] == true;
    if !compacted
        && !usage["usedTokens"].is_u64()
        && current["contextUsage"]["model"]
            .as_str()
            .zip(turn.payload["model"].as_str())
            .is_some_and(|(a, b)| a != b)
    {
        let keep = usize::from(turn.payload["turnTokenUsage"].is_object());
        input.events.truncate(keep);
        return Ok(());
    }
    merge_context_meter(&current["contextUsage"], &mut usage, compacted);
    if usage["usedTokens"].is_u64() {
        current["contextUsage"] = usage;
        if let Some(fields) = current.as_object_mut() {
            fields.remove("postCompactionPending");
        }
    } else if compacted {
        current["contextUsage"] = Value::Null;
        current["postCompactionPending"] = json!(true);
    } else if turn.payload["turnTokenUsage"].is_object() {
        input.events.truncate(1);
        return Ok(());
    } else {
        // A window size alone cannot satisfy the contract's required usedTokens.
        input.events.clear();
        return Ok(());
    }
    current["updatedAt"] = json!(input.occurred_at);
    thread.payload = current;
    Ok(())
}
