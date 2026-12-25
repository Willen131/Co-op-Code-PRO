//! @layer L2
//! @purpose Wire projection slimming, on-demand detail capping, 32-entry LiveBodyDeduper, and 50ms LiveEventCoalescer
//! @invariants Zero I/O; idempotent UTF-8 truncation; inherited rows never deduped; coalescer preserves ordering
//! @public-surface WireProjector, LiveBodyDeduper, LiveEventCoalescer, MAX_WIRE_CHECKPOINT_FILES, MAX_DETAIL_STRING_BYTES, MAX_DYNAMIC_VALUE_BYTES, MAX_ON_DEMAND_BYTES, LIVE_DEDUPE_MEMORY, COALESCE_WINDOW_MS

use coop_primitives::truncate_for_transport;
use serde_json::{Map, Value, json};

use crate::projection::ThreadProjection;
pub use crate::wire_live::{LiveBodyDeduper, LiveEventCoalescer, SequencedLiveEvent};

pub const MAX_WIRE_CHECKPOINT_FILES: usize = 200;
pub const MAX_DETAIL_STRING_BYTES: usize = 32_768;
pub const MAX_DYNAMIC_VALUE_BYTES: usize = 16_384;
pub const MAX_ON_DEMAND_BYTES: usize = 256 * 1024;
pub const LIVE_DEDUPE_MEMORY: usize = 32;
pub const COALESCE_WINDOW_MS: i64 = 50;
pub const MAX_PENDING_COALESCE_UPDATES: usize = 512;
pub const MAX_TOOL_OUTPUT_IMAGES: usize = 16;

fn truncate_str_field(map: &mut Map<String, Value>, key: &str, max_bytes: usize) {
    if let Some(s) = map.get(key).and_then(Value::as_str) {
        let (bounded, changed) = truncate_for_transport(s, max_bytes);
        if changed {
            map.insert(key.to_owned(), Value::String(bounded));
        }
    }
}

/// Evaluates whether a `command_execution` item indicates failure.
/// Consults output text ONLY when `exitCode` is absent (`WireProjection.ts:180-182`).
pub fn command_indicates_failure(item: &Map<String, Value>) -> bool {
    if item.get("status").and_then(Value::as_str) == Some("failed") {
        return true;
    }
    if let Some(code) = item.get("exitCode").and_then(Value::as_i64) {
        return code != 0;
    }
    if item
        .get("outputIndicatesFailure")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    let Some(output) = item.get("output").and_then(Value::as_str) else {
        return false;
    };
    let lower = output.to_ascii_lowercase();
    lower.contains("command failed")
        || lower.contains("exit code ")
        || lower.contains("fatal:")
        || lower.contains("traceback (most recent call last)")
        || lower.contains("error:")
}

/// Caps `files` at `MAX_WIRE_CHECKPOINT_FILES = 200` and populates `filesTotal`.
pub fn cap_checkpoint_files(value: &Value) -> Value {
    let Some(obj) = value.as_object() else {
        return value.clone();
    };
    if obj.get("filesTotal").is_some_and(|v| !v.is_null()) {
        return value.clone();
    }
    let Some(files) = obj.get("files").and_then(Value::as_array) else {
        return value.clone();
    };
    if files.len() <= MAX_WIRE_CHECKPOINT_FILES {
        return value.clone();
    }
    let mut additions: i64 = 0;
    let mut deletions: i64 = 0;
    for f in files {
        additions += f.get("additions").and_then(Value::as_i64).unwrap_or(0);
        deletions += f.get("deletions").and_then(Value::as_i64).unwrap_or(0);
    }
    let mut out = obj.clone();
    out.insert(
        String::from("files"),
        Value::Array(files[..MAX_WIRE_CHECKPOINT_FILES].to_vec()),
    );
    out.insert(
        String::from("filesTotal"),
        json!({
            "count": files.len(),
            "additions": additions,
            "deletions": deletions,
        }),
    );
    Value::Object(out)
}

/// Summarizes dynamic JSON values exceeding `MAX_DYNAMIC_VALUE_BYTES` (16 KiB).
pub fn summarize_dynamic_value(value: &Value) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => return value.clone(),
        Value::String(s) if s.len() <= MAX_DYNAMIC_VALUE_BYTES => return value.clone(),
        _ => {}
    }
    let serialized = match value {
        Value::String(s) => s.clone(),
        other => match serde_json::to_string(other) {
            Ok(json_str) => {
                if json_str.len() <= MAX_DYNAMIC_VALUE_BYTES {
                    return value.clone();
                }
                json_str
            }
            Err(_) => String::from("Unserializable tool output"),
        },
    };
    let first_line = serialized
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|| String::from("Large tool output"));
    let summary = if first_line.chars().count() <= 160 {
        first_line
    } else {
        let prefix: String = first_line.chars().take(159).collect();
        format!("{}…", prefix.trim_end())
    };
    json!({ "summary": summary, "truncated": true })
}

fn has_dynamic_value(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => !arr.is_empty(),
        Some(Value::Object(obj)) => !obj.is_empty(),
        Some(_) => true,
    }
}

fn omit_tool_output_images(value: &Value, images: &mut Vec<String>) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| omit_tool_output_images(item, images))
                .collect(),
        ),
        Value::Object(obj) => {
            if obj.get("type").and_then(Value::as_str) == Some("image") {
                let mime = obj
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                if images.len() < MAX_TOOL_OUTPUT_IMAGES {
                    images.push(mime.clone());
                }
                return json!({ "type": "image", "mimeType": mime });
            }
            let mut out = Map::with_capacity(obj.len());
            for (k, v) in obj {
                out.insert(k.clone(), omit_tool_output_images(v, images));
            }
            Value::Object(out)
        }
        _ => value.clone(),
    }
}

fn bound_dynamic_on_demand(value: &Value) -> Value {
    if let Value::String(s) = value {
        let (bounded, _) = truncate_for_transport(s, MAX_ON_DEMAND_BYTES);
        return Value::String(bounded);
    }
    match serde_json::to_string(value) {
        Ok(json_str) if json_str.len() <= MAX_ON_DEMAND_BYTES => value.clone(),
        Ok(json_str) => {
            let (bounded, _) = truncate_for_transport(&json_str, MAX_ON_DEMAND_BYTES);
            Value::String(bounded)
        }
        Err(_) => Value::String(String::from("Unserializable tool value")),
    }
}

pub struct WireProjector;

impl WireProjector {
    /// Bounds stored `file_change` diffs to 32 KiB before persistence (`WireProjection.ts:56-68`).
    pub fn bound_file_change_for_storage(item: &Value) -> Value {
        let Some(obj) = item.as_object() else {
            return item.clone();
        };
        if obj.get("type").and_then(Value::as_str) != Some("file_change") {
            return item.clone();
        }
        let mut out = obj.clone();
        for key in ["diffStr", "oldStr", "newStr"] {
            truncate_str_field(&mut out, key, MAX_DETAIL_STRING_BYTES);
        }
        Value::Object(out)
    }

    pub fn project_context_handoff_for_wire(handoff: &Value) -> Value {
        let Some(obj) = handoff.as_object() else {
            return handoff.clone();
        };
        let mut out = obj.clone();
        out.remove("history");
        out.remove("delivery");
        out.insert(String::from("summaryText"), Value::String(String::new()));
        Value::Object(out)
    }

    pub fn project_turn_item_for_wire(item: &Value) -> Value {
        let Some(obj) = item.as_object() else {
            return item.clone();
        };
        let Some(item_type) = obj.get("type").and_then(Value::as_str) else {
            return item.clone();
        };
        match item_type {
            "checkpoint" => cap_checkpoint_files(item),
            "handoff" => {
                let mut out = obj.clone();
                out.remove("summary");
                Value::Object(out)
            }
            "command_execution" => {
                let failed = command_indicates_failure(obj);
                let has_output = obj
                    .get("output")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                let mut out = obj.clone();
                out.remove("output");
                if failed {
                    out.insert(String::from("outputIndicatesFailure"), Value::Bool(true));
                }
                if has_output {
                    out.insert(String::from("outputOmitted"), Value::Bool(true));
                }
                Value::Object(out)
            }
            "file_change" => {
                let mut out = obj.clone();
                let diff = out.remove("diffStr");
                out.remove("oldStr");
                out.remove("newStr");
                let is_failed = obj.get("status").and_then(Value::as_str) == Some("failed");
                if is_failed
                    && let Some(Value::String(d)) = diff
                    && !d.trim().is_empty()
                {
                    let (bounded, _) = truncate_for_transport(&d, MAX_DETAIL_STRING_BYTES);
                    out.insert(String::from("diffStr"), Value::String(bounded));
                }
                Value::Object(out)
            }
            "subagent" => {
                let mut out = obj.clone();
                for key in ["prompt", "progress", "result"] {
                    truncate_str_field(&mut out, key, MAX_DETAIL_STRING_BYTES);
                }
                Value::Object(out)
            }
            "dynamic_tool" => {
                let mut out = obj.clone();
                let raw_output = out.remove("output");
                if let Some(input) = out.get("input") {
                    out.insert(String::from("input"), summarize_dynamic_value(input));
                }
                if has_dynamic_value(raw_output.as_ref()) {
                    out.insert(String::from("outputOmitted"), Value::Bool(true));
                }
                Value::Object(out)
            }
            _ => item.clone(),
        }
    }
}

impl WireProjector {
    /// On-demand turn-item detail cap (`MAX_ON_DEMAND_BYTES = 256 KiB`).
    pub fn project_turn_item_for_detail(item: &Value) -> Value {
        let Some(obj) = item.as_object() else {
            return item.clone();
        };
        let Some(item_type) = obj.get("type").and_then(Value::as_str) else {
            return item.clone();
        };
        match item_type {
            "command_execution" => {
                let mut out = obj.clone();
                truncate_str_field(&mut out, "input", MAX_ON_DEMAND_BYTES);
                truncate_str_field(&mut out, "output", MAX_ON_DEMAND_BYTES);
                Value::Object(out)
            }
            "dynamic_tool" => {
                let mut out = obj.clone();
                if let Some(input) = out.get("input").cloned() {
                    out.insert(String::from("input"), bound_dynamic_on_demand(&input));
                }
                if let Some(output) = out.get("output").cloned() {
                    let bounded = if let Some(app) = output.get("coopMcpApp").filter(|v| !v.is_null())
                        && let Some(inner) = output.get("result")
                    {
                        let inner_bounded = bound_dynamic_on_demand(inner);
                        if inner_bounded == *inner {
                            json!({ "coopMcpApp": app, "result": inner })
                        } else {
                            let mut images = Vec::new();
                            let omitted = omit_tool_output_images(inner, &mut images);
                            json!({ "coopMcpApp": app, "result": bound_dynamic_on_demand(&omitted) })
                        }
                    } else {
                        let mut images = Vec::new();
                        let omitted = omit_tool_output_images(&output, &mut images);
                        let bounded_val = bound_dynamic_on_demand(&omitted);
                        if bounded_val.is_string() && !omitted.is_string() && !images.is_empty() {
                            let mut parts = vec![json!({ "type": "text", "text": bounded_val })];
                            for mime in images {
                                parts.push(json!({ "type": "image", "mimeType": mime }));
                            }
                            Value::Array(parts)
                        } else {
                            bounded_val
                        }
                    };
                    out.insert(String::from("output"), bounded);
                }
                Value::Object(out)
            }
            "subagent" => {
                let mut out = obj.clone();
                for key in ["prompt", "progress", "result"] {
                    truncate_str_field(&mut out, key, MAX_ON_DEMAND_BYTES);
                }
                Value::Object(out)
            }
            "file_change" => {
                let mut out = obj.clone();
                truncate_str_field(&mut out, "diffStr", MAX_ON_DEMAND_BYTES);
                let has_diff = out
                    .get("diffStr")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if has_diff {
                    out.remove("oldStr");
                    out.remove("newStr");
                } else {
                    truncate_str_field(&mut out, "oldStr", MAX_ON_DEMAND_BYTES);
                    truncate_str_field(&mut out, "newStr", MAX_ON_DEMAND_BYTES);
                }
                Value::Object(out)
            }
            "handoff" => Self::project_turn_item_for_wire(item),
            _ => item.clone(),
        }
    }

    pub fn project_for_wire(projection: &ThreadProjection) -> ThreadProjection {
        let mut next = projection.clone();
        next.checkpoints = projection.checkpoints.iter().map(cap_checkpoint_files).collect();
        next.turn_items = projection
            .turn_items
            .iter()
            .map(Self::project_turn_item_for_wire)
            .collect();
        next.visible_turn_items = projection
            .visible_turn_items
            .iter()
            .map(|row| {
                let mut cloned = row.clone();
                cloned.item = Self::project_turn_item_for_wire(&row.item);
                cloned
            })
            .collect();
        next.context_handoffs = projection
            .context_handoffs
            .iter()
            .map(Self::project_context_handoff_for_wire)
            .collect();
        next
    }
}

/// Top-level helper mirroring `WireProjection.ts:projectThreadProjectionForWire`.
pub fn project_for_wire(projection: &ThreadProjection) -> ThreadProjection {
    WireProjector::project_for_wire(projection)
}

