//! Wire projection slimming, on-demand detail capping, 32-entry LiveBodyDeduper, and 50ms LiveEventCoalescer
//! Zero I/O; idempotent UTF-8 truncation; inherited rows never deduped; coalescer preserves ordering

use coop_primitives::truncate_for_transport;
use serde_json::{Map, Value, json};

use crate::projection::ThreadProjection;
pub use crate::wire_live::{LiveBodyDeduper, LiveEventCoalescer, SequencedLiveEvent};

mod dynamic_input;
mod heal;
#[cfg(test)]
mod tests;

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

mod fields;
pub use fields::{cap_checkpoint_files, command_indicates_failure};

/// Summarizes dynamic JSON values exceeding `MAX_DYNAMIC_VALUE_BYTES` (16 KiB).
pub fn summarize_dynamic_value(value: &Value) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => return value.clone(),
        Value::String(s) if s.len() <= MAX_DYNAMIC_VALUE_BYTES => return value.clone(),
        _ => {}
    }
    let mut prefix = fields::JsonPrefix::default();
    let serialized = match value {
        Value::String(s) => s.as_str(),
        other => {
            if serde_json::to_writer(&mut prefix, other).is_ok() {
                return value.clone();
            }
            prefix.as_str()
        }
    };
    dynamic_summary(serialized)
}

fn dynamic_summary(serialized: &str) -> Value {
    let mut summary = String::new();
    for word in serialized.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("Large tool output")
        .split_whitespace()
    {
        if !summary.is_empty() {
            summary.push(' ');
        }
        summary.extend(word.chars().take(161));
        if summary.chars().count() > 160 {
            let short = summary.chars().take(159).collect::<String>();
            summary = format!("{}…", short.trim_end());
            break;
        }
    }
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

    pub fn project_context_transfer_for_wire(transfer: &Value) -> Value {
        heal::heal_context_transfer(transfer)
    }

    pub fn project_context_handoff_for_wire(handoff: &Value) -> Value {
        heal::heal_context_handoff(handoff)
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
            "handoff" => heal::heal_handoff_turn_item(obj, true),
            "command_execution" => {
                let failed = command_indicates_failure(obj);
                let has_output = obj
                    .get("output")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                let mut out = fields::excluding(obj, &["output"]);
                if failed {
                    out.insert(String::from("outputIndicatesFailure"), Value::Bool(true));
                }
                if has_output {
                    out.insert(String::from("outputOmitted"), Value::Bool(true));
                }
                Value::Object(out)
            }
            "file_change" => {
                let mut out = fields::excluding(obj, &["diffStr", "oldStr", "newStr"]);
                let diff = obj.get("diffStr");
                let is_failed = obj.get("status").and_then(Value::as_str) == Some("failed");
                if is_failed
                    && let Some(Value::String(d)) = diff
                    && !d.trim().is_empty()
                {
                    let (bounded, _) = truncate_for_transport(d, MAX_DETAIL_STRING_BYTES);
                    out.insert(String::from("diffStr"), Value::String(bounded));
                }
                Value::Object(out)
            }
            "subagent" => {
                fields::bounded_fields(obj, &["prompt", "progress", "result"])
            }
            "dynamic_tool" => {
                let mut out = fields::excluding(obj, &["input", "output"]);
                let raw_output = obj.get("output");
                if let Some(input) = obj.get("input") {
                    out.insert(String::from("input"), dynamic_input::project(obj, input));
                }
                if has_dynamic_value(raw_output) {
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
            "handoff" => heal::heal_handoff_turn_item(obj, false),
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
            .map(|row| crate::projection::ProjectedTurnItem {
                position: row.position,
                visibility: row.visibility.clone(),
                source_thread_id: row.source_thread_id.clone(),
                source_item_id: row.source_item_id.clone(),
                item: Self::project_turn_item_for_wire(&row.item),
            })
            .collect();
        next.context_handoffs = projection
            .context_handoffs
            .iter()
            .map(Self::project_context_handoff_for_wire)
            .collect();
        next.context_transfers = projection
            .context_transfers
            .iter()
            .map(Self::project_context_transfer_for_wire)
            .collect();
        next
    }
}

/// Top-level helper mirroring `WireProjection.ts:projectThreadProjectionForWire`.
pub fn project_for_wire(projection: &ThreadProjection) -> ThreadProjection {
    WireProjector::project_for_wire(projection)
}

