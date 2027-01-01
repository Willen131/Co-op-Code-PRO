//! OpenCode 1.x REST routes, `prompt_async` + MCP + multimodal builders, and out-of-order delta buffer
//! Caps buffered deltas and skips >20MiB or missing files cleanly

use std::collections::{HashMap, HashSet};

use coop_provider_core::{ProviderAdapterEvent, ProviderCoreError, ResolvedAttachment};
use reqwest::Method;
use serde_json::{Map, Value, json};

use crate::opencode_v1::{ParsedOpenCodeModelSlug, normalize_v1_event};
use crate::sse::{
    append_query_string, json_non_empty_str, json_str, make_extra_with_event, path_to_file_url,
};

/// Maximum single file size OpenCode accepts as a native `FilePartInput` (20 MiB).
pub const OPENCODE_NATIVE_FILE_PART_MAX_BYTES: u64 = 20 * 1024 * 1024;
const MAX_PENDING_PARTS: usize = 256;
const MAX_PENDING_DELTA_BYTES_PER_PART: usize = 4 * 1024 * 1024;

/// Typed HTTP route descriptor for OpenCode 1.x REST endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeV1Route {
    pub method: Method,
    pub path: String,
    pub query: Vec<(String, String)>,
}

impl OpenCodeV1Route {
    pub fn new(method: Method, path: String) -> Self {
        Self {
            method,
            path,
            query: Vec::new(),
        }
    }

    pub fn with_query(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.push((key.into(), value.into()));
        self
    }

    pub fn with_directory(self, directory: Option<&str>) -> Self {
        match directory.filter(|d| !d.trim().is_empty()) {
            Some(dir) => self.with_query("directory", dir),
            None => self,
        }
    }

    /// Joins this route onto a server `base_url` while preserving percent-encoded query params.
    pub fn url_for(&self, base_url: &str) -> String {
        let base = base_url.trim_end_matches('/');
        let mut out = format!("{base}{}", self.path);
        append_query_string(&mut out, &self.query);
        out
    }
}

/// Canonical OpenCode 1.x REST route builders (`prompt_async`, MCP add, fork, approvals).
pub mod v1_routes {
    use reqwest::Method;

    use super::OpenCodeV1Route;
    use crate::sse::percent_encode_segment;

    pub fn events(directory: Option<&str>) -> OpenCodeV1Route {
        OpenCodeV1Route::new(Method::GET, "/event".to_owned()).with_directory(directory)
    }

    pub fn prompt_async(session_id: &str, directory: Option<&str>) -> OpenCodeV1Route {
        OpenCodeV1Route::new(
            Method::POST,
            format!("/session/{}/prompt_async", percent_encode_segment(session_id)),
        )
        .with_directory(directory)
    }

    pub fn mcp_add(directory: Option<&str>) -> OpenCodeV1Route {
        OpenCodeV1Route::new(Method::POST, "/mcp".to_owned()).with_directory(directory)
    }

    pub fn session_fork(session_id: &str, directory: Option<&str>) -> OpenCodeV1Route {
        OpenCodeV1Route::new(
            Method::POST,
            format!("/session/{}/fork", percent_encode_segment(session_id)),
        )
        .with_directory(directory)
    }

    pub fn session_update(session_id: &str, directory: Option<&str>) -> OpenCodeV1Route {
        OpenCodeV1Route::new(
            Method::PATCH,
            format!("/session/{}", percent_encode_segment(session_id)),
        )
        .with_directory(directory)
    }

    /// The legacy session route expects a `response` field.
    pub fn permission_reply(
        session_id: &str,
        permission_id: &str,
        directory: Option<&str>,
    ) -> OpenCodeV1Route {
        OpenCodeV1Route::new(
            Method::POST,
            format!(
                "/session/{}/permissions/{}",
                percent_encode_segment(session_id),
                percent_encode_segment(permission_id)
            ),
        )
        .with_directory(directory)
    }

    /// SDK permission.reply takes a request ID and a `reply` field.
    pub fn permission_request_reply(request_id: &str, directory: Option<&str>) -> OpenCodeV1Route {
        OpenCodeV1Route::new(
            Method::POST,
            format!("/permission/{}/reply", percent_encode_segment(request_id)),
        )
        .with_directory(directory)
    }

    pub fn question_reply(request_id: &str, directory: Option<&str>) -> OpenCodeV1Route {
        OpenCodeV1Route::new(
            Method::POST,
            format!("/question/{}/reply", percent_encode_segment(request_id)),
        )
        .with_directory(directory)
    }

    pub fn question_reject(request_id: &str, directory: Option<&str>) -> OpenCodeV1Route {
        OpenCodeV1Route::new(
            Method::POST,
            format!("/question/{}/reject", percent_encode_segment(request_id)),
        )
        .with_directory(directory)
    }
}

fn normalized_mime(mime_type: &str) -> String {
    mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Returns `true` when `mime_type` is accepted by OpenCode's native `FilePartInput`.
pub fn is_opencode_v1_native_file_mime(mime_type: &str) -> bool {
    matches!(
        normalized_mime(mime_type).as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "text/plain" | "application/pdf"
    )
}

/// Converts claimed `ResolvedAttachment` entries into OpenCode 1.x `file://` `FilePartInput` JSON items.
pub fn build_opencode_v1_file_parts(attachments: &[ResolvedAttachment]) -> Vec<Value> {
    let mut parts = Vec::new();
    for att in attachments {
        if att.kind == "file" && att.source.as_deref() == Some("pasted-text") {
            continue;
        }
        if !is_opencode_v1_native_file_mime(&att.mime_type) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&att.path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > OPENCODE_NATIVE_FILE_PART_MAX_BYTES {
            continue;
        }
        parts.push(json!({
            "type": "file",
            "mime": att.mime_type,
            "filename": att.name,
            "url": path_to_file_url(&att.path),
        }));
    }
    parts
}

/// Builds the full OpenCode 1.x `parts` array (leading text part + `file://` attachment parts).
pub fn build_opencode_v1_prompt_parts(text: &str, attachments: &[ResolvedAttachment]) -> Vec<Value> {
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    parts.extend(build_opencode_v1_file_parts(attachments));
    if parts.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    parts
}

/// Builds the JSON request body for `POST /session/{id}/prompt_async`.
pub fn build_opencode_v1_prompt_async_body(
    model: Option<&ParsedOpenCodeModelSlug>,
    text: &str,
    attachments: &[ResolvedAttachment],
    message_id: Option<&str>,
    agent: Option<&str>,
    variant: Option<&str>,
) -> Value {
    let mut body = Map::new();
    if let Some(id) = message_id.filter(|s| !s.trim().is_empty()) {
        body.insert("messageID".to_owned(), Value::String(id.to_owned()));
    }
    if let Some(slug) = model {
        body.insert(
            "model".to_owned(),
            json!({ "providerID": slug.provider_id, "modelID": slug.model_id }),
        );
    }
    if let Some(a) = agent.filter(|s| !s.trim().is_empty()) {
        body.insert("agent".to_owned(), Value::String(a.to_owned()));
    }
    if let Some(v) = variant.filter(|s| !s.trim().is_empty()) {
        body.insert("variant".to_owned(), Value::String(v.to_owned()));
    }
    body.insert(
        "parts".to_owned(),
        Value::Array(build_opencode_v1_prompt_parts(text, attachments)),
    );
    Value::Object(body)
}

/// Builds the JSON request body for OpenCode 1.x `POST /mcp` (`client.mcp.add`).
pub fn build_opencode_v1_mcp_add_body(
    name: &str,
    endpoint: &str,
    authorization_header: Option<&str>,
) -> Value {
    let mut config = Map::new();
    config.insert("type".to_owned(), json!("remote"));
    config.insert("url".to_owned(), json!(endpoint));
    if let Some(auth) = authorization_header.filter(|s| !s.trim().is_empty()) {
        config.insert("headers".to_owned(), json!({ "Authorization": auth }));
    }
    config.insert("oauth".to_owned(), json!(false));
    json!({
        "name": name,
        "config": Value::Object(config),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingPartDelta {
    field: String,
    delta: String,
}

/// Stateful OpenCode 1.x SSE accumulator that buffers out-of-order `message.part.delta` frames
/// arriving before `message.part.updated` and merges them losslessly when the snapshot arrives.
#[derive(Debug, Default, Clone)]
pub struct OpenCodeV1StreamState {
    parts: HashMap<(String, String), Value>,
    pending_deltas: HashMap<(String, String), Vec<PendingPartDelta>>,
    assistant_messages: HashSet<(String, String)>,
}

impl OpenCodeV1StreamState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.parts.clear();
        self.pending_deltas.clear();
        self.assistant_messages.clear();
    }

    pub fn clear_session(&mut self, session_id: &str) {
        self.parts.retain(|(sid, _), _| sid != session_id);
        self.pending_deltas.retain(|(sid, _), _| sid != session_id);
        self.assistant_messages.retain(|(sid, _)| sid != session_id);
    }

    pub fn pending_delta_count(&self, session_id: &str, part_id: &str) -> usize {
        self.pending_deltas
            .get(&(session_id.to_owned(), part_id.to_owned()))
            .map_or(0, Vec::len)
    }

    pub fn part_text(&self, session_id: &str, part_id: &str) -> Option<&str> {
        self.parts
            .get(&(session_id.to_owned(), part_id.to_owned()))
            .and_then(|part| json_str(part, "text"))
    }

    pub fn is_assistant_message(&self, session_id: &str, message_id: &str) -> bool {
        self.assistant_messages
            .contains(&(session_id.to_owned(), message_id.to_owned()))
    }

    fn buffer_delta(&mut self, key: (String, String), field: &str, delta: &str) -> bool {
        if !self.pending_deltas.contains_key(&key) && self.pending_deltas.len() >= MAX_PENDING_PARTS
        {
            return false;
        }
        let queue = self.pending_deltas.entry(key).or_default();
        let buffered_bytes: usize = queue.iter().map(|d| d.delta.len()).sum();
        if buffered_bytes.saturating_add(delta.len()) > MAX_PENDING_DELTA_BYTES_PER_PART {
            return false;
        }
        queue.push(PendingPartDelta {
            field: field.to_owned(),
            delta: delta.to_owned(),
        });
        true
    }
}

fn append_field_delta(part: &mut Value, field: &str, delta: &str) -> String {
    let Some(obj) = part.as_object_mut() else {
        return delta.to_owned();
    };
    let existing = obj
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let updated = format!("{existing}{delta}");
    obj.insert(field.to_owned(), Value::String(updated.clone()));
    updated
}

fn session_id_for_v1(props: &Value) -> Option<&str> {
    json_non_empty_str(props, "sessionID")
        .or_else(|| props.get("info").and_then(|i| json_non_empty_str(i, "sessionID")))
        .or_else(|| props.get("info").and_then(|i| json_non_empty_str(i, "id")))
        .or_else(|| props.get("part").and_then(|p| json_non_empty_str(p, "sessionID")))
}

/// Normalizes an OpenCode 1.x SSE frame while buffering out-of-order `message.part.delta` chunks.
pub fn normalize_v1_event_with_state(
    driver: &str,
    raw: &Value,
    state: &mut OpenCodeV1StreamState,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let Some(event_type) = json_non_empty_str(raw, "type") else {
        return normalize_v1_event(driver, raw);
    };
    let props = raw.get("properties").unwrap_or(&Value::Null);
    let session_id = session_id_for_v1(props);
    match event_type {
        "message.updated" => {
            if let Some(info) = props.get("info")
                && json_str(info, "role") == Some("assistant")
                && let (Some(sid), Some(mid)) = (session_id, json_non_empty_str(info, "id"))
            {
                state.assistant_messages.insert((sid.to_owned(), mid.to_owned()));
            }
            normalize_v1_event(driver, raw)
        }
        "message.part.updated" => {
            let mut part = props.get("part").cloned().unwrap_or_else(|| props.clone());
            let mut flushed = 0usize;
            if let (Some(sid), Some(pid)) = (session_id, json_non_empty_str(&part, "id")) {
                let key = (sid.to_owned(), pid.to_owned());
                if let Some(queued) = state.pending_deltas.remove(&key) {
                    let mut grouped: HashMap<String, String> = HashMap::new();
                    for item in queued {
                        grouped.entry(item.field).or_default().push_str(&item.delta);
                        flushed += 1;
                    }
                    for (field, joined) in grouped {
                        let current = json_str(&part, &field).unwrap_or("");
                        if !joined.is_empty() && !current.ends_with(&joined) {
                            let _ = append_field_delta(&mut part, &field, &joined);
                        }
                    }
                }
                state.parts.insert(key, part.clone());
            }
            Ok(vec![ProviderAdapterEvent::TurnItemUpdated {
                driver: driver.to_owned(),
                turn_item: json!({
                    "mode": "snapshot",
                    "sessionID": session_id,
                    "part": part,
                    "delta": props.get("delta"),
                    "flushedDeltaCount": flushed,
                }),
                session_scoped: Some(false),
                extra: make_extra_with_event(event_type, raw),
            }])
        }
        "message.part.delta" => {
            let field = json_non_empty_str(props, "field").unwrap_or("text");
            let delta = json_str(props, "delta").unwrap_or("");
            let part_id = json_non_empty_str(props, "partID");
            let mut buffered = false;
            let mut accumulated_text: Option<String> = None;
            if let (Some(sid), Some(pid)) = (session_id, part_id) {
                let key = (sid.to_owned(), pid.to_owned());
                if let Some(part) = state.parts.get_mut(&key) {
                    accumulated_text = Some(append_field_delta(part, field, delta));
                } else {
                    buffered = state.buffer_delta(key, field, delta);
                }
            }
            Ok(vec![ProviderAdapterEvent::TurnItemUpdated {
                driver: driver.to_owned(),
                turn_item: json!({
                    "mode": "delta",
                    "buffered": buffered,
                    "sessionID": session_id,
                    "messageID": props.get("messageID"),
                    "partID": props.get("partID"),
                    "field": field,
                    "delta": delta,
                    "text": accumulated_text,
                }),
                session_scoped: Some(false),
                extra: make_extra_with_event(event_type, raw),
            }])
        }
        "session.idle" | "session.error" => {
            if let Some(sid) = session_id {
                state.clear_session(sid);
            }
            normalize_v1_event(driver, raw)
        }
        _ => normalize_v1_event(driver, raw),
    }
}
