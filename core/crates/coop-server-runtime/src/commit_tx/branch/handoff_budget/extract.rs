//! Extract bounded text representations for the 9 canonical TurnItem kinds in handoff history
//! UTF-8 safe truncation; never inlines dynamic_tool args/results or web_search page bodies

use coop_contracts::InterruptSource;
use serde::Deserialize;
use serde_json::Value;

const CMD_OUTPUT_TAIL_CAP: usize = 2_048;
const WEB_SEARCH_MAX_TERMS: usize = 5;
const WEB_SEARCH_TERM_MAX_BYTES: usize = 300;
const DYNAMIC_TOOL_NAME_MAX_BYTES: usize = 300;

pub(super) fn is_dialogue_kind(kind: &str) -> bool {
    matches!(
        kind,
        "user_message" | "assistant_message" | "proposed_plan" | "error" | "run_interrupt_result"
    )
}

pub(super) fn is_activity_kind(kind: &str) -> bool {
    matches!(
        kind,
        "file_change" | "command_execution" | "dynamic_tool" | "web_search"
    )
}

// Apply only to successfully extracted items. Prompts and diagnostics can explain a
// previous exchange but do not establish that the requested model produced anything.
pub(super) fn is_model_output(kind: &str) -> bool {
    matches!(kind, "assistant_message" | "proposed_plan") || is_activity_kind(kind)
}

pub(super) fn is_non_file_activity_kind(kind: &str) -> bool {
    matches!(kind, "command_execution" | "dynamic_tool" | "web_search")
}

pub(super) fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    if max_bytes <= 3 {
        let cut = s.floor_char_boundary(max_bytes);
        return s[..cut].to_owned();
    }
    let cut = s.floor_char_boundary(max_bytes - 3);
    format!("{}...", &s[..cut])
}

pub(super) fn truncate_command_output_tail(output: &str, cap: usize) -> String {
    if output.len() <= cap {
        return output.to_owned();
    }
    let raw_start = output.len().saturating_sub(cap);
    let start = output.ceil_char_boundary(raw_start);
    format!("...[truncated]\n{}", &output[start..])
}

pub(super) fn extract_file_change_paths(item: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for key in ["paths", "files", "changes"] {
        if let Some(arr) = item.get(key).and_then(Value::as_array) {
            for entry in arr {
                let p = entry
                    .as_str()
                    .or_else(|| entry["path"].as_str())
                    .or_else(|| entry["filePath"].as_str())
                    .or_else(|| entry["fileName"].as_str());
                if let Some(p) = p.map(str::trim).filter(|s| !s.is_empty())
                    && seen.insert(p)
                {
                    paths.push(p.to_owned());
                }
            }
        }
    }
    if paths.is_empty()
        && let Some(p) = item["fileName"]
            .as_str()
            .or_else(|| item["path"].as_str())
            .or_else(|| item["filePath"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        paths.push(p.to_owned());
    }
    paths
}

fn push_search_term(terms: &mut Vec<String>, raw: &str) {
    if terms.len() >= WEB_SEARCH_MAX_TERMS {
        return;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let bounded = truncate_utf8_prefix(trimmed, WEB_SEARCH_TERM_MAX_BYTES);
    if !terms.iter().any(|existing| existing == &bounded) {
        terms.push(bounded);
    }
}

pub(super) fn extract_web_search_terms(item: &Value) -> Vec<String> {
    let mut terms = Vec::new();
    for (arr_key, single_key) in [("patterns", "pattern"), ("queries", "query"), ("urls", "url")] {
        if let Some(arr) = item.get(arr_key).and_then(Value::as_array) {
            for entry in arr {
                if let Some(s) = entry.as_str() {
                    push_search_term(&mut terms, s);
                }
            }
        }
        if let Some(s) = item.get(single_key).and_then(Value::as_str) {
            push_search_term(&mut terms, s);
        }
    }
    if terms.is_empty()
        && let Some(results) = item.get("results").and_then(Value::as_array)
    {
        for entry in results {
            if let Some(url) = entry.get("url").and_then(Value::as_str) {
                push_search_term(&mut terms, url);
            }
        }
    }
    terms
}

pub(super) fn extract_historical_text(
    kind: &str,
    item: &Value,
) -> Option<(&'static str, String, Option<InterruptSource>)> {
    if kind != "run_interrupt_result" {
        return extract_item_text(kind, item).map(|(role, text)| (role, text, None));
    }
    let msg = item["message"]
        .as_str()
        .or_else(|| item["text"].as_str())
        .unwrap_or_default();
    if let Some(label) = item["interruptSource"].as_str()
        && let Ok(source) = InterruptSource::deserialize(&item["interruptSource"])
    {
        let mut text = format!("[interruptSource={label}]");
        if !msg.trim().is_empty() {
            text.push(' ');
            text.push_str(msg);
        }
        return Some(("assistant", text, Some(source)));
    }
    (!msg.trim().is_empty()).then(|| ("assistant", msg.to_owned(), None))
}

pub(super) fn extract_item_text(kind: &str, item: &Value) -> Option<(&'static str, String)> {
    match kind {
        "user_message" => {
            let raw = item["text"].as_str().unwrap_or("");
            let noted = coop_context_diet::with_message_sender_note(raw, item);
            (!noted.trim().is_empty()).then_some(("user", noted))
        }
        "assistant_message" => {
            let text = item["text"].as_str().unwrap_or("");
            (!text.trim().is_empty()).then_some(("assistant", text.to_owned()))
        }
        "command_execution" => {
            let input = item["input"]
                .as_str()
                .or_else(|| item["command"].as_str())
                .or_else(|| item["commandText"].as_str())
                .unwrap_or("")
                .trim();
            let output = item["output"].as_str().unwrap_or("").trim();
            if input.is_empty() && output.is_empty() {
                return None;
            }
            let exit = item["exitCode"]
                .as_i64()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".into());
            let mut body = format!("Command: {input}\nExit code: {exit}");
            if !output.is_empty() {
                body.push('\n');
                body.push_str(&truncate_command_output_tail(output, CMD_OUTPUT_TAIL_CAP));
            }
            Some(("assistant", body))
        }
        "file_change" => {
            let paths = extract_file_change_paths(item);
            (!paths.is_empty()).then(|| ("assistant", format!("File change: {}", paths.join(", "))))
        }
        "proposed_plan" => {
            let md = item["markdown"].as_str().unwrap_or("");
            (!md.trim().is_empty()).then_some(("assistant", md.to_owned()))
        }
        "error" => {
            let msg = item["failure"]["message"]
                .as_str()
                .or_else(|| item["message"].as_str())
                .unwrap_or("");
            (!msg.trim().is_empty()).then_some(("assistant", msg.to_owned()))
        }
        "dynamic_tool" => {
            let name = item["toolName"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| item["title"].as_str().map(str::trim).filter(|s| !s.is_empty()))?;
            let bounded = truncate_utf8_prefix(name, DYNAMIC_TOOL_NAME_MAX_BYTES);
            Some((
                "assistant",
                format!("Tool call: {bounded} (arguments and result not included)"),
            ))
        }
        "web_search" => {
            let terms = extract_web_search_terms(item);
            (!terms.is_empty()).then(|| {
                (
                    "assistant",
                    format!("Web search: {} (results not included)", terms.join(", ")),
                )
            })
        }
        _ => None,
    }
}
