//! Base64url thread history cursor codec, deferredWork (>150 items) folding, and bounded page selection
//! Zero I/O; cursor <= 4096 chars; always admits >= 1 row; local rows charged 2x in bounded snapshot mode

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::OrchestratorError;
use crate::paging::{
    DEFERRED_WORK_ITEM_TYPES, THREAD_HISTORY_CURSOR_MAX_LENGTH,
    THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT, THREAD_HISTORY_MAX_ENCODED_BYTES,
    THREAD_HISTORY_MAX_ITEMS, THREAD_HISTORY_MAX_TURN_ITEMS, THREAD_HISTORY_MAX_USER_TURNS,
};
use crate::projection::ProjectedTurnItem;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadHistoryCursor {
    pub v: u8,
    pub seq: u64,
    pub st: String,
    pub si: String,
    pub p: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inclusive: Option<bool>,
}

/// Encodes `{v:1,seq,st,si,p,inclusive?}` as base64url (no padding) matching `threadHistoryPaging.ts:148-167`.
pub fn encode_thread_history_cursor(
    cursor: &ThreadHistoryCursor,
) -> Result<String, OrchestratorError> {
    if cursor.v != 1 || cursor.st.is_empty() || cursor.si.is_empty() {
        return Err(OrchestratorError::InvalidCursor {
            reason: String::from("cursor requires v=1 and non-empty st/si"),
        });
    }
    let json = serde_json::to_vec(cursor)?;
    let encoded = URL_SAFE_NO_PAD.encode(json);
    if encoded.len() > THREAD_HISTORY_CURSOR_MAX_LENGTH {
        return Err(OrchestratorError::InvalidCursor {
            reason: format!(
                "encoded cursor length {} exceeds max {}",
                encoded.len(),
                THREAD_HISTORY_CURSOR_MAX_LENGTH
            ),
        });
    }
    Ok(encoded)
}

/// Decodes and validates a base64url history cursor (`<= 4096` chars).
pub fn decode_thread_history_cursor(raw: &str) -> Result<ThreadHistoryCursor, OrchestratorError> {
    if raw.is_empty() || raw.len() > THREAD_HISTORY_CURSOR_MAX_LENGTH {
        return Err(OrchestratorError::InvalidCursor {
            reason: String::from("cursor length out of bounds"),
        });
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| OrchestratorError::InvalidCursor {
            reason: String::from("invalid base64url encoding"),
        })?;
    let parsed: ThreadHistoryCursor =
        serde_json::from_slice(&bytes).map_err(|_| OrchestratorError::InvalidCursor {
            reason: String::from("malformed cursor json"),
        })?;
    if parsed.v != 1 || parsed.st.is_empty() || parsed.si.is_empty() {
        return Err(OrchestratorError::InvalidCursor {
            reason: String::from("invalid cursor version or empty thread/item id"),
        });
    }
    Ok(parsed)
}

fn is_deferrable_work_item(item: &Value) -> bool {
    let status_ok = item.get("status").and_then(Value::as_str) == Some("completed");
    let persistent = item.get("persistentOutput").and_then(Value::as_bool) == Some(true);
    let type_ok = item
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| DEFERRED_WORK_ITEM_TYPES.contains(&t));
    status_ok && !persistent && type_ok
}

fn is_blocked_run_indicator(item: &Value) -> bool {
    let item_type = item.get("type").and_then(Value::as_str);
    if matches!(item_type, Some("run_interrupt_request" | "run_interrupt_result")) {
        return true;
    }
    if item_type == Some("error")
        && item.get("status").and_then(Value::as_str) == Some("failed")
        && item.get("parentItemId").is_none_or(Value::is_null)
    {
        return true;
    }
    if item.get("blocked").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    matches!(
        item.get("runStatus").and_then(Value::as_str),
        Some("blocked" | "interrupted" | "failed")
    )
}

fn is_unblocked_completed_run(item: &Value, blocked_runs: &HashSet<&str>) -> bool {
    let Some(run_id) = item.get("runId").and_then(Value::as_str) else {
        return false;
    };
    if run_id.is_empty() || blocked_runs.contains(run_id) {
        return false;
    }
    let attempt_status = item.get("attemptStatus").and_then(Value::as_str);
    if attempt_status == Some("superseded") {
        return true;
    }
    let run_status = item.get("runStatus").and_then(Value::as_str);
    run_status == Some("completed")
        && matches!(attempt_status, None | Some("completed" | "superseded"))
}

/// Folds contiguous runs of `> THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT` (150) completed,
/// non-persistent deferrable work items in completed/superseded runs onto the first item
/// with `deferredWork: { cursor (inclusive), itemCount, lastOrdinal }`.
pub fn fold_deferred_work_groups(
    rows: &[ProjectedTurnItem],
    snapshot_sequence: u64,
) -> Result<Vec<ProjectedTurnItem>, OrchestratorError> {
    let blocked_runs: HashSet<&str> = rows
        .iter()
        .filter_map(|r| {
            let run_id = r.item.get("runId").and_then(Value::as_str)?;
            is_blocked_run_indicator(&r.item).then_some(run_id)
        })
        .collect();
    let mut out = Vec::with_capacity(rows.len());
    let mut idx = 0usize;
    while idx < rows.len() {
        let row = &rows[idx];
        let run_id = row.item.get("runId").and_then(Value::as_str);
        let attempt_id = row.item.get("attemptId").and_then(Value::as_str);
        if is_deferrable_work_item(&row.item) && is_unblocked_completed_run(&row.item, &blocked_runs)
        {
            let mut end = idx + 1;
            while end < rows.len() {
                let cand = &rows[end];
                let same_thread = cand.source_thread_id == row.source_thread_id;
                let same_run = cand.item.get("runId").and_then(Value::as_str) == run_id;
                let same_attempt = cand.item.get("attemptId").and_then(Value::as_str) == attempt_id;
                if same_thread
                    && same_run
                    && same_attempt
                    && is_deferrable_work_item(&cand.item)
                    && is_unblocked_completed_run(&cand.item, &blocked_runs)
                {
                    end += 1;
                } else {
                    break;
                }
            }
            let group_len = end - idx;
            if group_len > THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT {
                let last_row = &rows[end - 1];
                let cursor = encode_thread_history_cursor(&ThreadHistoryCursor {
                    v: 1,
                    seq: snapshot_sequence,
                    st: last_row.source_thread_id.clone(),
                    si: last_row.source_item_id.clone(),
                    p: last_row.position,
                    inclusive: Some(true),
                })?;
                let last_ordinal = last_row.item.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
                let mut folded = row.clone();
                if let Some(obj) = folded.item.as_object_mut() {
                    obj.insert(
                        String::from("deferredWork"),
                        json!({ "cursor": cursor, "itemCount": group_len, "lastOrdinal": last_ordinal }),
                    );
                }
                out.push(folded);
                idx = end;
                continue;
            }
        }
        out.push(row.clone());
        idx += 1;
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPagePolicy {
    pub max_user_turns: usize,
    pub max_items: usize,
    pub max_turn_items: usize,
    pub max_encoded_bytes: usize,
    pub bounded_snapshot_mode: bool,
}

impl Default for HistoryPagePolicy {
    fn default() -> Self {
        Self {
            max_user_turns: THREAD_HISTORY_MAX_USER_TURNS,
            max_items: THREAD_HISTORY_MAX_ITEMS,
            max_turn_items: THREAD_HISTORY_MAX_TURN_ITEMS,
            max_encoded_bytes: THREAD_HISTORY_MAX_ENCODED_BYTES,
            bounded_snapshot_mode: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPageResult {
    pub items: Vec<ProjectedTurnItem>,
    pub next_cursor: Option<String>,
    pub has_more_history: bool,
}

/// Selects the newest page within byte/item/turn budgets (charging local rows 2x in bounded
/// snapshot mode) and always admitting at least 1 row so oversized items never deadlock paging.
pub fn select_history_page(
    rows: &[ProjectedTurnItem],
    thread_id: &str,
    snapshot_sequence: u64,
    policy: &HistoryPagePolicy,
) -> Result<HistoryPageResult, OrchestratorError> {
    if rows.is_empty() {
        return Ok(HistoryPageResult { items: Vec::new(), next_cursor: None, has_more_history: false });
    }
    let has_user_turn = rows.iter().any(|r| {
        r.item.get("type").and_then(Value::as_str) == Some("user_message")
            && matches!(r.item.get("inputIntent").and_then(Value::as_str), Some("turn_start" | "queued_turn"))
    });
    let item_cap = if has_user_turn { policy.max_turn_items.max(1) } else { policy.max_items.max(1) };
    let mut selected_rev: Vec<ProjectedTurnItem> = Vec::new();
    let mut bytes_used = 0usize;
    let mut user_turns = 0usize;

    for row in rows.iter().rev() {
        let item_bytes = serde_json::to_vec(&row.item).map(|b| b.len()).unwrap_or(0);
        let is_local = row.visibility == "local" || row.source_thread_id == thread_id;
        let row_cost = if policy.bounded_snapshot_mode && is_local {
            item_bytes.saturating_mul(2).saturating_add(96)
        } else {
            item_bytes.saturating_add(96)
        };
        let is_turn_start = row.item.get("type").and_then(Value::as_str) == Some("user_message")
            && matches!(row.item.get("inputIntent").and_then(Value::as_str), Some("turn_start" | "queued_turn"));
        if !selected_rev.is_empty()
            && (selected_rev.len() >= item_cap
                || bytes_used.saturating_add(row_cost) > policy.max_encoded_bytes
                || (is_turn_start && user_turns >= policy.max_user_turns))
        {
            break;
        }
        bytes_used = bytes_used.saturating_add(row_cost);
        if is_turn_start {
            user_turns += 1;
        }
        selected_rev.push(row.clone());
    }
    selected_rev.reverse();
    let has_more_history = selected_rev.len() < rows.len();
    let next_cursor = if has_more_history
        && let Some(first) = selected_rev.first()
    {
        Some(encode_thread_history_cursor(&ThreadHistoryCursor {
            v: 1, seq: snapshot_sequence, st: first.source_thread_id.clone(), si: first.source_item_id.clone(), p: first.position, inclusive: None,
        })?)
    } else {
        None
    };
    Ok(HistoryPageResult { items: selected_rev, next_cursor, has_more_history })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::fold_deferred_work_groups;
    use crate::paging::THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT;
    use crate::projection::ProjectedTurnItem;

    fn work_row(i: usize, item: serde_json::Value) -> ProjectedTurnItem {
        ProjectedTurnItem {
            position: i,
            visibility: String::from("local"),
            source_thread_id: String::from("t1"),
            source_item_id: format!("w-{i}"),
            item,
        }
    }

    #[test]
    fn does_not_fold_active_attempt_or_blocked_runs() -> Result<(), Box<dyn std::error::Error>> {
        let count = THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT + 2;

        // Active attemptStatus prevents folding even if runStatus says completed.
        let active_attempt: Vec<ProjectedTurnItem> = (0..count)
            .map(|i| {
                work_row(
                    i,
                    json!({
                        "id": format!("w-{i}"),
                        "type": "command_execution",
                        "status": "completed",
                        "runId": "r-active",
                        "runStatus": "completed",
                        "attemptStatus": "running",
                        "ordinal": i
                    }),
                )
            })
            .collect();
        assert_eq!(fold_deferred_work_groups(&active_attempt, 1)?.len(), count);

        // Blocked run (run_interrupt_request) prevents folding completed items in the same run.
        let mut blocked_run: Vec<ProjectedTurnItem> = (0..count)
            .map(|i| {
                work_row(
                    i,
                    json!({
                        "id": format!("w-{i}"),
                        "type": "command_execution",
                        "status": "completed",
                        "runId": "r-blocked",
                        "runStatus": "completed",
                        "ordinal": i
                    }),
                )
            })
            .collect();
        blocked_run.push(work_row(
            count,
            json!({
                "id": "int-1",
                "type": "run_interrupt_request",
                "runId": "r-blocked"
            }),
        ));
        assert_eq!(fold_deferred_work_groups(&blocked_run, 1)?.len(), count + 1);
        blocked_run[count].item = json!({
            "id": "int-1", "type": "run_interrupt_result", "runId": "r-blocked",
            "interruptSource": "parent_cancel", "message": "", "status": "completed"
        });
        let unfolded = fold_deferred_work_groups(&blocked_run, 1)?;
        assert_eq!(unfolded, blocked_run);
        let page = super::select_history_page(&unfolded, "t1", 1, &Default::default())?;
        assert!(page.has_more_history);
        assert_eq!(page.items.last(), blocked_run.last());

        // Superseded attempt folds cleanly even while the run is still running.
        let superseded: Vec<ProjectedTurnItem> = (0..count)
            .map(|i| {
                work_row(
                    i,
                    json!({
                        "id": format!("w-{i}"),
                        "type": "command_execution",
                        "status": "completed",
                        "runId": "r-sup",
                        "runStatus": "running",
                        "attemptId": "att-1",
                        "attemptStatus": "superseded",
                        "ordinal": i
                    }),
                )
            })
            .collect();
        let folded = fold_deferred_work_groups(&superseded, 1)?;
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].item["deferredWork"]["itemCount"], json!(count));
        Ok(())
    }
}
