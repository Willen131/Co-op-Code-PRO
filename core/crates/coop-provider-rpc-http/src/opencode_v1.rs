//! OpenCode 1.x per-thread HTTP+SSE launch spec, readiness parser, auth, and event normalizer
//! Basic auth uses UTF-8 `opencode:<password>`; ignores unfinished lines

use std::collections::BTreeMap;
use std::time::Duration;

use coop_primitives::{ProviderThreadId, ProviderTurnId, ThreadId};
use coop_provider_core::{
    DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES, DiagnosticLogLevel, ProviderAdapterEvent,
    ProviderCoreError, ProviderFailure, ProviderFailureClass, ThreadDisposition,
    TurnTerminalSuccessStatus, summarize_diagnostic_frame,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

use crate::RpcHttpProviderError;
pub use crate::opencode_v1_protocol::{
    OPENCODE_NATIVE_FILE_PART_MAX_BYTES, OpenCodeV1Route, OpenCodeV1StreamState,
    build_opencode_v1_file_parts, build_opencode_v1_mcp_add_body,
    build_opencode_v1_prompt_async_body, build_opencode_v1_prompt_parts,
    is_opencode_v1_native_file_mime, normalize_v1_event_with_state, v1_routes,
};
use crate::sse::{
    encode_basic_auth, json_non_empty_str, json_str, make_diagnostic, make_extra_with_event,
};

pub const OPENCODE_V1_DEFAULT_HOSTNAME: &str = "127.0.0.1";
pub const OPENCODE_V1_DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const OPENCODE_USERNAME: &str = "opencode";
pub const OPENCODE_SERVER_PASSWORD_ENV: &str = "OPENCODE_SERVER_PASSWORD";
pub const OPENCODE_CONFIG_CONTENT_ENV: &str = "OPENCODE_CONFIG_CONTENT";

/// Parsed `providerID/modelID` slug matching `parseOpenCodeModelSlug`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedOpenCodeModelSlug {
    pub provider_id: String,
    pub model_id: String,
}

/// Process launch specification for a per-thread OpenCode 1.x server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeV1LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub hostname: String,
    pub port: u16,
    pub server_password: Option<String>,
    pub timeout: Duration,
}

/// Resolves `OPENCODE_SERVER_PASSWORD` matching `resolveOpenCodeServerPassword`.
pub fn resolve_opencode_v1_password(
    external: bool,
    explicit_password: Option<&str>,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(pw) = explicit_password {
        return Some(pw.to_owned());
    }
    if external {
        return None;
    }
    env.get(OPENCODE_SERVER_PASSWORD_ENV).cloned()
}

/// Builds the `opencode serve --hostname=127.0.0.1 --port=<free>` launch spec.
pub fn build_opencode_v1_launch(
    binary_path: impl Into<String>,
    hostname: Option<&str>,
    port: u16,
    explicit_password: Option<&str>,
    base_env: &BTreeMap<String, String>,
) -> OpenCodeV1LaunchSpec {
    let resolved_host = hostname.unwrap_or(OPENCODE_V1_DEFAULT_HOSTNAME).to_owned();
    let server_password = resolve_opencode_v1_password(false, explicit_password, base_env);
    let mut env = base_env.clone();
    if let Some(pw) = &server_password {
        env.insert(OPENCODE_SERVER_PASSWORD_ENV.to_owned(), pw.clone());
    }

    let args = vec![
        "serve".to_owned(),
        format!("--hostname={resolved_host}"),
        format!("--port={port}"),
    ];
    OpenCodeV1LaunchSpec {
        program: binary_path.into(),
        args,
        env,
        hostname: resolved_host,
        port,
        server_password,
        timeout: OPENCODE_V1_DEFAULT_TIMEOUT,
    }
}

/// Encodes Basic auth header for OpenCode 1.x (`opencode:<OPENCODE_SERVER_PASSWORD>`).
pub fn basic_auth_header(server_password: &str) -> String {
    encode_basic_auth(OPENCODE_USERNAME, server_password)
}

/// Parses `server listening on <url>` strictly from newline-terminated lines.
pub fn parse_server_url_from_output(output: &str) -> Option<String> {
    let mut lines: Vec<&str> = output.split('\n').collect();
    // Drop trailing unfinished chunk because a stream read can split mid-URL.
    lines.pop();
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if let Some(idx) = lower.find("server listening on") {
            let after = line[idx + "server listening on".len()..].trim_start();
            let token = after.split_whitespace().next()?;
            let token_lower = token.to_ascii_lowercase();
            if token_lower.starts_with("http://") || token_lower.starts_with("https://") {
                return Some(token.to_owned());
            }
        }
    }
    None
}

/// Classifies stderr startup failures such as SQLite lock contention.
pub fn classify_startup_exit(stderr: &str) -> Option<&'static str> {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("sqlite_busy") || lower.contains("database is locked") {
        Some("databaseLocked")
    } else {
        None
    }
}

/// Parses a `providerID/modelID` slug into its two components.
pub fn parse_open_code_model_slug(slug: &str) -> Option<ParsedOpenCodeModelSlug> {
    let trimmed = slug.trim();
    let sep = trimmed.find('/')?;
    if sep == 0 || sep == trimmed.len() - 1 {
        return None;
    }
    Some(ParsedOpenCodeModelSlug {
        provider_id: trimmed[..sep].to_owned(),
        model_id: trimmed[sep + 1..].to_owned(),
    })
}

/// Computes the canonical OpenCode question identifier from index and header.
pub fn open_code_question_id(index: usize, header: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in header.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        format!("question-{index}")
    } else {
        format!("question-{index}-{slug}")
    }
}

/// Legacy OpenCode 1.x wire mapping for replay. Live session approvals require
/// a scoped session update followed by `once`, since `always` can persist.
pub fn to_permission_reply(decision: &str) -> &'static str {
    match decision {
        "accept" => "once",
        "acceptForSession" | "acceptAlways" => "always",
        _ => "reject",
    }
}

/// Question metadata used to project answers into OpenCode's positional array format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeQuestionDescriptor {
    pub header: String,
    pub question: String,
}

/// Converts a keyed answer map into question-ordered answer string arrays.
pub fn to_question_answers(
    questions: &[OpenCodeQuestionDescriptor],
    answers: &Map<String, Value>,
) -> Vec<Vec<String>> {
    questions
        .iter()
        .enumerate()
        .map(|(index, q)| {
            let key = open_code_question_id(index, &q.header);
            let raw = answers
                .get(&key)
                .or_else(|| answers.get(&q.header))
                .or_else(|| answers.get(&q.question));
            match raw {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
                Some(Value::String(s)) if !s.trim().is_empty() => vec![s.clone()],
                _ => Vec::new(),
            }
        })
        .collect()
}

/// Waits for `server listening on <url>` from a line reader with the configured timeout.
pub async fn wait_for_server_ready<R: AsyncRead + Unpin>(
    reader: R,
    timeout: Duration,
    endpoint_label: &str,
) -> Result<String, RpcHttpProviderError> {
    let mut lines = BufReader::new(reader);
    let mut accumulated = String::new();
    let result = tokio::time::timeout(timeout, async {
        let mut line = String::new();
        loop {
            line.clear();
            let read = lines.read_line(&mut line).await.map_err(|err| {
                RpcHttpProviderError::Transport {
                    endpoint: endpoint_label.to_owned(),
                    reason: format!("failed reading OpenCode startup output: {err}"),
                }
            })?;
            if read == 0 {
                return Err(RpcHttpProviderError::Transport {
                    endpoint: endpoint_label.to_owned(),
                    reason: "OpenCode server exited before reporting listening URL".to_owned(),
                });
            }
            accumulated.push_str(&line);
            if let Some(url) = parse_server_url_from_output(&accumulated) {
                return Ok(url);
            }
        }
    })
    .await;
    match result {
        Ok(inner) => inner,
        Err(_) => Err(RpcHttpProviderError::Transport {
            endpoint: endpoint_label.to_owned(),
            reason: format!(
                "timed out after {}ms waiting for OpenCode server readiness",
                timeout.as_millis()
            ),
        }),
    }
}

/// Extracts `type` and `properties` from an OpenCode 1.x SSE JSON payload.
pub fn parse_v1_sse_envelope(data: &str) -> Result<(String, Value), RpcHttpProviderError> {
    let parsed: Value =
        serde_json::from_str(data).map_err(|err| RpcHttpProviderError::MalformedFrame {
            endpoint: "opencode-v1-sse".to_owned(),
            reason: err.to_string(),
        })?;
    let event_type = json_non_empty_str(&parsed, "type")
        .ok_or_else(|| RpcHttpProviderError::MalformedFrame {
            endpoint: "opencode-v1-sse".to_owned(),
            reason: "missing string `type` field".to_owned(),
        })?
        .to_owned();
    let properties = parsed.get("properties").cloned().unwrap_or(Value::Null);
    Ok((event_type, properties))
}

fn session_id_from_props(props: &Value) -> Option<&str> {
    json_non_empty_str(props, "sessionID")
        .or_else(|| props.get("info").and_then(|i| json_non_empty_str(i, "id")))
        .or_else(|| {
            props
                .get("part")
                .and_then(|p| json_non_empty_str(p, "sessionID"))
        })
}

fn thread_id_opt(session_id: Option<&str>) -> Option<ThreadId> {
    session_id.and_then(|id| ThreadId::new(id).ok())
}

fn provider_thread_id_or_default(
    driver: &str,
    session_id: Option<&str>,
) -> Result<ProviderThreadId, ProviderCoreError> {
    let candidate = session_id.unwrap_or("opencode-unknown");
    ProviderThreadId::new(candidate).map_err(|err| ProviderCoreError::MalformedFrame {
        driver: driver.to_owned(),
        reason: err.to_string(),
    })
}

fn provider_turn_id_from(
    props: &Value,
    fallback: &str,
) -> Result<ProviderTurnId, ProviderCoreError> {
    let candidate = json_non_empty_str(props, "messageID")
        .or_else(|| json_non_empty_str(props, "turnID"))
        .or_else(|| props.get("info").and_then(|i| json_non_empty_str(i, "id")))
        .unwrap_or(fallback);
    ProviderTurnId::new(candidate).map_err(|err| ProviderCoreError::MalformedFrame {
        driver: "opencode".to_owned(),
        reason: err.to_string(),
    })
}

/// Normalizes a decoded OpenCode 1.x SSE frame into `ProviderAdapterEvent`s.
pub fn normalize_v1_event(
    driver: &str,
    raw: &Value,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let event_type =
        json_non_empty_str(raw, "type").ok_or_else(|| ProviderCoreError::MalformedFrame {
            driver: driver.to_owned(),
            reason: "OpenCode v1 frame missing non-empty `type`".to_owned(),
        })?;
    let props = raw.get("properties").unwrap_or(&Value::Null);
    let session_id = session_id_from_props(props);
    let extra = make_extra_with_event(event_type, raw);

    let event = match event_type {
        "server.connected" => ProviderAdapterEvent::ProviderSessionUpdated {
            driver: driver.to_owned(),
            provider_session: json!({ "status": "connected", "properties": props }),
            extra,
        },
        "session.created" | "session.updated" | "session.deleted" | "session.compacted" => {
            let status = match event_type {
                "session.deleted" => "deleted",
                "session.compacted" => "compacted",
                _ => "active",
            };
            ProviderAdapterEvent::ProviderThreadUpdated {
                driver: driver.to_owned(),
                provider_thread: json!({
                    "sessionID": session_id,
                    "status": status,
                    "info": props.get("info").unwrap_or(props),
                }),
                pending_background_work: None,
                session_scoped: Some(true),
                retained_native_turn_ids: None,
                extra,
            }
        }
        "session.status" => {
            let status_kind = props
                .get("status")
                .and_then(|s| json_str(s, "type"))
                .unwrap_or("unknown");
            ProviderAdapterEvent::ProviderTurnUpdated {
                driver: driver.to_owned(),
                thread_id: thread_id_opt(session_id),
                provider_turn: json!({
                    "sessionID": session_id,
                    "status": status_kind,
                    "detail": props.get("status").unwrap_or(&Value::Null),
                }),
                retained_runtime_request_ids: None,
                extra,
            }
        }
        "session.idle" => ProviderAdapterEvent::TurnTerminalCompleted {
            driver: driver.to_owned(),
            provider_thread_id: provider_thread_id_or_default(driver, session_id)?,
            provider_turn_id: provider_turn_id_from(props, "idle")?,
            run_ordinal: 0,
            status: TurnTerminalSuccessStatus::Completed,
            reason: Some("session.idle".to_owned()),
            thread_disposition: ThreadDisposition::Reusable,
            retained_runtime_request_ids: None,
            extra,
        },
        _ => return normalize_v1_event_part_two(driver, event_type, props, session_id, raw, extra),
    };
    Ok(vec![event])
}

fn normalize_v1_event_part_two(
    driver: &str,
    event_type: &str,
    props: &Value,
    session_id: Option<&str>,
    raw: &Value,
    extra: Map<String, Value>,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let (session_id, props, request_id) =
        if matches!(event_type, "permission.asked" | "question.asked") {
            let Some(request) = crate::opencode_request(event_type, props) else {
                return Ok(vec![]);
            };
            if raw
                .get("sessionID")
                .is_some_and(|owner| owner != request.session)
            {
                return Ok(vec![]);
            }
            (Some(request.session), request.payload, Some(request.id))
        } else {
            let id =
                json_non_empty_str(props, "requestID").or_else(|| json_non_empty_str(props, "id"));
            (session_id, props, id)
        };
    let event = match event_type {
        "session.error" => {
            let err_obj = props.get("error").unwrap_or(&Value::Null);
            let message = json_str(err_obj, "message")
                .or_else(|| err_obj.pointer("/data/message").and_then(Value::as_str))
                .or_else(|| json_str(err_obj, "name"))
                .or_else(|| err_obj.as_str())
                .unwrap_or("OpenCode session error")
                .to_owned();
            let code = json_str(err_obj, "name").map(str::to_owned);
            ProviderAdapterEvent::TurnTerminalFailed {
                driver: driver.to_owned(),
                provider_thread_id: provider_thread_id_or_default(driver, session_id)?,
                provider_turn_id: provider_turn_id_from(props, "error")?,
                run_ordinal: 0,
                failure_item_ordinal: 0,
                failure: ProviderFailure {
                    class: ProviderFailureClass::ProviderError,
                    message,
                    code,
                    retryable: None,
                    reset_at: None,
                }
                .classify(props),
                retry: None,
                retry_started_at: None,
                thread_disposition: ThreadDisposition::Reusable,
                child_turns_continue: None,
                retained_runtime_request_ids: None,
                extra,
            }
        }
        "message.updated" => ProviderAdapterEvent::MessageUpdated {
            driver: driver.to_owned(),
            message: props.get("info").cloned().unwrap_or_else(|| props.clone()),
            extra,
        },
        "message.part.updated" => ProviderAdapterEvent::TurnItemUpdated {
            driver: driver.to_owned(),
            turn_item: json!({
                "mode": "snapshot",
                "sessionID": session_id,
                "part": props.get("part").unwrap_or(props),
                "delta": props.get("delta"),
            }),
            session_scoped: Some(false),
            extra,
        },
        "message.part.delta" => ProviderAdapterEvent::TurnItemUpdated {
            driver: driver.to_owned(),
            turn_item: json!({
                "mode": "delta",
                "sessionID": session_id,
                "messageID": props.get("messageID"),
                "partID": props.get("partID"),
                "field": props.get("field"),
                "delta": props.get("delta"),
            }),
            session_scoped: Some(false),
            extra,
        },
        "todo.updated" => ProviderAdapterEvent::PlanUpdated {
            driver: driver.to_owned(),
            observed_at: None,
            plan: json!({
                "sessionID": session_id,
                "todos": props.get("todos").cloned().unwrap_or_else(|| json!([])),
            }),
            extra,
        },
        "permission.asked" | "permission.replied" => {
            let status = if event_type == "permission.asked" {
                "pending"
            } else {
                "resolved"
            };
            ProviderAdapterEvent::RuntimeRequestUpdated {
                driver: driver.to_owned(),
                thread_id: thread_id_opt(session_id),
                runtime_request: json!({
                    "kind": "permission",
                    "status": status,
                    "sessionID": session_id,
                    "requestID": request_id,
                    "reply": props.get("reply"),
                    "payload": props,
                }),
                extra,
            }
        }
        "question.asked" | "question.replied" | "question.rejected" => {
            let status = match event_type {
                "question.asked" => "pending",
                "question.replied" => "answered",
                _ => "rejected",
            };
            ProviderAdapterEvent::RuntimeRequestUpdated {
                driver: driver.to_owned(),
                thread_id: thread_id_opt(session_id),
                runtime_request: json!({
                    "kind": "question",
                    "status": status,
                    "sessionID": session_id,
                    "requestID": request_id,
                    "answers": props.get("answers"),
                    "payload": props,
                }),
                extra,
            }
        }
        other => make_diagnostic(
            driver,
            DiagnosticLogLevel::Debug,
            format!("Unmapped OpenCode v1 event `{other}`"),
            Some(summarize_diagnostic_frame(
                raw,
                DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES,
            )),
        ),
    };
    Ok(vec![event])
}
