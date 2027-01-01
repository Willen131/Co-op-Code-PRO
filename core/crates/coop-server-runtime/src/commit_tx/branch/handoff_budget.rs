//! Intact-item handoff context extraction over the 9 canonical TurnItem kinds with dynamic byte budgeting
//! Respects `/clear`; attributes only selected model output; guarantees summary_text.len() <= byte_cap

#[path = "handoff_budget/extract.rs"]
mod extract;
#[path = "handoff_budget/select.rs"]
mod select;
#[path = "handoff_budget/sources.rs"]
mod sources;
pub(super) use sources::{latest_output, previous_selection};
#[cfg(test)]
#[path = "handoff_budget/tests.rs"]
mod tests;

use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

use crate::event_sink::command::reject;
use crate::provider_registry::{JS_MAX_SAFE_INTEGER, model_context_window, positive_token_count};
use coop_sqlite::SqliteError;

pub(crate) const HANDOFF_BYTE_CAP: usize = 64_000;
pub(crate) const SIDE_CHAT_BYTE_CAP: usize = 8_000;
pub(crate) const MIN_HANDOFF_BYTE_CAP: usize = 4_096;
const UNKNOWN_WINDOW_PROMPT_FREE_BYTES: usize = 8_192;
pub(super) const MAX_OMITTED_IDS: usize = 20;

#[derive(Debug, Clone)]
pub(crate) struct HistoricalItem {
    pub interrupt_source: Option<coop_contracts::InterruptSource>,
    pub run_ordinal: i64,
    pub run_id: String,
    pub run_status: String,
    pub item_id: String,
    pub kind: String,
    pub role: &'static str,
    pub status: String,
    pub provider_thread_id: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone)]
pub(crate) struct BuiltHandoff {
    pub summary_text: String,
    pub coverage: String,
    pub selected_items: Vec<Value>,
    pub omitted_count: usize,
    pub omitted_item_ids: Vec<String>,
    pub from_ordinal: i64,
    pub to_ordinal: i64,
    pub sources: sources::Sources,
}

/// Computes a conservative UTF-8 byte cap for a context handoff summary.
pub(crate) fn effective_handoff_byte_cap(
    target_context_window_tokens: Option<u64>,
    current_prompt_bytes: usize,
) -> usize {
    match target_context_window_tokens.filter(|&tokens| tokens > 0) {
        Some(window_tokens) => {
            let reserve = window_tokens.div_ceil(4);
            let usable_tokens = window_tokens.saturating_sub(reserve);
            let usable_bytes = usize::try_from(usable_tokens).unwrap_or(usize::MAX);
            usable_bytes
                .saturating_sub(current_prompt_bytes)
                .min(HANDOFF_BYTE_CAP)
        }
        None => {
            let prompt_excess =
                current_prompt_bytes.saturating_sub(UNKNOWN_WINDOW_PROMPT_FREE_BYTES);
            HANDOFF_BYTE_CAP
                .saturating_sub(prompt_excess)
                .clamp(MIN_HANDOFF_BYTE_CAP, HANDOFF_BYTE_CAP)
        }
    }
}

/// Appends `handoff_id` onto `payload["handoffIds"]` with order-preserving deduplication.
pub(crate) fn append_handoff_id(payload: &mut Value, handoff_id: &str) {
    let mut deduped = Vec::new();
    if let Some(arr) = payload.get("handoffIds").and_then(Value::as_array) {
        for entry in arr {
            if let Some(s) = entry.as_str().map(str::trim).filter(|s| !s.is_empty())
                && !deduped.iter().any(|existing: &String| existing == s)
            {
                deduped.push(s.to_owned());
            }
        }
    }
    let trimmed = handoff_id.trim();
    if !trimmed.is_empty() && !deduped.iter().any(|existing| existing == trimmed) {
        deduped.push(trimmed.to_owned());
    }
    payload["handoffIds"] = json!(deduped);
}

pub(crate) fn lookup_target_context_window_tokens(
    db: &Connection,
    tid: &str,
    to_provider_thread_id: &str,
    run: &Value,
) -> Result<Option<u64>, SqliteError> {
    let selection = &run["modelSelection"];
    if let Some(win) = model_context_window(selection)
        .or_else(|| positive_token_count(&selection["maxTokens"]))
    {
        return Ok(Some(win));
    }
    let nonempty = |s: &&str| !s.trim().is_empty();
    let instance = run["providerInstanceId"].as_str().filter(nonempty)
        .or_else(|| selection["instanceId"].as_str().filter(nonempty));
    let model = selection["model"].as_str().filter(nonempty);
    let pt_max: Option<u64> = db
        .query_row(
            "SELECT json_extract(payload_json, '$.contextUsage.maxTokens') \
             FROM orchestration_v2_projection_provider_threads \
             WHERE thread_id=?1 AND provider_thread_id=?2 \
               AND (?3 IS NULL OR provider_instance_id=?3) \
               AND (?5 IS NULL OR json_extract(payload_json, '$.contextUsage.model') IS NULL \
                    OR json_extract(payload_json, '$.contextUsage.model')=?5) \
               AND json_type(payload_json, '$.contextUsage.maxTokens')='integer' \
               AND json_extract(payload_json, '$.contextUsage.maxTokens') BETWEEN 1 AND ?4",
            (tid, to_provider_thread_id, instance, JS_MAX_SAFE_INTEGER, model),
            |r| r.get(0),
        )
        .optional()?;
    if let Some(win) = pt_max {
        return Ok(Some(win));
    }
    let (Some(inst), Some(model)) = (instance, model) else {
        return Ok(None);
    };
    let turn_max: Option<u64> = db
        .query_row(
            "SELECT json_extract(pt.payload_json, '$.tokenUsage.maxTokens') \
             FROM orchestration_v2_projection_provider_turns pt \
             JOIN orchestration_v2_projection_provider_threads p \
               ON p.provider_thread_id = pt.provider_thread_id AND p.thread_id = pt.thread_id \
             WHERE pt.thread_id=?1 AND p.provider_instance_id=?2 \
               AND json_extract(pt.payload_json, '$.model')=?3 \
               AND json_type(pt.payload_json, '$.tokenUsage.maxTokens')='integer' \
               AND json_extract(pt.payload_json, '$.tokenUsage.maxTokens') BETWEEN 1 AND ?4 \
             ORDER BY pt.ordinal DESC LIMIT 1",
            (tid, inst, model, JS_MAX_SAFE_INTEGER),
            |r| r.get(0),
        )
        .optional()?;
    Ok(turn_max)
}

pub(crate) fn context_boundary_ordinal(db: &Connection, tid: &str) -> Result<i64, SqliteError> {
    let boundary: Option<i64> = db.query_row(
        "SELECT MAX(ordinal) FROM orchestration_v2_projection_runs r \
         WHERE r.thread_id=?1 \
           AND json_extract(r.payload_json,'$.freshContext') = 1 \
           AND r.status NOT IN ('queued','rolled_back') \
           AND (r.status <> 'cancelled' OR json_extract(r.payload_json,'$.startedAt') IS NOT NULL) \
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_messages m \
               WHERE m.thread_id=r.thread_id \
                 AND m.run_id=r.run_id \
                 AND json_extract(m.payload_json,'$.scheduledTaskId') IS NOT NULL) \
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items si \
               WHERE si.thread_id=r.thread_id \
                 AND si.run_id=r.run_id \
                 AND si.type='user_message' \
                 AND json_extract(si.payload_json,'$.scheduledTaskId') IS NOT NULL)",
        [tid],
        |r| r.get(0),
    )?;
    Ok(boundary.unwrap_or(0))
}

pub(crate) fn load_historical_items(
    db: &Connection,
    tid: &str,
    lower_ordinal: i64,
    upper_ordinal: i64,
) -> Result<Vec<HistoricalItem>, SqliteError> {
    let mut stmt = db.prepare(
        "SELECT i.ordinal, r.ordinal, r.run_id, r.status, i.turn_item_id, i.type, i.status, \
                COALESCE(i.provider_thread_id, r.provider_thread_id), i.payload_json \
         FROM orchestration_v2_projection_turn_items i \
         JOIN orchestration_v2_projection_runs r ON r.thread_id = i.thread_id AND r.run_id = i.run_id \
         WHERE i.thread_id = ?1 AND r.ordinal >= ?2 AND r.ordinal <= ?3 \
           AND r.status IN ('completed','failed','interrupted','cancelled') \
           AND i.type IN ('user_message','assistant_message','command_execution','file_change', \
                          'proposed_plan','error','run_interrupt_result','dynamic_tool','web_search') \
           AND (json_extract(r.payload_json,'$.freshContext') IS NOT 1 \
             OR (NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_messages sm \
                             WHERE sm.thread_id = r.thread_id AND sm.run_id = r.run_id \
                               AND json_extract(sm.payload_json,'$.scheduledTaskId') IS NOT NULL) \
               AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items si \
                               WHERE si.thread_id = r.thread_id AND si.run_id = r.run_id \
                                 AND si.type = 'user_message' \
                                 AND json_extract(si.payload_json,'$.scheduledTaskId') IS NOT NULL))) \
         ORDER BY r.ordinal ASC, i.ordinal ASC",
    )?;
    let mut out = Vec::new();
    let mut rows = stmt.query((tid, lower_ordinal, upper_ordinal))?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(5)?;
        let raw = row.get_ref(8)?.as_bytes().map_err(reject)?;
        let payload: Value = serde_json::from_slice(raw).map_err(reject)?;
        if let Some((role, text, interrupt_source)) =
            extract::extract_historical_text(&kind, &payload)
        {
            out.push(HistoricalItem {
                interrupt_source,
                run_ordinal: row.get(1)?,
                run_id: row.get(2)?,
                run_status: row.get(3)?,
                item_id: row.get(4)?,
                kind,
                role,
                status: row.get(6)?,
                provider_thread_id: row.get(7)?,
                text,
            });
        }
    }
    // Older imports can contain messages without their corresponding turn items.
    // Check each run independently, even when another run has a complete projection.
    let mut missing_prompts = Vec::new();
    {
        let projected: std::collections::HashSet<_> = out.iter()
            .filter(|item| matches!(item.kind.as_str(), "user_message" | "assistant_message"))
            .map(|item| (item.run_ordinal, item.role))
            .collect();
        let mut mstmt = db.prepare(
            "SELECT r.ordinal, r.run_id, r.status, r.provider_thread_id, m.message_id, m.role, \
                    m.payload_json \
             FROM orchestration_v2_projection_runs r \
             JOIN orchestration_v2_projection_messages m ON m.thread_id=r.thread_id AND m.run_id=r.run_id \
             WHERE r.thread_id=?1 AND r.ordinal>=?2 AND r.ordinal<=?3 AND m.streaming=0 \
               AND m.role IN ('user','assistant') \
               AND r.status IN ('completed','failed','interrupted','cancelled') \
               AND (json_extract(r.payload_json,'$.freshContext') IS NOT 1 \
                 OR (NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_messages sm \
                                 WHERE sm.thread_id = r.thread_id AND sm.run_id = r.run_id \
                                   AND json_extract(sm.payload_json,'$.scheduledTaskId') IS NOT NULL) \
                   AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items si \
                                   WHERE si.thread_id = r.thread_id AND si.run_id = r.run_id \
                                     AND si.type = 'user_message' \
                                     AND json_extract(si.payload_json,'$.scheduledTaskId') IS NOT NULL))) \
             ORDER BY r.ordinal ASC, m.created_at ASC, m.rowid ASC",
        )?;
        let mut mrows = mstmt.query((tid, lower_ordinal, upper_ordinal))?;
        while let Some(row) = mrows.next()? {
            let run_ordinal = row.get(0)?;
            let role = row.get_ref(5)?.as_str().map_err(reject)?;
            if projected.contains(&(run_ordinal, role)) {
                continue;
            }
            let raw = row.get_ref(6)?.as_bytes().map_err(reject)?;
            let payload: Value = serde_json::from_slice(raw).map_err(reject)?;
            let (kind, destination) = if role == "user" {
                ("user_message", &mut missing_prompts)
            } else {
                ("assistant_message", &mut out)
            };
            let Some((role, text)) = extract::extract_item_text(kind, &payload) else {
                continue;
            };
            destination.push(HistoricalItem {
                interrupt_source: None,
                run_ordinal,
                run_id: row.get(1)?,
                run_status: row.get(2)?,
                item_id: row.get(4)?,
                kind: kind.into(),
                role,
                status: "completed".into(),
                provider_thread_id: row.get(3)?,
                text,
            });
        }
    }
    if !missing_prompts.is_empty() {
        missing_prompts.append(&mut out);
        out = missing_prompts;
    }
    if !out.is_sorted_by_key(|i| i.run_ordinal) {
        out.sort_by_key(|i| i.run_ordinal);
    }
    select::retain_context(&mut out);
    Ok(out)
}

fn render_item(tid: &str, item: &HistoricalItem) -> String {
    let pt = item.provider_thread_id.as_deref().unwrap_or("none");
    format!(
        "[Historical {}; {}; thread={}; run={}; item={}; provider-thread={}; status={}; run-status={}]\n{}",
        item.role, item.kind, tid, item.run_id, item.item_id, pt, item.status, item.run_status, item.text
    )
}

pub(crate) fn build_handoff_context(
    db: &Connection,
    tid: &str,
    lower_ordinal: i64,
    upper_ordinal: i64,
    strategy: &str,
    header_prefix: Option<&str>,
    byte_cap: usize,
) -> Result<Option<BuiltHandoff>, SqliteError> {
    if byte_cap == 0 { return Ok(None); }
    let items = load_historical_items(db, tid, lower_ordinal, upper_ordinal)?;
    if items.is_empty() {
        return Ok(None);
    }
    let from_ordinal = items
        .iter()
        .map(|i| i.run_ordinal)
        .min()
        .unwrap_or(lower_ordinal.max(1));
    let to_ordinal = items
        .iter()
        .map(|i| i.run_ordinal)
        .max()
        .unwrap_or(upper_ordinal.max(1));
    let first_id = items.first().map_or("none", |i| i.item_id.as_str());
    let last_id = items.last().map_or("none", |i| i.item_id.as_str());
    let rendered: Vec<String> = items.iter().map(|i| render_item(tid, i)).collect();
    let coverage = format!(
        "Provider context handoff. Thread: {tid}. Covered app runs: {from_ordinal}-{to_ordinal}.\n\
         Source item range: {first_id} through {last_id}.\n\
         Recover an omitted item only when the request needs it, with \
         coop_thread_read({{threadId:\"{tid}\",view:\"activity\",itemId:\"<omitted item ID>\",maxCharsPerItem:4000}}); \
         continue long text with textOffset=nextTextOffset until null. Items included below need no read. \
         Run/item IDs identify historical activity; no foreign tool calls are replayed."
    );
    let selected = select::select_and_format(
        tid,
        &items,
        &rendered,
        strategy,
        header_prefix,
        &coverage,
        byte_cap,
    );

    let sources = sources::selected_sources(db, tid, &selected.selected_items)?;
    Ok(Some(BuiltHandoff {
        summary_text: selected.summary_text,
        coverage,
        selected_items: selected.selected_items,
        omitted_count: selected.omitted_count,
        omitted_item_ids: selected.omitted_item_ids,
        from_ordinal,
        to_ordinal,
        sources,
    }))
}
