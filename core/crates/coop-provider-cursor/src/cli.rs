//! cursor-agent --print --output-format stream-json (without partial output).
use serde_json::Value;
use std::borrow::Cow;

/// Native Cursor slash command equivalent to Co-op Code's `/compact`.
pub const CURSOR_COMPACT_COMMAND: &str = "/compress";

/// Returns `true` when `prompt` invokes `/compact` (bare or with trailing instructions).
pub fn is_compact_command(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    match trimmed.strip_prefix("/compact") {
        Some(rest) => rest.is_empty() || rest.starts_with(char::is_whitespace),
        None => false,
    }
}

/// Translates Co-op Code's `/compact [instructions]` into Cursor's `/compress [instructions]`.
pub fn translate_compact_command(prompt: &str) -> String {
    let trimmed = prompt.trim();
    if let Some(rest) = trimmed.strip_prefix("/compact")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        let tail = rest.trim();
        if tail.is_empty() {
            return CURSOR_COMPACT_COMMAND.to_owned();
        }
        return format!("{CURSOR_COMPACT_COMMAND} {tail}");
    }
    prompt.to_owned()
}

#[derive(Debug, PartialEq)]
pub enum CliEvent<'a> {
    Started(&'a str),
    Text(Cow<'a, str>),
    Completed(&'a str),
    Other,
}

#[derive(Default)]
pub struct CliSession {
    session: Option<String>,
}

/// Cursor CLI wraps each tool type in its own *ToolCall envelope. Completion frames
/// can omit the arguments, so callers merge them by call ID instead of by tool name.
pub struct CliTool<'a> {
    pub id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub input: Option<&'a Value>,
    pub output: Option<&'a Value>,
    pub failed: bool,
    pub completed: bool,
}

impl<'a> CliTool<'a> {
    pub fn decode(frame: &'a Value) -> Option<Self> {
        if frame["type"] != "tool_call" {
            return None;
        }
        let completed = match frame["subtype"].as_str()? {
            "started" => false,
            "completed" | "failed" => true,
            _ => return None,
        };
        let call = frame
            .get("tool_call")
            .or_else(|| frame.get("toolCall"))
            .unwrap_or(frame);
        let nested = call
            .as_object()?
            .iter()
            .find_map(|(key, value)| Some((key.strip_suffix("ToolCall")?, value)));
        let payload = nested.map_or(call, |(_, data)| data);
        let id = [frame, call, payload]
            .into_iter()
            .find_map(|data| {
                ["call_id", "tool_call_id", "callId", "toolCallId"]
                    .iter()
                    .find_map(|key| non_empty_str(&data[*key]))
            })
            .or_else(|| {
                [payload, call, frame]
                    .into_iter()
                    .find_map(|data| non_empty_str(&data["id"]))
            });
        let input = ["args", "input", "arguments"]
            .iter()
            .find_map(|key| payload.get(key).filter(|v| !v.is_null()));
        let name = input
            .and_then(|i| non_empty_str(&i["toolName"]))
            .or_else(|| non_empty_str(&payload["name"]))
            .or_else(|| nested.map(|(name, _)| name))
            .or_else(|| non_empty_str(&call["type"]).filter(|name| *name != "tool_call"))
            .or_else(|| non_empty_str(&frame["tool_name"]));
        let output = [payload, call, frame].into_iter().find_map(|data| {
            ["result", "output", "error"]
                .iter()
                .find_map(|k| data.get(k).filter(|v| !v.is_null()))
        });
        let failed = frame["subtype"] == "failed"
            || !payload["error"].is_null()
            || output.is_some_and(|result| {
                let data = result
                    .get("success")
                    .or_else(|| result.get("value"))
                    .unwrap_or(result);
                result["status"] == "error"
                    || !result["error"].is_null()
                    || result["success"] == false
                    || data["isError"] == true
                    || data["exitCode"].as_i64().is_some_and(|code| code != 0)
            });
        Some(Self {
            id,
            name,
            input,
            output,
            failed,
            completed,
        })
    }

    pub fn todos(&self) -> Option<&'a [Value]> {
        if self.failed
            || !matches!(
                self.name,
                Some("updateTodos" | "updateTodosToolCall" | "todo_write")
            )
        {
            return None;
        }
        self.output
            .and_then(|v| {
                v.pointer("/success/todos")
                    .or_else(|| v.pointer("/value/todos"))
                    .or_else(|| v.get("todos"))
            })
            .or_else(|| self.input?.get("todos"))?
            .as_array()
            .map(Vec::as_slice)
    }
}

fn non_empty_str(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn extract_nested_error(value: &Value) -> Option<String> {
    if let Some(s) = non_empty_str(value) {
        return Some(s.to_owned());
    }
    let obj = value.as_object()?;
    for key in ["message", "error", "detail", "reason"] {
        if let Some(v) = obj.get(key) {
            if let Some(s) = non_empty_str(v) {
                return Some(s.to_owned());
            }
            if let Some(inner) = v.get("message").and_then(non_empty_str) {
                return Some(inner.to_owned());
            }
        }
    }
    None
}

fn extract_cursor_error(frame: &Value) -> String {
    for key in ["error", "result", "message"] {
        if let Some(v) = frame.get(key)
            && !v.is_null()
            && let Some(msg) = extract_nested_error(v)
        {
            return msg;
        }
    }
    if let Some(sub) = non_empty_str(&frame["subtype"]).filter(|s| *s != "success") {
        return format!("Cursor CLI failed ({sub})");
    }
    "Cursor CLI failed".to_owned()
}

fn collect_assistant_text(frame: &Value) -> Option<Cow<'_, str>> {
    let items = frame["message"]["content"].as_array()?;
    let mut parts = items
        .iter()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str());
    let first = parts.next()?;
    let Some(second) = parts.next() else {
        return Some(Cow::Borrowed(first));
    };
    let mut combined = String::with_capacity(first.len() + second.len());
    combined.push_str(first);
    combined.push_str(second);
    for rest in parts {
        combined.push_str(rest);
    }
    Some(Cow::Owned(combined))
}

impl CliSession {
    pub fn decode<'a>(
        &mut self,
        frame: &'a Value,
        resume: Option<&str>,
    ) -> Result<CliEvent<'a>, String> {
        let id = frame
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.starts_with('-') && !s.contains(char::is_control));
        if id.is_some_and(|id| {
            resume.is_some_and(|v| v != id) || self.session.as_deref().is_some_and(|v| v != id)
        }) {
            return Err("Cursor session changed".to_owned());
        }
        if frame["is_error"] == true || frame["type"] == "error" {
            return Err(extract_cursor_error(frame));
        }
        match frame["type"].as_str() {
            Some("system") if frame["subtype"] == "init" && self.session.is_none() => {
                let id = id.ok_or_else(|| "missing Cursor session".to_owned())?;
                self.session = Some(id.to_owned());
                Ok(CliEvent::Started(id))
            }
            Some("assistant") if self.session.is_some() => {
                Ok(collect_assistant_text(frame).map_or(CliEvent::Other, CliEvent::Text))
            }
            Some("result") => {
                if self.session.is_none() || id.is_none() {
                    return Err("unconfirmed Cursor result".to_owned());
                }
                if frame["subtype"] != "success" || frame["is_error"] == true {
                    return Err(extract_cursor_error(frame));
                }
                Ok(CliEvent::Completed(
                    frame["result"].as_str().unwrap_or_default(),
                ))
            }
            Some(_) => Ok(CliEvent::Other),
            None => Err("invalid Cursor event".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn native_calls_retain_ids_and_choose_the_authoritative_todo_result() -> Result<(), &'static str>
    {
        let frame = json!({"type":"tool_call","subtype":"completed","call_id":"t1",
            "tool_call":{"updateTodosToolCall":{"args":{"todos":[{"content":"old"}]},
                "result":{"success":{"todos":[{"content":"new"}]}}}}});
        let tool = CliTool::decode(&frame).ok_or("missing todos")?;
        assert_eq!(tool.id, Some("t1"));
        assert_eq!(tool.name, Some("updateTodos"));
        assert_eq!(
            tool.todos().and_then(|todos| todos.first()),
            Some(&json!({"content":"new"}))
        );
        let frame = json!({"type":"tool_call","subtype":"completed","call_id":"t2",
            "tool_call":{"shellToolCall":{"args":{"command":"check"},
                "result":{"success":{"exitCode":1,"stderr":"failed"}}}}});
        let tool = CliTool::decode(&frame).ok_or("missing shell")?;
        assert!(tool.failed && tool.completed);
        assert_eq!(tool.name, Some("shell"));
        assert_eq!(tool.input, Some(&json!({"command":"check"})));
        assert_eq!(
            tool.output,
            Some(&json!({"success":{"exitCode":1,"stderr":"failed"}}))
        );
        Ok(())
    }

    #[test]
    fn result_requires_matching_initialized_session_and_success() {
        let mut session = CliSession::default();
        let mut result = json!({"type":"result","session_id":"a","subtype":"success","is_error":false,"result":"ok"});
        assert!(session.decode(&result, None).is_err());
        let init = json!({"type":"system","subtype":"init","session_id":"a"});
        assert!(session.decode(&init, Some("b")).is_err());
        assert_eq!(session.decode(&init, Some("a")), Ok(CliEvent::Started("a")));
        assert_eq!(session.decode(&result, None), Ok(CliEvent::Completed("ok")));
        result["session_id"] = json!("b");
        assert!(session.decode(&result, None).is_err());
        result["session_id"] = json!("a");
        result["is_error"] = json!(true);
        assert!(session.decode(&result, None).is_err());
    }

    #[test]
    fn compact_translation_and_cursor_driver_metadata() {
        use coop_provider_core::ProviderDriver;
        assert!(is_compact_command("/compact"));
        assert!(is_compact_command("  /compact  focus on api "));
        assert!(!is_compact_command("/compactly"));
        assert_eq!(translate_compact_command("/compact"), "/compress");
        assert_eq!(
            translate_compact_command("  /compact   keep diff  "),
            "/compress keep diff"
        );
        assert_eq!(translate_compact_command("/compactly"), "/compactly");
        assert_eq!(translate_compact_command("hello"), "hello");

        let driver = crate::CursorDriver::new();
        let meta = driver.metadata();
        assert!(meta.capabilities.threads.can_rollback_thread);
        assert!(meta.capabilities.planning.emits_proposed_plan);
        assert!(meta.capabilities.planning.supports_structured_questions);
        assert!(!meta.supports_usage);
    }

    #[test]
    fn concatenates_all_text_blocks_and_allows_empty_tool_turn_result() {
        let mut session = CliSession::default();
        let init = json!({"type":"system","subtype":"init","session_id":"s1"});
        assert_eq!(session.decode(&init, None), Ok(CliEvent::Started("s1")));

        let multi = json!({
            "type": "assistant",
            "session_id": "s1",
            "message": {
                "content": [
                    {"type": "text", "text": "Part 1. "},
                    {"type": "tool_use", "name": "read"},
                    {"type": "text", "text": "Part 2."}
                ]
            }
        });
        assert_eq!(
            session.decode(&multi, None),
            Ok(CliEvent::Text(Cow::Owned("Part 1. Part 2.".to_owned())))
        );

        let tool_only = json!({
            "type": "result",
            "session_id": "s1",
            "subtype": "success",
            "is_error": false
        });
        assert_eq!(
            session.decode(&tool_only, None),
            Ok(CliEvent::Completed(""))
        );

        let err_frame = json!({
            "type": "result",
            "session_id": "s1",
            "subtype": "error_max_turns",
            "is_error": true,
            "result": "Model quota exceeded"
        });
        assert_eq!(
            session.decode(&err_frame, None),
            Err("Model quota exceeded".to_owned())
        );

        let err_obj = json!({
            "type": "error",
            "session_id": "s1",
            "error": {"message": "Invalid cursor model"}
        });
        assert_eq!(
            session.decode(&err_obj, None),
            Err("Invalid cursor model".to_owned())
        );
    }
}
