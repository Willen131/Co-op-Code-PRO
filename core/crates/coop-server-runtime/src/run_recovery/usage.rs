//! Metering and throttled text can arrive after the stop transaction has settled the turn.
use super::*;
use crate::RuntimeError;
use coop_orchestrator::projection::reducer::{merge_context_meter, merge_meter};
use rusqlite::OptionalExtension;

impl EventSink {
    pub(crate) async fn merge_interrupted_usage(
        &self,
        mut input: CommitCommandInput,
    ) -> Result<(), RuntimeError> {
        input.command_type = "provider.interrupted-usage".into();
        self.commit_command(input).await.map(|_| ())
    }
}

fn patch_usage(
    current: &mut Value,
    incoming: &Value,
    compacted: bool,
    merge: fn(&Value, &mut Value, bool),
) -> Result<(), SqliteError> {
    let mut patch = json!({});
    for key in [
        "usedTokens",
        "maxTokens",
        "inputTokens",
        "cachedInputTokens",
        "cacheCreationTokens",
        "ttftMs",
        "durationMs",
        "outputDurationMs",
        "outputTokens",
        "reasoningOutputTokens",
    ] {
        if let Some(n) = incoming[key]
            .as_u64()
            .filter(|&n| n > 0 || key != "maxTokens")
        {
            patch[key] = json!(n);
        }
    }
    if incoming["estimated"] == true {
        patch["estimated"] = json!(true);
    }
    if incoming["totalCostUsd"]
        .as_f64()
        .is_some_and(|n| n.is_finite() && n >= 0.)
    {
        patch["totalCostUsd"] = incoming["totalCostUsd"].clone();
    }
    if incoming["updatedAt"].is_string() {
        patch["updatedAt"] = incoming["updatedAt"].clone();
    }
    if let Some(model) = incoming["model"].as_str().filter(|s| !s.trim().is_empty()) {
        patch["model"] = json!(model);
    }
    merge(current, &mut patch, compacted);
    if !patch["usedTokens"].is_u64() {
        return Err(reject("missing interrupted usage"));
    }
    *current = patch;
    Ok(())
}

// A final cost-only frame cannot establish a context snapshot on an empty turn.
fn sparse_turn_costs(reading: &Value) -> Option<Value> {
    let mut costs = json!({"usageScope":"main_agent","hasSubagents":false});
    let mut found = false;
    for key in [
        "inputTokens",
        "outputTokens",
        "cachedInputTokens",
        "cacheCreationTokens",
        "reasoningOutputTokens",
        "ttftMs",
        "durationMs",
        "outputDurationMs",
    ] {
        if let Some(n) = reading[key].as_u64() {
            costs[if key == "reasoningOutputTokens" {
                "reasoningTokens"
            } else {
                key
            }] = json!(n);
            found = true;
        }
    }
    if reading["totalCostUsd"]
        .as_f64()
        .is_some_and(|n| n.is_finite() && n >= 0.)
    {
        costs["totalCostUsd"] = reading["totalCostUsd"].clone();
        found = true;
    }
    costs["usageStatus"] = json!(
        if costs["inputTokens"].is_u64() && costs["outputTokens"].is_u64() {
            "complete"
        } else {
            "partial"
        }
    );
    found.then_some(costs)
}

// Only append to rows closed by the stop transaction. Rebuild both snapshots from
// the database so a stale worker cannot change their status, identity or ordinal.
fn extend_text(
    db: &Connection,
    input: &mut CommitCommandInput,
    owner: &OrchestrationDomainEvent,
    patch: &Value,
) -> Result<(), SqliteError> {
    let run = owner
        .base
        .run_id
        .as_deref()
        .ok_or_else(|| reject("missing text run"))?;
    let raw: Option<String> = db
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
         WHERE turn_item_id=?1 AND thread_id=?2 AND run_id=?3 AND provider_turn_id=?4
           AND provider_thread_id=?5 AND status='interrupted' AND type=?6",
            (
                patch["id"].as_str(),
                &input.aggregate_id,
                run,
                owner.payload["id"].as_str(),
                owner.payload["providerThreadId"].as_str(),
                patch["type"].as_str(),
            ),
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else { return Ok(()) };
    let mut saved: Value = serde_json::from_str(&raw).map_err(reject)?;
    let assistant = saved["type"] == "assistant_message";
    let field = match saved["type"].as_str() {
        Some("assistant_message" | "reasoning") => "text",
        Some("command_execution" | "dynamic_tool") => "output",
        Some("file_change") => "diffStr",
        _ => return Ok(()),
    };
    let old = match &saved[field] {
        Value::String(text) => text.as_str(),
        Value::Null if !assistant => "",
        _ => return Ok(()),
    };
    let Some(next) = patch[field]
        .as_str()
        .filter(|text| text.len() > old.len() && text.starts_with(old))
    else {
        return Ok(());
    };
    if assistant {
        let raw: Option<String> = db
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_messages
             WHERE message_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4
               AND role='assistant' AND streaming=0",
                (
                    saved["messageId"].as_str(),
                    &input.aggregate_id,
                    run,
                    saved["nodeId"].as_str(),
                ),
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = raw else { return Ok(()) };
        let mut message: Value = serde_json::from_str(&raw).map_err(reject)?;
        if message["text"] != old {
            return Ok(());
        }
        message["text"] = json!(next);
        message["updatedAt"] = json!(input.occurred_at);
        emit(input, "message.updated", run, message);
    }
    saved[field] = json!(next);
    saved["updatedAt"] = json!(input.occurred_at);
    emit(input, "turn-item.updated", run, saved);
    Ok(())
}

pub(in crate::event_sink) fn merge(
    db: &Connection,
    input: &mut CommitCommandInput,
) -> Result<(), SqliteError> {
    if input.aggregate_kind != "thread"
        || input.actor_kind != "provider"
        || !input.effects.is_empty()
        || input.cancel_outbox.is_some()
    {
        return Err(reject("invalid interrupted metering command"));
    }
    let mut events = std::mem::take(&mut input.events).into_iter().peekable();
    let mut turn = events.next().ok_or_else(|| reject("missing usage turn"))?;
    let thread = events.next_if(|event| event.event_type == "provider-thread.updated");
    let tid = input.aggregate_id.as_str();
    let run = turn
        .base
        .run_id
        .as_deref()
        .ok_or_else(|| reject("missing usage run"))?;
    let metered =
        turn.payload["tokenUsage"].is_object() || turn.payload["turnTokenUsage"].is_object();
    let compacted = thread
        .as_ref()
        .is_some_and(|event| event.payload["compacted"] == true);
    let context = compacted
        || thread.as_ref().is_some_and(|event| {
            event.payload["contextUsage"]
                .as_object()
                .is_some_and(|usage| !usage.is_empty())
        });
    if turn.event_type != "provider-turn.updated"
        || turn.base.thread_id != tid
        || (!metered && !context && events.len() == 0)
        || thread.as_ref().is_some_and(|t| {
            t.base.thread_id != tid
                || t.base.run_id.as_deref() != Some(run)
                || t.payload["id"] != turn.payload["providerThreadId"]
        })
    {
        return Err(reject("invalid interrupted metering events"));
    }
    // Read terminal rows again under the writer lock. Never publish a stale copy of
    // status, native refs, or pending work supplied by an already cancelled worker.
    let owner: Option<(String, Option<String>)> = db.query_row(
        "SELECT t.payload_json,
          CASE WHEN p.status IN ('idle','not_loaded') AND NOT EXISTS (
              SELECT 1 FROM orchestration_v2_projection_runs newer
              WHERE newer.thread_id=r.thread_id AND newer.ordinal>r.ordinal
                AND newer.status NOT IN ('queued','rolled_back'))
          THEN p.payload_json END
         FROM orchestration_v2_projection_provider_turns t
         JOIN orchestration_v2_projection_run_attempts a
           ON a.attempt_id=t.run_attempt_id AND a.thread_id=t.thread_id AND a.provider_turn_id=t.provider_turn_id
           AND a.provider_thread_id=t.provider_thread_id
         JOIN orchestration_v2_projection_runs r ON r.run_id=a.run_id AND r.thread_id=t.thread_id
         LEFT JOIN orchestration_v2_projection_provider_threads p
           ON p.provider_thread_id=t.provider_thread_id AND p.thread_id=t.thread_id
         WHERE t.thread_id=?1 AND t.provider_turn_id=?2 AND r.run_id=?3
           AND t.run_attempt_id=?4 AND t.provider_thread_id=?5
           AND r.provider_thread_id=t.provider_thread_id
           AND t.status='interrupted' AND a.status='interrupted' AND r.status='interrupted'
           AND json_extract(r.payload_json,'$.activeAttemptId')=a.attempt_id",
        (tid, turn.payload["id"].as_str(), run, turn.payload["runAttemptId"].as_str(),
         turn.payload["providerThreadId"].as_str()),
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let (raw, previous) = owner.ok_or_else(|| reject("interrupted usage owner changed"))?;
    let mut seen = std::collections::HashSet::new();
    for event in events {
        let id = event.payload["id"]
            .as_str()
            .ok_or_else(|| reject("missing text item"))?;
        if event.event_type != "turn-item.updated"
            || event.base.thread_id != input.aggregate_id
            || event.base.run_id.as_deref() != Some(run)
            || !seen.insert(id.to_owned())
        {
            return Err(reject("invalid interrupted text event"));
        }
        extend_text(db, input, &turn, &event.payload)?;
    }
    if metered {
        let mut saved: Value = serde_json::from_str(&raw).map_err(reject)?;
        if turn.payload["tokenUsage"].is_object()
            && !turn.payload["tokenUsage"]["usedTokens"].is_u64()
        {
            if let Some(costs) = sparse_turn_costs(&turn.payload["tokenUsage"]) {
                if turn.payload["turnTokenUsage"].is_object() {
                    merge_meter(&costs, &mut turn.payload["turnTokenUsage"], false);
                } else {
                    turn.payload["turnTokenUsage"] = costs;
                }
            }
        } else if turn.payload["tokenUsage"].is_object() {
            patch_usage(
                &mut saved["tokenUsage"],
                &turn.payload["tokenUsage"],
                compacted,
                merge_meter,
            )?;
        }
        if compacted
            && !turn.payload["tokenUsage"]["usedTokens"].is_u64()
            && let Some(fields) = saved.as_object_mut()
        {
            fields.remove("tokenUsage");
        }
        if turn.payload["turnTokenUsage"].is_object() {
            let mut costs = turn.payload["turnTokenUsage"].take();
            merge_meter(&saved["turnTokenUsage"], &mut costs, false);
            saved["turnTokenUsage"] = costs;
        }
        turn.payload = saved;
        turn.base.id = format!("evt:{}:{}", input.command_id, input.events.len());
        input.events.push(turn);
    }
    if context && let (Some(mut event), Some(raw)) = (thread, previous) {
        let mut saved: Value = serde_json::from_str(&raw).map_err(reject)?;
        // A cap alone cannot establish occupancy on a fresh or compacted thread.
        let patch = &event.payload["contextUsage"];
        if compacted && !patch["usedTokens"].is_u64() {
            saved["contextUsage"] = Value::Null;
            saved["postCompactionPending"] = json!(true);
        } else if patch["usedTokens"].is_u64() || saved["contextUsage"]["usedTokens"].is_u64() {
            patch_usage(
                &mut saved["contextUsage"],
                patch,
                compacted,
                merge_context_meter,
            )?;
            if let Some(fields) = saved.as_object_mut() {
                fields.remove("postCompactionPending");
            }
        } else {
            return Ok(());
        }
        saved["updatedAt"] = json!(input.occurred_at);
        event.payload = saved;
        event.base.id = format!("evt:{}:{}", input.command_id, input.events.len());
        input.events.push(event);
    }
    Ok(())
}
