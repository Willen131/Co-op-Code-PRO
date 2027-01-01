//! JSONL objects exchanged with Claude Code over stdin/stdout.
use coop_provider_core::{ProviderCoreError, ProviderTurnRequest, ResolvedAttachment};
use serde_json::{Value, json};

use crate::multimodal::{build_user_content, build_user_content_for_request};
use crate::{ClaudeProviderError, DRIVER_KIND};

pub const CLAUDE_READ_ONLY_ALLOWED_TOOLS: [&str; 6] =
    ["Read", "Skill", "Glob", "Grep", "WebSearch", "WebFetch"];
pub const CLAUDE_STEER_PRIORITY_NEXT: &str = "next";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractiveTool {
    AskUserQuestion,
    ExitPlanMode,
}

/// Match only built-in names, never a similarly named MCP tool.
pub fn interactive_tool(tool: &str) -> Option<InteractiveTool> {
    if ["ExitPlanMode", "exit_plan_mode", "exit-plan-mode"]
        .iter()
        .any(|name| tool.eq_ignore_ascii_case(name))
    {
        Some(InteractiveTool::ExitPlanMode)
    } else if ["AskUserQuestion", "ask_user_question", "ask-user-question"]
        .iter()
        .any(|name| tool.eq_ignore_ascii_case(name))
    {
        Some(InteractiveTool::AskUserQuestion)
    } else {
        None
    }
}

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

pub fn tool_name(request: &Value) -> Result<&str, ProviderCoreError> {
    match (request.get("tool_name"), request.get("toolName")) {
        (Some(a), Some(b)) if a != b => Err(malformed("conflicting tool names")),
        (None, Some(_)) => required(request, "toolName"),
        _ => required(request, "tool_name"),
    }
}

/// Both the stdin writer and the event stream must defer interactive requests.
pub(crate) fn automatic_response(
    frame: &Value,
    read_only: bool,
) -> Result<Option<Value>, ProviderCoreError> {
    let tool = tool_name(&frame["request"])?;
    if read_only && interactive_tool(tool).is_none() {
        return can_use_tool_response(frame, true, true).map(Some);
    }
    Ok(None)
}

/// Only expose a session grant when its scope and affected tool are unambiguous.
pub fn session_rule(request: &Value) -> Option<&Value> {
    let tool = tool_name(request).ok()?;
    if interactive_tool(tool).is_some() {
        return None;
    }
    let [suggestion] = request["permission_suggestions"].as_array()?.as_slice() else {
        return None;
    };
    let [rule] = suggestion["rules"].as_array()?.as_slice() else {
        return None;
    };
    (suggestion["type"] == "addRules"
        && suggestion["destination"] == "session"
        && suggestion["behavior"] == "allow"
        && rule["toolName"] == tool
        && rule.get("ruleContent").is_none_or(Value::is_string))
    .then_some(rule)
}

pub(crate) fn session_response(frame: &Value) -> Result<Value, ProviderCoreError> {
    let rule = session_rule(&frame["request"]).ok_or_else(|| malformed("invalid session grant"))?;
    let mut response = can_use_tool_response(frame, false, true)?;
    let mut grant = json!({"toolName":rule["toolName"]});
    if let Some(content) = rule["ruleContent"].as_str() {
        grant["ruleContent"] = json!(content);
    }
    response["response"]["response"]["updatedPermissions"] = json!([{
        "type":"addRules","destination":"session","behavior":"allow","rules":[grant]
    }]);
    Ok(response)
}

/// Claude keys the answer map by the displayed question. Reserve all original
/// texts before suffixing repetitions so an existing numbered prompt stays intact.
pub fn question_keys(questions: &[Value]) -> Option<Vec<String>> {
    if !(1..=64).contains(&questions.len()) {
        return None;
    }
    let texts = questions
        .iter()
        .map(|q| {
            q["question"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 8192)
        })
        .collect::<Option<Vec<_>>>()?;
    let mut reserved: std::collections::HashSet<_> =
        texts.iter().copied().map(str::to_owned).collect();
    let mut seen = std::collections::HashSet::new();
    let mut keys = Vec::with_capacity(texts.len());
    for text in texts {
        if seen.insert(text) {
            keys.push(text.to_owned());
            continue;
        }
        let mut n = 2;
        loop {
            let suffix = format!(" ({n})");
            let prefix = &text[..text.floor_char_boundary(8192 - suffix.len())];
            let key = format!("{prefix}{suffix}");
            if reserved.insert(key.clone()) {
                keys.push(key);
                break;
            }
            n += 1;
        }
    }
    Some(keys)
}

// Questions are enabled at launch but never auto-approved as read-only tools.
pub(crate) fn question_response(frame: &Value, answers: Value) -> Result<Value, ProviderCoreError> {
    let input = &frame["request"]["input"];
    let questions = input["questions"]
        .as_array()
        .ok_or_else(|| malformed("missing questions"))?;
    let fields = answers
        .as_object()
        .ok_or_else(|| malformed("invalid answers"))?;
    let keys = question_keys(questions).ok_or_else(|| malformed("invalid questions"))?;
    if interactive_tool(tool_name(&frame["request"])?) != Some(InteractiveTool::AskUserQuestion)
        || questions.len() != fields.len()
        || keys
            .iter()
            .any(|key| !fields.get(key).is_some_and(Value::is_string))
    {
        return Err(malformed("invalid question response"));
    }
    let mut response = can_use_tool_response(frame, false, true)?;
    let updated = &mut response["response"]["response"]["updatedInput"];
    for (index, key) in keys.into_iter().enumerate() {
        updated["questions"][index]["question"] = Value::String(key);
    }
    updated["answers"] = answers;
    Ok(response)
}

/// Explicit plan approval applies only to this tool call. The session retains its read-only ceiling.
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
    let tool = tool_name(body)?;
    let blocked = read_only
        && !CLAUDE_READ_ONLY_ALLOWED_TOOLS.contains(&tool)
        && interactive_tool(tool) != Some(InteractiveTool::ExitPlanMode);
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
