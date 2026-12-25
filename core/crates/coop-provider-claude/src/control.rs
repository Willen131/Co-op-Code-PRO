//! JSONL objects exchanged with Claude Code over stdin/stdout.
use coop_provider_core::{ProviderCoreError, ProviderTurnRequest, ResolvedAttachment};
use serde_json::{Value, json};

use crate::multimodal::{build_user_content, build_user_content_for_request};
use crate::{ClaudeProviderError, DRIVER_KIND};

pub const CLAUDE_READ_ONLY_ALLOWED_TOOLS: [&str; 6] =
    ["Read", "Skill", "Glob", "Grep", "WebSearch", "WebFetch"];
pub const CLAUDE_STEER_PRIORITY_NEXT: &str = "next";

pub fn user_frame(content: impl Into<Value>, uuid: Option<&str>) -> Value {
    user_frame_with_priority(content, uuid, None)
}

/// Builds a Claude `user` stdin frame with optional `uuid` and live steering `priority` (`"next"`).
pub fn user_frame_with_priority(
    content: impl Into<Value>,
    uuid: Option<&str>,
    priority: Option<&str>,
) -> Value {
    let mut frame = json!({
        "type": "user",
        "message": { "role": "user", "content": content.into() },
        "parent_tool_use_id": null
    });
    if let Some(priority) = priority.filter(|p| !p.trim().is_empty()) {
        frame["priority"] = priority.into();
    }
    if let Some(uuid) = uuid {
        frame["uuid"] = uuid.into();
    }
    frame
}

/// Builds a live steering `user` frame (`priority: "next"`) that queues after in-flight tool calls.
pub fn steer_user_frame(content: impl Into<Value>, uuid: Option<&str>) -> Value {
    user_frame_with_priority(content, uuid, Some(CLAUDE_STEER_PRIORITY_NEXT))
}

/// Builds a Claude `user` frame from a `ProviderTurnRequest`, including multimodal attachment blocks.
pub fn user_frame_for_request(
    req: &ProviderTurnRequest,
    uuid: Option<&str>,
) -> Result<Value, ClaudeProviderError> {
    let content = build_user_content_for_request(req)?;
    Ok(user_frame(content, uuid))
}

/// Builds a live steering `user` frame (`priority: "next"`) with optional multimodal attachments.
pub fn steer_user_frame_with_attachments(
    prompt: &str,
    attachments: &[ResolvedAttachment],
    uuid: Option<&str>,
) -> Result<Value, ClaudeProviderError> {
    let content = build_user_content(prompt, attachments)?;
    Ok(steer_user_frame(content, uuid))
}

fn request(id: &str, body: Value) -> Value {
    json!({"type":"control_request", "request_id":id, "request":body})
}

pub fn initialize(id: &str, title: Option<&str>) -> Value {
    let mut body = json!({"subtype":"initialize"});
    if let Some(title) = title {
        body["title"] = title.into();
    }
    request(id, body)
}

pub fn mcp_set_servers(id: &str, servers: Value) -> Value {
    request(id, json!({"subtype":"mcp_set_servers","servers":servers}))
}

pub fn set_model(id: &str, model: &str) -> Value {
    request(id, json!({"subtype":"set_model","model":model}))
}

pub fn set_permission_mode(id: &str, mode: &str) -> Value {
    request(id, json!({"subtype":"set_permission_mode","mode":mode}))
}

pub fn interrupt(id: &str) -> Value {
    request(id, json!({"subtype":"interrupt"}))
}

pub fn stop_task(id: &str, task_id: &str) -> Value {
    request(id, json!({"subtype":"stop_task","task_id":task_id}))
}

pub fn get_usage(id: &str) -> Value {
    request(id, json!({"subtype":"get_usage"}))
}

pub(crate) fn malformed(reason: &str) -> ProviderCoreError {
    ProviderCoreError::MalformedFrame {
        driver: DRIVER_KIND.into(),
        reason: reason.into(),
    }
}

pub(crate) fn required<'a>(object: &'a Value, key: &str) -> Result<&'a str, ProviderCoreError> {
    object[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| malformed(&format!("missing or invalid {key}")))
}

/// The read-only policy overrides an explicit approval.
pub fn can_use_tool_response(
    frame: &Value,
    read_only: bool,
    allow: bool,
) -> Result<Value, ProviderCoreError> {
    let id = required(frame, "request_id")?;
    let body = &frame["request"];
    if frame["type"] != "control_request" || body["subtype"] != "can_use_tool" {
        return Err(malformed("expected can_use_tool"));
    }
    let tool = required(body, "tool_name")?;
    let blocked = read_only && !CLAUDE_READ_ONLY_ALLOWED_TOOLS.contains(&tool);
    let decision = if blocked {
        json!({"behavior":"deny","message":"Tool disabled in read-only mode."})
    } else if !allow {
        json!({"behavior":"deny","message":"User denied this tool request."})
    } else {
        if !body["input"].is_object() {
            return Err(malformed("invalid tool input"));
        }
        json!({"behavior":"allow","updatedInput":body["input"]})
    };
    Ok(json!({"type":"control_response","response":{
        "subtype":"success","request_id":id,"response":decision
    }}))
}
