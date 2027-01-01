//! Keep raw continuations separate from summaries and binary MCP blocks.
use super::*;
use coop_primitives::ThreadId;
use coop_server_runtime::provider_execution::OutputDietStore;

const LIMIT: usize = 24 * 1024;

fn summarize(text: &str, reference: &str, clamped: bool) -> String {
    let head = text.floor_char_boundary(1024);
    let tail = text.ceil_char_boundary(text.len().saturating_sub(1024)).max(head);
    let note = if clamped { ", clamped: true" } else { "" };
    format!(
        "{}\n[{} bytes{note}, #{reference}, call coop_expand_ref with byteOffset=0]\n{}",
        &text[..head], text.len(), &text[tail..]
    )
}

fn fold_fields(diet: &OutputDietStore, owner: &ThreadId, value: &mut Value) {
    match value {
        Value::String(s) if s.len() > LIMIT => {
            let (reference, clamped) = diet.store_snapshot(owner, s);
            *s = summarize(s, &reference, clamped);
        }
        Value::Array(items) => {
            for item in items {
                fold_fields(diet, owner, item);
            }
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                fold_fields(diet, owner, field);
            }
        }
        _ => {}
    }
}

fn image_block(name: &str, data: &mut Value) -> Option<Value> {
    if !matches!(name, "device_screenshot" | "preview_snapshot" | "html_preview") {
        return None;
    }
    let shot = data.get_mut("screenshot")?.as_object_mut()?;
    let mime = shot.get("mimeType")?.as_str()?.to_owned();
    let encoded = shot.remove("data")?;
    Some(json!({"type":"image","mimeType":mime,"data":encoded}))
}

pub(super) fn render(
    diet: &OutputDietStore,
    scope: &McpInvocationScope,
    name: &str,
    mut data: Value,
) -> ResultValue {
    let image = image_block(name, &mut data);
    if let Some(thread) = &scope.thread
        && !matches!(name, "coop_expand_ref" | "coop_thread_read")
    {
        let owner = ThreadId::new(&thread.thread_id).map_err(|_| denied())?;
        if matches!(name, "preview_evaluate" | "ci_logs" | "pull_request_read" | "read_issue" | "coop_web_fetch")
            && !data.is_string()
        {
            let raw = serde_json::to_string(&data)?;
            if raw.len() > LIMIT {
                let (reference, clamped) = diet.store_snapshot(&owner, &raw);
                let mut result = json!({
                    "summary": summarize(&raw, &reference, clamped),
                    "format":"json", "refId":reference, "clamped":clamped,
                    "originalBytes":raw.len()
                });
                for key in ["nextCursor", "nextOffset", "truncated", "commentsTruncated"] {
                    if let Some(cursor) = data.get(key)
                        && (cursor.is_boolean() || cursor.is_number()
                            || cursor.as_str().is_some_and(|s| s.len() <= 1024))
                    {
                        result[key] = cursor.clone();
                    }
                }
                data = result;
            }
        } else {
            fold_fields(diet, &owner, &mut data);
        }
    }
    let mut content = vec![json!({"type":"text","text":serde_json::to_string(&data)?})];
    content.extend(image);
    Ok(json!({"content":content,"structuredContent":data}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use coop_mcp::{McpSessionRegistry, McpSessionRequest};

    #[test]
    fn outbound_images_and_pages_have_no_duplicate_payload() -> Result<(), McpError> {
        let sessions = McpSessionRegistry::new("env", "http://127.0.0.1/mcp");
        let scope = sessions.issue(McpSessionRequest::new("thread", "p")).scope;
        let diet = OutputDietStore::default();
        let large = "x".repeat(30000);
        for name in ["device_screenshot", "preview_snapshot", "html_preview"] {
            let result = render(&diet, &scope, name, json!({
                "screenshot":{"mimeType":"image/png","data":large}
            }))?;
            assert_eq!(result["content"][1]["data"], large);
            assert_eq!(result["content"][1]["type"], "image");
            assert!(result["structuredContent"]["screenshot"].get("data").is_none());
            assert!(result["content"][0]["text"].as_str().is_some_and(|s| s.len() < 128));
        }
        let page = render(&diet, &scope, "coop_expand_ref", json!({"text":large}))?;
        assert_eq!(page["structuredContent"]["text"], large);
        for name in ["preview_evaluate", "ci_logs", "pull_request_read", "read_issue",
            "coop_web_fetch", "coop_thread_search"] {
            let result = render(&diet, &scope, name, json!({"items":[{"text":large}]}))?;
            assert!(result.to_string().len() < LIMIT);
            assert!(result["structuredContent"].to_string().contains("#ref_"));
        }
        Ok(())
    }
}
