//! Attribute context to the effective model of the run that produced it.
use std::collections::HashSet;

use coop_sqlite::SqliteError;
use rusqlite::Connection;
use serde_json::Value;

use super::extract::{extract_item_text, is_model_output};
use crate::event_sink::command::reject;

#[derive(Clone, Debug, Default)]
pub(crate) struct Sources {
    pub instances: Vec<String>,
    pub models: Vec<Value>,
    pub provider_threads: Vec<String>,
    pub latest_run: Option<String>,
    pub latest_provider_thread: Option<String>,
    pub latest_instance: Option<String>,
}

// A one-off selection overrides the preference on this run only.
fn run_selection(
    db: &Connection,
    tid: &str,
    run: &str,
) -> Result<(Option<String>, Option<Value>), SqliteError> {
    let mut stmt = db.prepare_cached(
        "SELECT r.provider_instance_id, CASE
           WHEN json_type(m.payload_json,'$.context.oneOffModelSelection')='object'
             THEN json_extract(m.payload_json,'$.context.oneOffModelSelection')
           WHEN json_type(r.payload_json,'$.oneOffModelSelection')='object'
             THEN json_extract(r.payload_json,'$.oneOffModelSelection')
           ELSE json_extract(r.payload_json,'$.modelSelection') END
         FROM orchestration_v2_projection_runs r
         LEFT JOIN orchestration_v2_projection_messages m
           ON m.message_id=json_extract(r.payload_json,'$.userMessageId')
          AND m.thread_id=r.thread_id AND m.run_id=r.run_id AND m.role='user'
         WHERE r.thread_id=?1 AND r.run_id=?2",
    )?;
    let (instance, raw): (Option<String>, Option<String>) =
        stmt.query_row((tid, run), |r| Ok((r.get(0)?, r.get(1)?)))?;
    let model = raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()).filter(|m| {
        m["instanceId"].as_str().is_some_and(|s| !s.trim().is_empty())
            && m["model"].as_str().is_some_and(|s| !s.trim().is_empty())
    });
    let instance = model.as_ref().and_then(|m| m["instanceId"].as_str())
        .map(str::to_owned).or(instance).filter(|s| !s.trim().is_empty());
    Ok((instance, model))
}

pub(super) fn selected_sources(
    db: &Connection,
    tid: &str,
    selected: &[Value],
) -> Result<Sources, SqliteError> {
    let mut result = Sources::default();
    let mut seen_models = HashSet::new();
    let mut seen_instances = HashSet::new();
    let mut seen_threads = HashSet::new();
    for item in selected {
        if !item["kind"].as_str().is_some_and(is_model_output) {
            continue;
        }
        let Some(run) = item["runId"].as_str() else { continue };
        let pt = item["providerThreadId"].as_str().filter(|s| !s.trim().is_empty());
        if let Some(id) = pt && seen_threads.insert(id) {
            result.provider_threads.push(id.to_owned());
        }
        result.latest_provider_thread = pt.map(str::to_owned);
        // Selection preserves run order. Look up each contributing run just once.
        if result.latest_run.as_deref() == Some(run) {
            continue;
        }
        result.latest_run = Some(run.to_owned());
        let (instance, selection) = run_selection(db, tid, run)?;
        result.latest_instance = instance.clone();
        if let Some(id) = instance && seen_instances.insert(id.clone()) {
            result.instances.push(id);
        }
        if let Some(model) = selection
            && let (Some(instance), Some(slug)) = (model["instanceId"].as_str(), model["model"].as_str())
            && seen_models.insert((instance.to_owned(), slug.to_owned()))
        {
            result.models.push(model);
        }
    }
    Ok(result)
}

fn has_output(db: &Connection, tid: &str, run: &str) -> Result<bool, SqliteError> {
    let mut stmt = db.prepare_cached(
        "SELECT type, payload_json FROM orchestration_v2_projection_turn_items
         WHERE thread_id=?1 AND run_id=?2 AND type IN
           ('assistant_message','command_execution','file_change','proposed_plan','dynamic_tool','web_search')
         ORDER BY ordinal DESC",
    )?;
    let mut rows = stmt.query((tid, run))?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let raw = row.get_ref(1)?.as_bytes().map_err(reject)?;
        let payload: Value = serde_json::from_slice(raw).map_err(reject)?;
        if extract_item_text(&kind, &payload).is_some() {
            return Ok(true);
        }
    }
    let mut messages = db.prepare_cached(
        "SELECT json_extract(payload_json,'$.text') FROM orchestration_v2_projection_messages
         WHERE thread_id=?1 AND run_id=?2 AND role='assistant' AND streaming=0
           AND json_type(payload_json,'$.text')='text'",
    )?;
    let mut rows = messages.query((tid, run))?;
    while let Some(row) = rows.next()? {
        if !row.get::<_, String>(0)?.trim().is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

// A one-off dispatch starts a fresh native session. Its answer belongs in the
// app timeline, but the saved provider thread has not seen that exchange.
pub(crate) fn latest_output(
    db: &Connection,
    tid: &str,
    boundary: i64,
    target_pt: Option<&str>,
) -> Result<Option<(i64, String)>, SqliteError> {
    let mut stmt = db.prepare_cached(
        "SELECT r.ordinal, r.run_id FROM orchestration_v2_projection_runs r
         LEFT JOIN orchestration_v2_projection_messages m
           ON m.message_id=json_extract(r.payload_json,'$.userMessageId')
          AND m.thread_id=r.thread_id AND m.run_id=r.run_id AND m.role='user'
         WHERE r.thread_id=?1 AND r.ordinal>=?2
           AND r.status IN ('completed','interrupted','cancelled','failed')
           AND (?3 IS NULL OR (r.provider_thread_id=?3 AND r.status<>'cancelled'
              AND json_type(r.payload_json,'$.oneOffModelSelection') IS NOT 'object'
              AND json_type(m.payload_json,'$.context.oneOffModelSelection') IS NOT 'object'))
           AND (json_extract(r.payload_json,'$.freshContext') IS NOT 1
              OR (json_extract(m.payload_json,'$.scheduledTaskId') IS NULL
                AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_messages sm
                                WHERE sm.thread_id=r.thread_id AND sm.run_id=r.run_id
                                  AND json_extract(sm.payload_json,'$.scheduledTaskId') IS NOT NULL)
                AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items si
                                WHERE si.thread_id=r.thread_id AND si.run_id=r.run_id
                                  AND si.type='user_message'
                                  AND json_extract(si.payload_json,'$.scheduledTaskId') IS NOT NULL)))
         ORDER BY r.ordinal DESC",
    )?;
    let mut rows = stmt.query((tid, boundary, target_pt))?;
    while let Some(row) = rows.next()? {
        let run: String = row.get(1)?;
        if has_output(db, tid, &run)? {
            return Ok(Some((row.get(0)?, run)));
        }
    }
    Ok(None)
}

pub(crate) fn previous_selection(
    db: &Connection,
    tid: &str,
    boundary: i64,
) -> Result<Option<Value>, SqliteError> {
    let Some((_, run)) = latest_output(db, tid, boundary, None)? else {
        return Ok(None);
    };
    Ok(run_selection(db, tid, &run)?.1)
}
