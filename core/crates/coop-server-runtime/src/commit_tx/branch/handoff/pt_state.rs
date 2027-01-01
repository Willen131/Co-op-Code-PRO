//! Order-preserving deduplication for provider-thread handoffIds across new and reused threads
//! Never overwrites existing handoffIds; emits schema-valid provider-thread.updated events

use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};

use crate::event_sink::{
    CommitCommandInput,
    commit_tx::branch::handoff_budget::append_handoff_id,
    command::reject,
};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_sqlite::SqliteError;

fn merge_existing_db_handoff_ids(
    tx: &Transaction<'_>,
    tid: &str,
    to_pt: &str,
    payload: &mut Value,
) -> Result<(), SqliteError> {
    let db_raw: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads \
             WHERE thread_id=?1 AND provider_thread_id=?2",
            (tid, to_pt),
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = db_raw else {
        return Ok(());
    };
    let Ok(existing) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let Some(db_ids) = existing.get("handoffIds").and_then(Value::as_array) else {
        return Ok(());
    };
    let mut merged = Vec::new();
    for src in [Some(db_ids), payload.get("handoffIds").and_then(Value::as_array)]
        .into_iter()
        .flatten()
    {
        for entry in src {
            if let Some(s) = entry.as_str().map(str::trim).filter(|s| !s.is_empty())
                && !merged.iter().any(|item: &String| item == s)
            {
                merged.push(s.to_owned());
            }
        }
    }
    payload["handoffIds"] = json!(merged);
    Ok(())
}

/// Appends `handoff_id` onto the target provider thread's `handoffIds` without overwriting prior IDs.
pub(super) fn record_provider_thread_handoff(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    tid: &str,
    to_pt: &str,
    handoff_id: &str,
    provider: &Value,
) -> Result<(), SqliteError> {
    let mut updated_in_flight = false;
    for ev in &mut input.events {
        if ev.event_type == "provider-thread.updated"
            && ev.base.thread_id == tid
            && ev.payload["id"] == to_pt
        {
            merge_existing_db_handoff_ids(tx, tid, to_pt, &mut ev.payload)?;
            append_handoff_id(&mut ev.payload, handoff_id);
            updated_in_flight = true;
        }
    }
    if updated_in_flight {
        return Ok(());
    }
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT payload_json, driver FROM orchestration_v2_projection_provider_threads \
             WHERE thread_id=?1 AND provider_thread_id=?2",
            (tid, to_pt),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((raw, db_driver)) = row else {
        return Ok(());
    };
    let mut pt: Value = serde_json::from_str(&raw).map_err(reject)?;
    append_handoff_id(&mut pt, handoff_id);
    pt["updatedAt"] = json!(input.occurred_at);
    let driver = pt["driver"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| db_driver.as_deref().filter(|s| !s.trim().is_empty()))
        .or_else(|| provider.as_str().filter(|s| !s.trim().is_empty()))
        .unwrap_or("codex")
        .to_owned();
    if pt["driver"].as_str().is_none_or(|s| s.trim().is_empty()) {
        pt["driver"] = json!(driver);
    }
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:pt-handoff:{}", input.command_id, input.events.len()),
            thread_id: tid.to_owned(),
            run_id: None,
            node_id: None,
            driver: Some(driver),
            provider_instance_id: provider.as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: input.occurred_at.clone(),
        },
        event_type: "provider-thread.updated".into(),
        payload: pt,
    });
    Ok(())
}
