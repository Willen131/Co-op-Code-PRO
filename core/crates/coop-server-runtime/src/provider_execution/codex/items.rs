//! Translate native items without using notification method names as tool identities.
use super::super::events::{ToolKind, ToolSpec, ToolStatus};
use serde_json::{Value, json};
use std::collections::HashSet;

fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn status(item: &Value, done: bool) -> ToolStatus {
    match item["status"].as_str() {
        Some("declined" | "cancelled" | "canceled") => ToolStatus::Cancelled,
        Some("interrupted") => ToolStatus::Interrupted,
        Some("failed" | "error") => ToolStatus::Failed,
        _ if item["success"] == false
            || !item["error"].is_null()
            || item["result"]["isError"] == true
            || item["exitCode"].as_i64().is_some_and(|code| code != 0) =>
        {
            ToolStatus::Failed
        }
        Some("completed") => ToolStatus::Completed,
        _ if done => ToolStatus::Completed,
        _ => ToolStatus::Running,
    }
}

fn file_detail(change: &Value) -> Option<Value> {
    let path = text(&change["path"])?;
    let kind = &change["kind"];
    let operation = text(&kind["type"])
        .or_else(|| text(kind))
        .or_else(|| text(&change["operation"]))?;
    let new_path = text(&kind["move_path"]).or_else(|| text(&kind["movePath"]));
    Some(match new_path {
        Some(new_path) => json!({"path":new_path, "oldPath":path, "operation":operation}),
        None => json!({"path":path, "operation":operation}),
    })
}

fn file_change(item: &Value) -> ToolKind {
    let changes = item["changes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let first = changes.first().unwrap_or(&Value::Null);
    ToolKind::FileChange {
        file_name: text(&first["path"])
            .or_else(|| text(&item["fileName"]))
            .map(str::to_owned),
        changes: Some(changes.iter().filter_map(file_detail).collect()),
        diff: first["diff"]
            .as_str()
            .or_else(|| item["diff"].as_str())
            .map(str::to_owned),
    }
}

fn web_result(raw: &Value) -> Option<Value> {
    let mut result = json!({});
    for field in ["title", "url", "snippet"] {
        if let Some(value) = text(&raw[field]) {
            result[field] = json!(value);
        }
    }
    result
        .as_object()
        .is_some_and(|o| !o.is_empty())
        .then_some(result)
}

fn search(item: &Value) -> ToolKind {
    let action = &item["action"];
    let mut seen = HashSet::new();
    let patterns = action["queries"]
        .as_array()
        .into_iter()
        .flatten()
        .chain([
            &action["query"],
            &action["pattern"],
            &action["url"],
            &item["query"],
        ])
        .filter_map(text)
        .filter(|value| seen.insert(*value))
        .map(str::to_owned)
        .collect();
    let results = item["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(web_result)
        .collect();
    ToolKind::WebSearch { patterns, results }
}

fn collaboration_input(item: &Value) -> Option<Value> {
    if let Some(input) = item.get("arguments").filter(|v| !v.is_null()) {
        return Some(input.clone());
    }
    let mut input = serde_json::Map::new();
    for field in ["prompt", "receiverThreadIds", "model", "reasoningEffort"] {
        if let Some(v) = item.get(field).filter(|v| !v.is_null()) {
            input.insert(field.to_owned(), v.clone());
        }
    }
    (!input.is_empty()).then_some(Value::Object(input))
}

pub(super) fn tool(item: &Value, done: bool) -> Option<ToolSpec> {
    let status = status(item, done);
    let kind = match item["type"].as_str()? {
        "commandExecution" => ToolKind::Command {
            input: item["command"].as_str().map(str::to_owned),
            output: item["aggregatedOutput"]
                .as_str()
                .or_else(|| item["output"].as_str())
                .map(str::to_owned),
            exit_code: item["exitCode"].as_i64(),
        },
        "fileChange" => file_change(item),
        "webSearch" => search(item),
        "mcpToolCall" | "dynamicToolCall" | "collabAgentToolCall" => {
            let output = ["error", "result", "contentItems", "agentsStates", "output"]
                .iter()
                .find_map(|key| item.get(*key).filter(|value| !value.is_null()));
            let input = if item["type"] == "collabAgentToolCall" {
                collaboration_input(item)
            } else {
                item.get("arguments").cloned()
            };
            ToolKind::Dynamic {
                name: text(&item["tool"]).map(str::to_owned),
                input,
                output: output.cloned(),
            }
        }
        _ => return None,
    };
    Some(ToolSpec { kind, status })
}

pub(super) fn callback(params: &Value, response: Option<&Value>) -> ToolSpec {
    let status = match response {
        Some(v) if v["success"] == true => ToolStatus::Completed,
        Some(_) => ToolStatus::Failed,
        None => ToolStatus::Running,
    };
    ToolSpec::dynamic(
        status,
        text(&params["tool"]),
        params.get("arguments"),
        response.and_then(|v| v.get("contentItems")),
    )
}
