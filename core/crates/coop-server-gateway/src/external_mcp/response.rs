//! Keep one logical page for both text-only and structured MCP clients.
use super::{McpError, ResultValue, Value, json};
use crate::provider_option_sanitizer::public::budget_models_to;

// The remaining KiB covers JSON-RPC and a maximally escaped 128-byte request ID.
const LIMIT: usize = 30 * 1024;
const WRAPPER: usize = r#"{"content":[{"type":"text","text":""}],"structuredContent":}"#.len();
// Each byte of compact JSON costs at most one byte in the value and two in the
// string. Use this bound for fair partitioning, then check the exact envelope.
pub(super) const SAFE_JSON_BYTES: usize = (LIMIT - WRAPPER) / 3;

fn fits_raw(raw: &str) -> bool {
    // serde_json has already escaped the control bytes on the first pass.
    raw.len() <= (LIMIT - WRAPPER) / 2
        && 2 * raw.len() + WRAPPER + raw.bytes().filter(|b| matches!(b, b'"' | b'\\')).count()
            <= LIMIT
}

pub(super) fn fits(data: &Value) -> Result<bool, McpError> {
    Ok(fits_raw(&serde_json::to_string(data)?))
}

fn truncate_list(data: &mut Value, key: &str, budget: usize) -> Result<(), McpError> {
    let Some(rows) = data.get_mut(key).and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let mut remaining = budget;
    for (i, row) in rows.iter().enumerate() {
        let size = serde_json::to_vec(row)?.len() + 1;
        if size > remaining {
            rows.truncate(i);
            data["truncated"] = json!(true);
            break;
        }
        remaining -= size;
    }
    Ok(())
}

pub(super) fn encoded_prefix(text: &str, mut remaining: usize) -> usize {
    let mut end = 0;
    for ch in text.chars() {
        let cost = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{0008}' | '\u{000c}' => 2,
            '\0'..='\u{001f}' => 6,
            _ => ch.len_utf8(),
        };
        let Some(left) = remaining.checked_sub(cost) else {
            break;
        };
        remaining = left;
        end += ch.len_utf8();
    }
    end
}

fn trim_page(data: &mut Value, key: &str) -> Result<(), McpError> {
    let Some(Value::String(mut text)) = data.get_mut(key).map(Value::take) else {
        return Ok(());
    };
    data[key] = json!("");
    data["truncated"] = json!(true);
    let base = serde_json::to_vec(data)?.len();
    // Reserve space for a formerly null continuation or a larger line number.
    let mut end = encoded_prefix(&text, SAFE_JSON_BYTES.saturating_sub(base + 32));
    if end < text.len() {
        if key == "content"
            && let Some(start) = data["startLine"].as_u64()
        {
            end = text[..end].rfind('\n').unwrap_or(end);
            data["endLine"] = json!(
                start
                    .saturating_add(text[..end].lines().count() as u64)
                    .saturating_sub(1)
            );
        } else if let Some(offset) = data["offset"].as_u64() {
            data["nextOffset"] = json!(offset.saturating_add(end as u64));
            if data.get("hasMore").is_some() {
                data["hasMore"] = json!(true);
            }
        }
        text.truncate(end);
    }
    data[key] = Value::String(text);
    Ok(())
}

fn reduce(data: &mut Value) -> Result<(), McpError> {
    for key in [
        "subagents",
        "projects",
        "presets",
        "entries",
        "matches",
        "pendingApprovals",
        "files",
    ] {
        if data[key].is_array() {
            truncate_list(data, key, 4600)?;
            if fits(data)? {
                return Ok(());
            }
        }
    }
    let bytes = serde_json::to_vec(data)?.len();
    if budget_models_to(data, bytes, "coop_list_capabilities", SAFE_JSON_BYTES) {
        data["truncated"] = json!(true);
    }
    for key in ["diff", "text", "content"] {
        if data[key].is_string() && !fits(data)? {
            trim_page(data, key)?;
        }
    }
    if data["plan"].is_object() && !fits(data)? {
        for key in [
            "checkpoints",
            "recentErrors",
            "recentRuns",
            "assistantSummary",
            "pendingPrompts",
        ] {
            if data.get(key).is_some() {
                data[key].take();
                data["truncated"] = json!(true);
                if fits(data)? {
                    return Ok(());
                }
            }
        }
        let mut slim = json!({"threadId":data["threadId"],"status":data["status"],
            "sequence":data["sequence"],"plan":data["plan"],"truncated":true,
            "nextOffset":data["offset"]});
        if !fits(&slim)? {
            truncate_list(&mut slim["plan"], "steps", 8500)?;
        }
        *data = slim;
    }
    Ok(())
}

pub(super) fn render(mut data: Value) -> ResultValue {
    let mut raw = serde_json::to_string(&data)?;
    if !fits_raw(&raw) {
        let original_bytes = raw.len();
        reduce(&mut data)?;
        raw = serde_json::to_string(&data)?;
        if !fits_raw(&raw) {
            let mut compact = json!({"truncated":true,"originalBytes":original_bytes});
            for key in [
                "threadId",
                "runId",
                "commandId",
                "dietRef",
                "status",
                "requestId",
                "sequence",
                "nextOffset",
                "nextAfterSequence",
                "pendingUserMessages",
            ] {
                if let Some(field) = data.get(key)
                    && serde_json::to_vec(field)?.len() <= 512
                {
                    compact[key] = field.clone();
                }
            }
            let end = raw.floor_char_boundary(1800);
            compact["summary"] = json!(&raw[..end]);
            data = compact;
            raw = serde_json::to_string(&data)?;
        }
    }
    let mut result = json!({"content":[{"type":"text","text":raw}]});
    result["structuredContent"] = data;
    Ok(result)
}
