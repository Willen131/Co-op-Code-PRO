//! @layer L2
//! @purpose OpenCode 2.x request body builders for multimodal prompts, forms, per-session MCP, and revert
//! @invariants Zero unwrap/expect; skips missing or oversized attachments and external-server local files
//! @public-surface OPENCODE_V2_MAX_IMAGE_BYTES, is_opencode_v2_native_image_mime, build_v2_prompt_files, build_v2_prompt_body, build_v2_form_reply_body, build_v2_form_cancel_body, build_v2_mcp_put_body, build_v2_revert_stage_body, session_mcp_server_name

use coop_provider_core::ResolvedAttachment;
use serde_json::{Map, Value, json};

use crate::sse::path_to_file_url;

/// Maximum image file size attached via OpenCode 2.x prompt `files` (20 MiB).
pub const OPENCODE_V2_MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Returns `true` when `mime_type` is an image format supported by OpenCode 2.x prompt `files`.
pub fn is_opencode_v2_native_image_mime(mime_type: &str) -> bool {
    let normalized = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// Assembles OpenCode 2.x prompt `files` (`[{ uri: "file://...", name }]`) from `ResolvedAttachment`.
/// Returns an empty list when targeting an external server that cannot read local disk paths.
pub fn build_v2_prompt_files(attachments: &[ResolvedAttachment], external: bool) -> Vec<Value> {
    if external {
        return Vec::new();
    }
    let mut files = Vec::new();
    for att in attachments {
        if !is_opencode_v2_native_image_mime(&att.mime_type) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&att.path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > OPENCODE_V2_MAX_IMAGE_BYTES {
            continue;
        }
        files.push(json!({
            "uri": path_to_file_url(&att.path),
            "name": att.name,
        }));
    }
    files
}

/// Builds the JSON payload for `POST /api/session/{id}/prompt`, including multimodal `files` when present.
pub fn build_v2_prompt_body(
    message_id: &str,
    text: &str,
    attachments: &[ResolvedAttachment],
    external: bool,
) -> Value {
    let mut body = Map::new();
    body.insert("id".to_owned(), Value::String(message_id.to_owned()));
    body.insert("text".to_owned(), Value::String(text.to_owned()));
    let files = build_v2_prompt_files(attachments, external);
    if !files.is_empty() {
        body.insert("files".to_owned(), Value::Array(files));
    }
    Value::Object(body)
}

/// Builds the JSON payload for `POST /api/session/{id}/form/{formId}/reply`.
pub fn build_v2_form_reply_body(answer: Value) -> Value {
    json!({ "answer": answer })
}

/// Builds the JSON payload for `DELETE /api/session/{id}/form/{formId}`.
pub fn build_v2_form_cancel_body(message: Option<&str>) -> Value {
    match message.filter(|m| !m.trim().is_empty()) {
        Some(msg) => json!({ "message": msg }),
        None => json!({}),
    }
}

/// Builds the JSON payload for `PUT /api/experimental/mcp/{server}`.
pub fn build_v2_mcp_put_body(
    endpoint: &str,
    authorization_header: Option<&str>,
    directory: Option<&str>,
) -> Value {
    let mut config = Map::new();
    config.insert("type".to_owned(), json!("remote"));
    config.insert("url".to_owned(), json!(endpoint));
    if let Some(auth) = authorization_header.filter(|s| !s.trim().is_empty()) {
        config.insert("headers".to_owned(), json!({ "Authorization": auth }));
    }
    config.insert("oauth".to_owned(), json!(false));

    let mut body = Map::new();
    body.insert("config".to_owned(), Value::Object(config));
    if let Some(dir) = directory.filter(|s| !s.trim().is_empty()) {
        body.insert("location".to_owned(), json!({ "directory": dir }));
    }
    Value::Object(body)
}

/// Builds the JSON payload for `POST /api/session/{id}/revert/stage`.
pub fn build_v2_revert_stage_body(message_id: &str, restore_files: bool) -> Value {
    json!({
        "messageID": message_id,
        "files": restore_files,
    })
}

/// Derives a safe per-session MCP server identifier for OpenCode 2.x `PUT/DELETE /api/experimental/mcp/{name}`.
pub fn session_mcp_server_name(thread_id: &str) -> String {
    let sanitized: String = thread_id
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '-' })
        .collect();
    if sanitized.is_empty() {
        "coop-code".to_owned()
    } else {
        format!("coop-code-{sanitized}")
    }
}
