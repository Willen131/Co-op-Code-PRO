//! @layer L2
//! @purpose Exact Rust port of `59b088b1` subagent result projection and diagnostic failure summaries
//! @invariants Zero I/O; preserves exact 80/240/360 diagnostic caps and `has_completed_run_failure` semantics
//! @public-surface SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES, is_completed_run_failure_item, summarize_completed_run_failure, compute_subagent_run_result, resolve_subagent_result_text

use coop_contracts::TurnItem;
pub use coop_contracts::TurnItem as DiagnosticTurnItem;
use coop_primitives::{MessageId, RunId, TurnItemId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Turn item types inspected for failure diagnostics when a completed subagent run has no assistant result.
pub const SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES: &[&str] = &[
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
pub const PROVIDER_STOP_REASON_SIGNAL: &str = "provider-stop-reason";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentRunStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
    RolledBack,
}

impl SubagentRunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
            Self::RolledBack => "rolled_back",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentRunDescriptor {
    pub run_id: RunId,
    pub status: SubagentRunStatus,
    pub requested_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentAssistantMessage {
    pub id: MessageId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub text: String,
    pub updated_at_ms: i64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentRunResult {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_item_id: Option<TurnItemId>,
    pub has_completed_run_failure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Formats a delegated result, prepending a note when the provider ran a different model than requested.
pub fn with_executed_model_note(
    result: &str,
    requested_model: &str,
    executed_model: Option<&str>,
) -> String {
    match executed_model {
        Some(actual) if actual != requested_model => {
            format!("Requested model {requested_model}; the provider reported running {actual}.\n\n{result}")
        }
        _ => result.to_owned(),
    }
}

/// Derives a bounded (<= 72 chars) title for a subagent child thread.
pub fn subagent_thread_title(
    parent_title: &str,
    title: Option<&str>,
    prompt: &str,
    ordinal: usize,
) -> String {
    let detail = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = prompt.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        });
    match detail {
        None => format!("{parent_title} subagent {ordinal}"),
        Some(text) => clip_text(text, 72),
    }
}

fn clip_text(value: &str, max_length: usize) -> String {
    if value.chars().count() <= max_length {
        return value.to_owned();
    }
    let keep = max_length.saturating_sub(3);
    let prefix: String = value.chars().take(keep).collect();
    format!("{prefix}...")
}

fn compact_text(value: Option<&str>, max_length: usize) -> Option<String> {
    let raw = value?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(clip_text(&collapsed, max_length))
    }
}

fn str_field<'a>(item: &'a TurnItem, key: &str) -> Option<&'a str> {
    item.fields().get(key).and_then(Value::as_str)
}

fn bool_field(item: &TurnItem, key: &str) -> Option<bool> {
    item.fields().get(key).and_then(Value::as_bool)
}

fn i64_field(item: &TurnItem, key: &str) -> Option<i64> {
    item.fields().get(key).and_then(Value::as_i64)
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
            if let Some(candidate) = obj.get(key).and_then(Value::as_str)
                && let Some(text) = compact_text(Some(candidate), MAX_DIAGNOSTIC_REASON_LENGTH)
            {
                return Some(text);
            }
        }
    }
    let encoded = serde_json::to_string(val).ok()?;
    compact_text(Some(&encoded), MAX_DIAGNOSTIC_REASON_LENGTH)
}

/// Returns `true` when `item` represents a failed/denied/non-zero diagnostic turn item in a completed run.
pub fn is_completed_run_failure_item(item: &TurnItem) -> bool {
    let status = str_field(item, "status");
    match item {
        TurnItem::CommandExecution { .. } => {
            status == Some("failed")
                || (status == Some("completed")
                    && (i64_field(item, "exitCode").is_some_and(|code| code != 0)
                        || bool_field(item, "outputIndicatesFailure") == Some(true)))
        }
        TurnItem::DynamicTool { .. }
        | TurnItem::FileChange { .. }
        | TurnItem::FileSearch { .. }
        | TurnItem::WebSearch { .. }
        | TurnItem::Error { .. } => status == Some("failed"),
        TurnItem::ApprovalRequest { .. } => {
            matches!(status, Some("cancelled" | "failed" | "interrupted"))
        }
        _ => false,
    }
}

fn format_diagnostic_label(item_type: &str, raw_name: Option<&str>) -> String {
    match compact_text(raw_name, MAX_DIAGNOSTIC_NAME_LENGTH) {
        Some(name) => format!("{item_type} ({name})"),
        None => item_type.to_owned(),
    }
}

/// Formats a bounded single-line summary (`<= 360` chars; name `<= 80`, reason `<= 240`) for a failed diagnostic item.
pub fn summarize_completed_run_failure(item: &TurnItem) -> String {
    let item_type = item.type_tag();
    let (label, reason) = match item {
        TurnItem::CommandExecution { .. } => {
            let label = format_diagnostic_label(item_type, str_field(item, "input"));
            let output = compact_text(str_field(item, "output"), MAX_DIAGNOSTIC_REASON_LENGTH);
            let exit = i64_field(item, "exitCode")
                .filter(|&code| code != 0)
                .map(|code| format!("exit code {code}"));
            let reason = match (exit, output) {
                (Some(ex), Some(out)) => format!("{ex}: {out}"),
                (Some(ex), None) => ex,
                (None, Some(out)) => out,
                (None, None) => {
                    if bool_field(item, "outputOmitted") == Some(true) {
                        String::from("output omitted")
                    } else {
                        compact_text(str_field(item, "title"), MAX_DIAGNOSTIC_REASON_LENGTH)
                            .unwrap_or_else(|| String::from("failed"))
                    }
                }
            };
            (label, reason)
        }
        TurnItem::DynamicTool { .. } => {
            let name = str_field(item, "toolName").or_else(|| str_field(item, "title"));
            let label = format_diagnostic_label(item_type, name);
            let reason = extract_unknown_reason(item.fields().get("output"))
                .or_else(|| {
                    if bool_field(item, "outputOmitted") == Some(true) {
                        Some(String::from("output omitted"))
                    } else {
                        compact_text(str_field(item, "title"), MAX_DIAGNOSTIC_REASON_LENGTH)
                    }
                })
                .unwrap_or_else(|| String::from("failed"));
            (label, reason)
        }
        TurnItem::FileChange { .. } => (
            format_diagnostic_label(item_type, str_field(item, "fileName")),
            compact_text(str_field(item, "title"), MAX_DIAGNOSTIC_REASON_LENGTH)
                .unwrap_or_else(|| String::from("failed")),
        ),
        TurnItem::FileSearch { .. } => {
            let name = str_field(item, "pattern").or_else(|| str_field(item, "title"));
            (
                format_diagnostic_label(item_type, name),
                compact_text(str_field(item, "title"), MAX_DIAGNOSTIC_REASON_LENGTH)
                    .unwrap_or_else(|| String::from("failed")),
            )
        }
        TurnItem::WebSearch { .. } => {
            let joined_patterns = item
                .fields()
                .get("patterns")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty());
            let name = joined_patterns
                .as_deref()
                .or_else(|| str_field(item, "title"));
            (
                format_diagnostic_label(item_type, name),
                compact_text(str_field(item, "title"), MAX_DIAGNOSTIC_REASON_LENGTH)
                    .unwrap_or_else(|| String::from("failed")),
            )
        }
        TurnItem::ApprovalRequest { .. } => {
            let label = format_diagnostic_label(item_type, str_field(item, "requestKind"));
            let reason = compact_text(str_field(item, "reason"), MAX_DIAGNOSTIC_REASON_LENGTH)
                .or_else(|| compact_text(str_field(item, "prompt"), MAX_DIAGNOSTIC_REASON_LENGTH))
                .or_else(|| compact_text(str_field(item, "title"), MAX_DIAGNOSTIC_REASON_LENGTH))
                .unwrap_or_else(|| str_field(item, "status").unwrap_or("failed").to_owned());
            (label, reason)
        }
        TurnItem::Error { .. } => {
            let failure = item.fields().get("failure").and_then(Value::as_object);
            let reason = failure
                .and_then(|f| {
                    compact_text(
                        f.get("message").and_then(Value::as_str),
                        MAX_DIAGNOSTIC_REASON_LENGTH,
                    )
                    .or_else(|| {
                        compact_text(
                            f.get("code").and_then(Value::as_str),
                            MAX_DIAGNOSTIC_REASON_LENGTH,
                        )
                    })
                    .or_else(|| {
                        f.get("class")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                    })
                })
                .unwrap_or_else(|| String::from("failed"));
            (item_type.to_owned(), reason)
        }
        _ => (
            item_type.to_owned(),
            compact_text(str_field(item, "title"), MAX_DIAGNOSTIC_REASON_LENGTH)
                .unwrap_or_else(|| String::from("failed")),
        ),
    };
    let bounded_reason = clip_text(&reason, MAX_DIAGNOSTIC_REASON_LENGTH);
    clip_text(
        &format!("Latest failed item: {label}: {bounded_reason}"),
        MAX_DIAGNOSTIC_SUMMARY_LENGTH,
    )
}

fn item_matches_run(item: &TurnItem, run_id: &RunId) -> bool {
    str_field(item, "runId") == Some(run_id.as_str())
}

fn item_ordinal(item: &TurnItem) -> i64 {
    i64_field(item, "ordinal").unwrap_or(0)
}

/// Both diagnostic slices belong to the same run. The projected copy wins on replay.
pub fn resolve_subagent_result_text(
    primary_text: Option<&str>,
    seen_items: &[DiagnosticTurnItem],
    unseen_items: &[DiagnosticTurnItem],
    provider_stop_reason: Option<&str>,
) -> Option<String> {
    if let Some(text) = primary_text.filter(|text| !text.trim().is_empty()) {
        return Some(text.to_owned());
    }
    let mut ids = std::collections::HashSet::new();
    let failure = seen_items
        .iter()
        .chain(unseen_items)
        .filter(|item| str_field(item, "id").is_none_or(|id| ids.insert(id)))
        .filter(|item| is_completed_run_failure_item(item))
        .max_by_key(|item| item_ordinal(item));
    let notice = provider_stop_reason.map(str::trim).filter(|s| !s.is_empty());
    match (failure.map(summarize_completed_run_failure), notice) {
        (Some(summary), Some(reason)) => Some(format!("{summary}\n\n{reason}")),
        (summary, None) => summary,
        (None, Some(reason)) => Some(reason.to_owned()),
    }
}

fn item_turn_item_id(item: &TurnItem) -> Option<TurnItemId> {
    str_field(item, "id").and_then(|s| TurnItemId::new(s).ok())
}

fn item_message_id(item: &TurnItem) -> Option<MessageId> {
    str_field(item, "messageId").and_then(|s| MessageId::new(s).ok())
}

fn find_stop_notice(run: &SubagentRunDescriptor, turn_items: &[TurnItem]) -> Option<String> {
    if run.status != SubagentRunStatus::Completed {
        return None;
    }
    if let Some(notice) = run.stop_notice.as_deref().filter(|s| !s.trim().is_empty()) {
        return Some(notice.to_owned());
    }
    turn_items
        .iter()
        .find(|item| {
            matches!(item, TurnItem::SystemNotice { .. })
                && item_matches_run(item, &run.run_id)
                && (str_field(item, "signal") == Some(PROVIDER_STOP_REASON_SIGNAL)
                    || str_field(item, "id")
                        .is_some_and(|id| id.contains(PROVIDER_STOP_REASON_SIGNAL)))
        })
        .and_then(|item| str_field(item, "message"))
        .map(ToOwned::to_owned)
}

/// Computes the delegated subagent run outcome, surfacing completed-run diagnostic failures
/// (`has_completed_run_failure: true`) when no later assistant reply exists.
pub fn compute_subagent_run_result(
    run: &SubagentRunDescriptor,
    messages: &[SubagentAssistantMessage],
    turn_items: &[TurnItem],
) -> SubagentRunResult {
    let mut assistant_items: Vec<&TurnItem> = turn_items
        .iter()
        .filter(|item| {
            matches!(item, TurnItem::AssistantMessage { .. })
                && item_matches_run(item, &run.run_id)
                && str_field(item, "text").is_some_and(|t| !t.trim().is_empty())
        })
        .collect();
    assistant_items.sort_by_key(|item| std::cmp::Reverse(item_ordinal(item)));
    let turn_item = assistant_items.first().copied();

    let mut run_messages: Vec<&SubagentAssistantMessage> = messages
        .iter()
        .filter(|m| m.run_id.as_ref() == Some(&run.run_id) && !m.text.trim().is_empty())
        .collect();
    let turn_item_msg_id = turn_item.and_then(item_message_id);
    let message = turn_item_msg_id
        .as_ref()
        .and_then(|id| run_messages.iter().copied().find(|m| &m.id == id))
        .or_else(|| {
            run_messages.sort_by(|a, b| {
                b.updated_at_ms
                    .cmp(&a.updated_at_ms)
                    .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
            });
            run_messages.first().copied()
        });

    let failure = if run.status == SubagentRunStatus::Failed {
        let mut errors: Vec<&TurnItem> = turn_items
            .iter()
            .filter(|item| {
                matches!(item, TurnItem::Error { .. }) && item_matches_run(item, &run.run_id)
            })
            .collect();
        errors.sort_by_key(|item| std::cmp::Reverse(item_ordinal(item)));
        errors.first().copied()
    } else {
        None
    };

    let report_before_failure = failure.and_then(|err_item| {
        let assistant = turn_item?;
        if item_ordinal(assistant) < item_ordinal(err_item) {
            message
                .map(|m| m.text.as_str())
                .or_else(|| str_field(assistant, "text"))
        } else {
            None
        }
    });

    let completed_run_failure = if run.status == SubagentRunStatus::Completed {
        let mut diag_items: Vec<&TurnItem> = turn_items
            .iter()
            .filter(|item| {
                item_matches_run(item, &run.run_id) && is_completed_run_failure_item(item)
            })
            .collect();
        diag_items.sort_by_key(|item| std::cmp::Reverse(item_ordinal(item)));
        diag_items.first().copied()
    } else {
        None
    };

    let completed_run_failure_summary = completed_run_failure.and_then(|diag| {
        let assistant_precedes_or_missing =
            turn_item.is_none_or(|ti| item_ordinal(ti) < item_ordinal(diag));
        assistant_precedes_or_missing.then(|| summarize_completed_run_failure(diag))
    });
    let notice = find_stop_notice(run, turn_items);
    let has_completed_run_failure = completed_run_failure_summary.is_some();

    let raw_text = if let Some(err_item) = failure {
        let err_msg = err_item
            .fields()
            .get("failure")
            .and_then(Value::as_object)
            .and_then(|f| f.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Run failed.");
        match report_before_failure {
            Some(report) => format!(
                "{err_msg}\n\nLast assistant message before the run failed:\n\n{report}"
            ),
            None => err_msg.to_owned(),
        }
    } else if let Some(ref summary) = completed_run_failure_summary {
        let mut parts = vec![
            "Child task completed without an assistant result.",
            summary.as_str(),
        ];
        if let Some(ref n) = notice {
            parts.push(n.as_str());
        }
        parts.join("\n\n")
    } else if let Some(m) = message {
        m.text.clone()
    } else if let Some(ti_text) = turn_item.and_then(|ti| str_field(ti, "text")) {
        ti_text.to_owned()
    } else if run.status == SubagentRunStatus::Completed {
        let mut parts = vec!["Child task completed without an assistant result."];
        if let Some(ref n) = notice {
            parts.push(n.as_str());
        }
        parts.join("\n\n")
    } else {
        format!("Child task ended with status {}.", run.status.as_str())
    };

    let text = with_executed_model_note(
        &raw_text,
        &run.requested_model,
        run.executed_model.as_deref(),
    );
    let message_id = if failure.is_none() && !has_completed_run_failure {
        message
            .map(|m| m.id.clone())
            .or_else(|| turn_item.and_then(item_message_id))
    } else {
        None
    };
    let turn_item_id = if !has_completed_run_failure {
        failure
            .and_then(item_turn_item_id)
            .or_else(|| turn_item.and_then(item_turn_item_id))
    } else {
        None
    };

    SubagentRunResult {
        text,
        message_id,
        turn_item_id,
        has_completed_run_failure,
        notice,
    }
}

#[test]
fn resolve_empty_result_merges_only_new_diagnostics() -> Result<(), serde_json::Error> {
    let item = |id, ordinal, status| {
        serde_json::from_value::<TurnItem>(serde_json::json!({
            "type": "dynamic_tool", "id": id, "ordinal": ordinal, "status": status,
            "toolName": id, "output": "denied"
        }))
    };
    let seen = [item("existing", 9, "completed")?, item("old", 1, "failed")?];
    let extra = [item("existing", 9, "failed")?, item("new", 3, "failed")?];
    let resolve = |primary, reason| resolve_subagent_result_text(primary, &seen, &extra, reason);
    assert_eq!(resolve(Some("answer"), Some("stopped")).as_deref(), Some("answer"));
    assert_eq!(
        resolve(Some(" "), Some(" stopped ")).as_deref(),
        Some("Latest failed item: dynamic_tool (new): denied\n\nstopped")
    );
    assert_eq!(resolve_subagent_result_text(None, &[], &[], Some(" ")), None);
    assert_eq!(resolve_subagent_result_text(None, &[], &[], Some("stop")).as_deref(), Some("stop"));
    Ok(())
}
