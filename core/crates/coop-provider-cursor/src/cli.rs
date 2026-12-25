//! cursor-agent --print --output-format stream-json (without partial output).
use serde_json::Value;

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
    Text(&'a str),
    Completed(&'a str),
    Other,
}

#[derive(Default)]
pub struct CliSession {
    session: Option<String>,
}

impl CliSession {
    pub fn decode<'a>(
        &mut self,
        frame: &'a Value,
        resume: Option<&str>,
    ) -> Result<CliEvent<'a>, &'static str> {
        let id = frame
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.starts_with('-') && !s.contains(char::is_control));
        if id.is_some_and(|id| {
            resume.is_some_and(|v| v != id) || self.session.as_deref().is_some_and(|v| v != id)
        }) {
            return Err("Cursor session changed");
        }
        if frame["is_error"] == true || frame["type"] == "error" {
            return Err("Cursor CLI failed");
        }
        match frame["type"].as_str() {
            Some("system") if frame["subtype"] == "init" && self.session.is_none() => {
                let id = id.ok_or("missing Cursor session")?;
                self.session = Some(id.to_owned());
                Ok(CliEvent::Started(id))
            }
            Some("assistant") if self.session.is_some() => {
                let text = frame["message"]["content"]
                    .as_array()
                    .and_then(|items| items.iter().find(|part| part["type"] == "text"))
                    .and_then(|part| part["text"].as_str());
                Ok(text.map_or(CliEvent::Other, CliEvent::Text))
            }
            Some("result") => {
                if self.session.is_none()
                    || id.is_none()
                    || frame["subtype"] != "success"
                    || frame["is_error"] != false
                {
                    return Err("unconfirmed Cursor result");
                }
                Ok(CliEvent::Completed(
                    frame["result"].as_str().ok_or("missing Cursor result")?,
                ))
            }
            Some(_) => Ok(CliEvent::Other),
            None => Err("invalid Cursor event"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
        assert!(!meta.supports_usage);
    }
}
