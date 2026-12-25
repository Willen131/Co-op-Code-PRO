//! @layer L2
//! @purpose Unattended hold release & commit 59b088b1 subagent empty-result diagnostic finalization
//! @invariants Zero I/O; releases only non-user or scheduled holds; diagnostic caps 80/240/360
//! @public-surface SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES, SubagentRunOutcome, SubagentFinalizationResult, release_unattended_holds, is_completed_run_failure_item, summarize_completed_run_failure, finalize_app_owned_subagent

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::projection::ThreadProjection;

pub const SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES: [&str; 7] = [
    "command_execution",
    "dynamic_tool",
    "file_change",
    "file_search",
    "web_search",
    "approval_request",
    "error",
];

pub const MAX_DIAGNOSTIC_NAME_LENGTH: usize = 80;
pub const MAX_DIAGNOSTIC_REASON_LENGTH: usize = 240;
pub const MAX_DIAGNOSTIC_SUMMARY_LENGTH: usize = 360;

/// Returns IDs of held queued runs whose `queueHeld` should be released (`Orchestrator.ts:3452-3494`).
/// Releases ONLY runs whose message has `createdBy != "user" || scheduledTaskId.is_some()`
/// when `completed_run_id` is the latest executed run, has no `run_interrupt_request`, and
/// `worktree_setup_pending` is false.
pub fn release_unattended_holds(
    projection: &ThreadProjection,
    completed_run_id: &str,
    worktree_setup_pending: bool,
) -> Vec<String> {
    if worktree_setup_pending {
        return Vec::new();
    }

    let held_runs: Vec<&Value> = projection
        .runs
        .iter()
        .filter(|run| {
            run.get("queueHeld").and_then(Value::as_bool) == Some(true)
                && run.get("status").and_then(Value::as_str) == Some("queued")
        })
        .collect();
    if held_runs.is_empty() {
        return Vec::new();
    }

    let latest_executed_id = projection
        .runs
        .iter()
        .filter(|run| {
            run.get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "queued" && s != "preparing")
        })
        .max_by_key(|run| run.get("ordinal").and_then(Value::as_i64).unwrap_or(0))
        .and_then(|run| run.get("id").and_then(Value::as_str));

    if latest_executed_id != Some(completed_run_id) {
        return Vec::new();
    }

    let has_interrupt_request = projection.turn_items.iter().any(|item| {
        item.get("runId").and_then(Value::as_str) == Some(completed_run_id)
            && item.get("type").and_then(Value::as_str) == Some("run_interrupt_request")
    });
    if has_interrupt_request {
        return Vec::new();
    }

    let mut releasable = Vec::new();
    for run in held_runs {
        let Some(run_id) = run.get("id").and_then(Value::as_str) else {
            continue;
        };
        let msg_id = run.get("messageId").and_then(Value::as_str);
        let msg = msg_id.and_then(|mid| {
            projection
                .messages
                .iter()
                .find(|m| m.get("id").and_then(Value::as_str) == Some(mid))
        });

        let created_by = msg
            .and_then(|m| m.get("createdBy").and_then(Value::as_str))
            .or_else(|| run.get("createdBy").and_then(Value::as_str))
            .unwrap_or("user");
        let scheduled_task_id = msg
            .and_then(|m| m.get("scheduledTaskId").and_then(Value::as_str))
            .or_else(|| run.get("scheduledTaskId").and_then(Value::as_str));

        if created_by != "user" || scheduled_task_id.is_some() {
            releasable.push(run_id.to_owned());
        }
    }
    releasable
}

fn clip_text(value: &str, max_chars: usize) -> String {
    let char_count = value.chars().count();
    if char_count <= max_chars {
        return value.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let prefix: String = value.chars().take(keep).collect();
    format!("{prefix}...")
}

fn compact_text(value: Option<&str>, max_chars: usize) -> Option<String> {
    let raw = value?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(clip_text(&collapsed, max_chars))
    }
}

fn extract_unknown_reason(value: Option<&Value>) -> Option<String> {
    let val = value?;
    if let Some(s) = val.as_str() {
        return compact_text(Some(s), MAX_DIAGNOSTIC_REASON_LENGTH);
    }
    if val.is_null() {
        return None;
    }
    if let Some(obj) = val.as_object() {
        for key in ["error", "message", "detail", "reason"] {
            if let Some(s) = obj.get(key).and_then(Value::as_str)
                && let Some(text) = compact_text(Some(s), MAX_DIAGNOSTIC_REASON_LENGTH)
            {
                return Some(text);
            }
        }
    }
    serde_json::to_string(val)
        .ok()
        .and_then(|s| compact_text(Some(&s), MAX_DIAGNOSTIC_REASON_LENGTH))
}

/// Exact port of `subagentProjection.ts:265-286` (`59b088b1`).
pub fn is_completed_run_failure_item(item: &Value) -> bool {
    let Some(item_type) = item.get("type").and_then(Value::as_str) else {
        return false;
    };
    let status = item.get("status").and_then(Value::as_str).unwrap_or("");
    match item_type {
        "command_execution" => {
            let nonzero_exit = item
                .get("exitCode")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0);
            let output_failed = item
                .get("outputIndicatesFailure")
                .and_then(Value::as_bool)
                == Some(true);
            status == "failed" || (status == "completed" && (nonzero_exit || output_failed))
        }
        "dynamic_tool" | "file_change" | "file_search" | "web_search" | "error" => {
            status == "failed"
        }
        "approval_request" => matches!(status, "cancelled" | "failed" | "interrupted"),
        _ => false,
    }
}

fn format_diagnostic_label(item_type: &str, raw_name: Option<&str>) -> String {
    match compact_text(raw_name, MAX_DIAGNOSTIC_NAME_LENGTH) {
        Some(name) => format!("{item_type} ({name})"),
        None => item_type.to_owned(),
    }
}

/// Exact port of `subagentProjection.ts:293-354` (`59b088b1`).
pub fn summarize_completed_run_failure(item: &Value) -> Option<String> {
    if !is_completed_run_failure_item(item) {
        return None;
    }
    let item_type = item.get("type").and_then(Value::as_str)?;
    let title = item.get("title").and_then(Value::as_str);
    let (label, reason) = match item_type {
        "command_execution" => {
            let lbl = format_diagnostic_label(item_type, item.get("input").and_then(Value::as_str));
            let output = compact_text(
                item.get("output").and_then(Value::as_str),
                MAX_DIAGNOSTIC_REASON_LENGTH,
            );
            let exit = item
                .get("exitCode")
                .and_then(Value::as_i64)
                .filter(|&c| c != 0)
                .map(|c| format!("exit code {c}"));
            let omitted = item.get("outputOmitted").and_then(Value::as_bool) == Some(true);
            let r = match (exit, output) {
                (Some(e), Some(o)) => format!("{e}: {o}"),
                (Some(e), None) => e,
                (None, Some(o)) => o,
                (None, None) => {
                    if omitted {
                        String::from("output omitted")
                    } else {
                        compact_text(title, MAX_DIAGNOSTIC_REASON_LENGTH)
                            .unwrap_or_else(|| String::from("failed"))
                    }
                }
            };
            (lbl, r)
        }
        "dynamic_tool" => {
            let name = item.get("toolName").and_then(Value::as_str).or(title);
            let lbl = format_diagnostic_label(item_type, name);
            let omitted = item.get("outputOmitted").and_then(Value::as_bool) == Some(true);
            let r = extract_unknown_reason(item.get("output"))
                .or_else(|| {
                    if omitted {
                        Some(String::from("output omitted"))
                    } else {
                        compact_text(title, MAX_DIAGNOSTIC_REASON_LENGTH)
                    }
                })
                .unwrap_or_else(|| String::from("failed"));
            (lbl, r)
        }
        "file_change" => (
            format_diagnostic_label(item_type, item.get("fileName").and_then(Value::as_str)),
            compact_text(title, MAX_DIAGNOSTIC_REASON_LENGTH)
                .unwrap_or_else(|| String::from("failed")),
        ),
        "file_search" => (
            format_diagnostic_label(
                item_type,
                item.get("pattern").and_then(Value::as_str).or(title),
            ),
            compact_text(title, MAX_DIAGNOSTIC_REASON_LENGTH)
                .unwrap_or_else(|| String::from("failed")),
        ),
        "web_search" => {
            let patterns = item
                .get("patterns")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty());
            let lbl = format_diagnostic_label(item_type, patterns.as_deref().or(title));
            let r = compact_text(title, MAX_DIAGNOSTIC_REASON_LENGTH)
                .unwrap_or_else(|| String::from("failed"));
            (lbl, r)
        }
        "approval_request" => {
            let lbl = format_diagnostic_label(
                item_type,
                item.get("requestKind").and_then(Value::as_str),
            );
            let r = compact_text(item.get("reason").and_then(Value::as_str), MAX_DIAGNOSTIC_REASON_LENGTH)
                .or_else(|| compact_text(item.get("prompt").and_then(Value::as_str), MAX_DIAGNOSTIC_REASON_LENGTH))
                .or_else(|| compact_text(title, MAX_DIAGNOSTIC_REASON_LENGTH))
                .or_else(|| item.get("status").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| String::from("failed"));
            (lbl, r)
        }
        "error" => {
            let failure = item.get("failure");
            let r = compact_text(
                failure.and_then(|f| f.get("message")).and_then(Value::as_str),
                MAX_DIAGNOSTIC_REASON_LENGTH,
            )
            .or_else(|| {
                compact_text(
                    failure.and_then(|f| f.get("code")).and_then(Value::as_str),
                    MAX_DIAGNOSTIC_REASON_LENGTH,
                )
            })
            .or_else(|| {
                failure
                    .and_then(|f| f.get("class"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| String::from("failed"));
            (item_type.to_owned(), r)
        }
        _ => return None,
    };
    let bounded_reason = clip_text(&reason, MAX_DIAGNOSTIC_REASON_LENGTH);
    Some(clip_text(
        &format!("Latest failed item: {label}: {bounded_reason}"),
        MAX_DIAGNOSTIC_SUMMARY_LENGTH,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentRunOutcome {
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentFinalizationResult {
    pub status: SubagentRunOutcome,
    pub result_text: Option<String>,
    pub has_completed_run_failure: bool,
    pub latest_failed_diagnostic: Option<String>,
}

/// Commit `59b088b1` `finalizeAppOwnedSubagent` diagnostic failure inspection (`Orchestrator.ts:15585-15606`).
/// When a child run finishes with `Completed`, merges unseen diagnostic turn items
/// (`SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES`) and checks whether a failed
/// item occurred without (or after) any non-empty assistant message.
pub fn finalize_app_owned_subagent(
    projection: &ThreadProjection,
    run_id: &str,
    outcome: SubagentRunOutcome,
    extra_diagnostic_items: &[Value],
) -> SubagentFinalizationResult {
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut run_items: Vec<&Value> = Vec::new();
    for item in &projection.turn_items {
        if item.get("runId").and_then(Value::as_str) == Some(run_id) {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                seen_ids.insert(id.to_owned());
            }
            run_items.push(item);
        }
    }
    if outcome == SubagentRunOutcome::Completed {
        for extra in extra_diagnostic_items {
            if extra.get("runId").and_then(Value::as_str) != Some(run_id) {
                continue;
            }
            let Some(item_type) = extra.get("type").and_then(Value::as_str) else {
                continue;
            };
            if !SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES.contains(&item_type) {
                continue;
            }
            if let Some(id) = extra.get("id").and_then(Value::as_str)
                && !seen_ids.insert(id.to_owned())
            {
                continue;
            }
            run_items.push(extra);
        }
    }

    run_items.sort_by_key(|item| item.get("ordinal").and_then(Value::as_i64).unwrap_or(0));

    let mut latest_assistant: Option<(i64, String)> = None;
    let mut latest_failure: Option<(i64, String)> = None;

    for item in &run_items {
        let ord = item.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
        if item.get("type").and_then(Value::as_str) == Some("assistant_message")
            && let Some(text) = item.get("text").and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            latest_assistant = Some((ord, text.trim().to_owned()));
        }
        if outcome == SubagentRunOutcome::Completed
            && let Some(summary) = summarize_completed_run_failure(item)
        {
            latest_failure = Some((ord, summary));
        }
    }

    if outcome == SubagentRunOutcome::Completed
        && let Some((fail_ord, summary)) = latest_failure
    {
        let assistant_after_failure = latest_assistant
            .as_ref()
            .is_some_and(|(assist_ord, _)| *assist_ord > fail_ord);
        if !assistant_after_failure {
            return SubagentFinalizationResult {
                status: outcome,
                result_text: Some(format!(
                    "Child task completed without an assistant result.\n\n{summary}"
                )),
                has_completed_run_failure: true,
                latest_failed_diagnostic: Some(summary),
            };
        }
    }

    SubagentFinalizationResult {
        status: outcome,
        result_text: latest_assistant.map(|(_, text)| text),
        has_completed_run_failure: false,
        latest_failed_diagnostic: None,
    }
}
