//! OpenCode 2.x SSE event normalizer including `unreadable.execution.{started,ended}` fallback
//! Preserves active turn state when v2 payloads fail strict schema decode

use coop_primitives::{ProviderThreadId, ProviderTurnId, ThreadId};
use coop_provider_core::{
    DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES, DiagnosticLogLevel, ProviderAdapterEvent,
    ProviderCoreError, ProviderFailure, ProviderFailureClass, ThreadDisposition,
    TurnTerminalSuccessStatus, summarize_diagnostic_frame,
};
use serde_json::{Value, json};

use crate::opencode_v2::{OpenCode2StreamEvent, decode_v2_sse_event};
use crate::sse::{json_non_empty_str, json_str, make_diagnostic, make_extra_with_event};

fn parse_provider_thread(
    driver: &str,
    session_id: Option<&str>,
) -> Result<ProviderThreadId, ProviderCoreError> {
    let candidate = session_id.unwrap_or("opencode-v2-unknown");
    ProviderThreadId::new(candidate).map_err(|err| ProviderCoreError::MalformedFrame {
        driver: driver.to_owned(),
        reason: err.to_string(),
    })
}

fn parse_provider_turn(
    driver: &str,
    data: &Value,
    fallback: &str,
) -> Result<ProviderTurnId, ProviderCoreError> {
    let candidate = json_non_empty_str(data, "executionID")
        .or_else(|| json_non_empty_str(data, "messageID"))
        .or_else(|| json_non_empty_str(data, "turnID"))
        .unwrap_or(fallback);
    ProviderTurnId::new(candidate).map_err(|err| ProviderCoreError::MalformedFrame {
        driver: driver.to_owned(),
        reason: err.to_string(),
    })
}

fn thread_id_opt(session_id: Option<&str>) -> Option<ThreadId> {
    session_id.and_then(|s| ThreadId::new(s).ok())
}

/// Extracts a human-readable error message from a raw OpenCode 2.x JSON event frame.
pub fn extract_v2_error_from_value(value: &Value) -> Option<String> {
    let from_err = |err: &Value| -> Option<String> {
        if let Some(s) = err.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s.to_owned());
        }
        let obj = err.as_object()?;
        for key in ["message", "detail", "reason", "error"] {
            if let Some(s) = obj
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_owned());
            }
        }
        None
    };
    if let Some(data) = value.get("data") {
        if let Some(err) = data.get("error").and_then(from_err) {
            return Some(err);
        }
        for key in ["message", "reason", "detail"] {
            if let Some(s) = data
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_owned());
            }
        }
    }
    value.get("error").and_then(from_err).or_else(|| {
        value
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

/// Parses a raw SSE `data` JSON string and extracts any upstream OpenCode v2 failure message.
pub fn extract_v2_error_message(raw_json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw_json).ok()?;
    extract_v2_error_from_value(&value)
}

/// Normalizes a raw OpenCode 2.x JSON event frame into `ProviderAdapterEvent`s.
pub fn normalize_v2_event(
    driver: &str,
    raw: &Value,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    // Support already-downgraded unreadable frames passed directly into normalize_raw_frame.
    if let Some(kind) = json_str(raw, "type")
        && (kind == "unreadable.execution.started" || kind == "unreadable.execution.ended")
    {
        return normalize_unreadable_value(driver, kind, raw);
    }

    let encoded = serde_json::to_string(raw)?;
    match decode_v2_sse_event(&encoded) {
        OpenCode2StreamEvent::UnreadableExecutionStarted { session_id } => {
            normalize_unreadable_start(driver, &session_id, raw)
        }
        OpenCode2StreamEvent::UnreadableExecutionEnded {
            execution_type,
            session_id,
        } => normalize_unreadable_end(driver, &execution_type, &session_id, raw),
        OpenCode2StreamEvent::Skipped { event_type }
            if matches!(
                event_type.as_str(),
                "permission.asked" | "question.asked" | "form.asked" | "form.created"
            ) =>
        {
            Ok(vec![])
        }
        OpenCode2StreamEvent::Skipped { event_type } => Ok(vec![make_diagnostic(
            driver,
            DiagnosticLogLevel::Debug,
            format!("Skipped unreadable OpenCode v2 event `{event_type}`"),
            Some(summarize_diagnostic_frame(
                raw,
                DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES,
            )),
        )]),
        OpenCode2StreamEvent::Event(ev) => {
            let data = Value::Object(ev.data);
            normalize_decoded_v2(driver, &ev.event_type, &data, raw)
        }
    }
}

fn normalize_unreadable_value(
    driver: &str,
    kind: &str,
    raw: &Value,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let session_id =
        json_non_empty_str(raw, "sessionID").ok_or_else(|| ProviderCoreError::MalformedFrame {
            driver: driver.to_owned(),
            reason: format!("{kind} missing sessionID"),
        })?;
    if kind == "unreadable.execution.started" {
        normalize_unreadable_start(driver, session_id, raw)
    } else {
        let execution_type =
            json_non_empty_str(raw, "executionType").unwrap_or("session.execution.failed");
        normalize_unreadable_end(driver, execution_type, session_id, raw)
    }
}

fn normalize_unreadable_start(
    driver: &str,
    session_id: &str,
    raw: &Value,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let mut extra = make_extra_with_event("unreadable.execution.started", raw);
    extra.insert("unreadableFallback".to_owned(), Value::Bool(true));
    Ok(vec![ProviderAdapterEvent::ProviderTurnUpdated {
        driver: driver.to_owned(),
        thread_id: thread_id_opt(Some(session_id)),
        provider_turn: json!({
            "sessionID": session_id,
            "status": "started",
            "unreadable": true,
        }),
        retained_runtime_request_ids: None,
        extra,
    }])
}

fn normalize_unreadable_end(
    driver: &str,
    execution_type: &str,
    session_id: &str,
    raw: &Value,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let mut extra = make_extra_with_event("unreadable.execution.ended", raw);
    extra.insert("unreadableFallback".to_owned(), Value::Bool(true));
    extra.insert(
        "executionType".to_owned(),
        Value::String(execution_type.to_owned()),
    );
    let provider_thread_id = parse_provider_thread(driver, Some(session_id))?;
    let provider_turn_id = parse_provider_turn(driver, &Value::Null, "unreadable-execution")?;

    let event = match execution_type {
        "session.execution.succeeded" => ProviderAdapterEvent::TurnTerminalCompleted {
            driver: driver.to_owned(),
            provider_thread_id,
            provider_turn_id,
            run_ordinal: 0,
            status: TurnTerminalSuccessStatus::Completed,
            reason: Some("unreadable.execution.ended".to_owned()),
            thread_disposition: ThreadDisposition::Reusable,
            retained_runtime_request_ids: None,
            extra,
        },
        "session.execution.interrupted" => ProviderAdapterEvent::TurnTerminalCompleted {
            driver: driver.to_owned(),
            provider_thread_id,
            provider_turn_id,
            run_ordinal: 0,
            status: TurnTerminalSuccessStatus::Interrupted,
            reason: Some("unreadable.execution.ended".to_owned()),
            thread_disposition: ThreadDisposition::Reusable,
            retained_runtime_request_ids: None,
            extra,
        },
        _ => ProviderAdapterEvent::TurnTerminalFailed {
            driver: driver.to_owned(),
            provider_thread_id,
            provider_turn_id,
            run_ordinal: 0,
            failure_item_ordinal: 0,
            failure: ProviderFailure {
                class: ProviderFailureClass::Unknown,
                message: extract_v2_error_from_value(raw).unwrap_or_else(|| {
                    "OpenCode execution ended with an undecodable event payload.".to_owned()
                }),
                code: Some(execution_type.to_owned()),
                retryable: None,
                reset_at: None,
            }
            .classify(raw),
            retry: None,
            retry_started_at: None,
            thread_disposition: ThreadDisposition::Reusable,
            child_turns_continue: None,
            retained_runtime_request_ids: None,
            extra,
        },
    };
    Ok(vec![event])
}

fn normalize_decoded_v2(
    driver: &str,
    event_type: &str,
    data: &Value,
    raw: &Value,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let session_id = json_non_empty_str(data, "sessionID");
    let extra = make_extra_with_event(event_type, raw);
    let event = match event_type {
        "session.created" | "session.model.selected" => {
            ProviderAdapterEvent::ProviderThreadUpdated {
                driver: driver.to_owned(),
                provider_thread: json!({
                    "sessionID": session_id,
                    "eventType": event_type,
                    "data": data,
                }),
                pending_background_work: None,
                session_scoped: Some(true),
                retained_native_turn_ids: None,
                extra,
            }
        }
        "session.execution.started"
        | "session.step.started"
        | "session.step.ended"
        | "session.step.failed"
        | "session.retry.scheduled"
        | "session.inbox.enqueued"
        | "session.inbox.delivered"
        | "session.inbox.cancelled" => ProviderAdapterEvent::ProviderTurnUpdated {
            driver: driver.to_owned(),
            thread_id: thread_id_opt(session_id),
            provider_turn: json!({
                "sessionID": session_id,
                "eventType": event_type,
                "data": data,
            }),
            retained_runtime_request_ids: None,
            extra,
        },
        "session.execution.succeeded" | "session.execution.interrupted" => {
            let status = if event_type == "session.execution.succeeded" {
                TurnTerminalSuccessStatus::Completed
            } else {
                TurnTerminalSuccessStatus::Interrupted
            };
            ProviderAdapterEvent::TurnTerminalCompleted {
                driver: driver.to_owned(),
                provider_thread_id: parse_provider_thread(driver, session_id)?,
                provider_turn_id: parse_provider_turn(driver, data, "execution")?,
                run_ordinal: 0,
                status,
                reason: Some(event_type.to_owned()),
                thread_disposition: ThreadDisposition::Reusable,
                retained_runtime_request_ids: None,
                extra,
            }
        }
        _ => return normalize_decoded_v2_rest(driver, event_type, data, session_id, raw, extra),
    };
    Ok(vec![event])
}

fn normalize_decoded_v2_rest(
    driver: &str,
    event_type: &str,
    data: &Value,
    session_id: Option<&str>,
    raw: &Value,
    extra: serde_json::Map<String, Value>,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let event = match event_type {
        "session.execution.failed" => {
            let err_obj = data.get("error").unwrap_or(&Value::Null);
            let message = json_str(err_obj, "message")
                .or_else(|| err_obj.as_str())
                .unwrap_or("OpenCode v2 execution failed")
                .to_owned();
            ProviderAdapterEvent::TurnTerminalFailed {
                driver: driver.to_owned(),
                provider_thread_id: parse_provider_thread(driver, session_id)?,
                provider_turn_id: parse_provider_turn(driver, data, "execution")?,
                run_ordinal: 0,
                failure_item_ordinal: 0,
                failure: ProviderFailure {
                    class: ProviderFailureClass::ProviderError,
                    message,
                    code: json_str(err_obj, "code").map(str::to_owned),
                    retryable: err_obj.get("retryable").and_then(Value::as_bool),
                    reset_at: None,
                }
                .classify(data),
                retry: None,
                retry_started_at: None,
                thread_disposition: ThreadDisposition::Reusable,
                child_turns_continue: None,
                retained_runtime_request_ids: None,
                extra,
            }
        }
        "session.text.started"
        | "session.text.delta"
        | "session.text.ended"
        | "session.reasoning.started"
        | "session.reasoning.delta"
        | "session.reasoning.ended"
        | "session.tool.input.started"
        | "session.tool.called"
        | "session.tool.progress"
        | "session.tool.success"
        | "session.tool.failed"
        | "session.compaction.started"
        | "session.compaction.ended"
        | "session.compaction.failed" => ProviderAdapterEvent::TurnItemUpdated {
            driver: driver.to_owned(),
            turn_item: json!({
                "eventType": event_type,
                "sessionID": session_id,
                "data": data,
            }),
            session_scoped: Some(false),
            extra,
        },
        "permission.asked" | "permission.replied" | "question.asked" | "question.replied"
        | "question.rejected" | "form.asked" | "form.created" | "form.replied"
        | "form.cancelled" => {
            let kind = if event_type.starts_with("permission.") {
                "permission"
            } else {
                "form"
            };
            let status = match event_type {
                "permission.asked" | "question.asked" | "form.asked" | "form.created" => "pending",
                "form.cancelled" | "question.rejected" => "cancelled",
                _ => "resolved",
            };
            let (session_id, request_id) = if status == "pending" {
                let Some(request) = crate::opencode_request(event_type, data) else {
                    return Ok(vec![]);
                };
                (Some(request.session), Some(request.id))
            } else {
                let id = ["requestID", "id", "formID", "questionID", "permissionID"]
                    .into_iter()
                    .find_map(|k| json_non_empty_str(data, k))
                    .or_else(|| json_non_empty_str(&data["form"], "id"));
                (session_id, id)
            };
            ProviderAdapterEvent::RuntimeRequestUpdated {
                driver: driver.to_owned(),
                thread_id: thread_id_opt(session_id),
                runtime_request: json!({
                    "kind": kind,
                    "status": status,
                    "sessionID": session_id,
                    "requestID": request_id,
                    "data": data,
                }),
                extra,
            }
        }
        other => make_diagnostic(
            driver,
            DiagnosticLogLevel::Debug,
            format!("Unmapped OpenCode v2 event `{other}`"),
            Some(summarize_diagnostic_frame(
                raw,
                DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES,
            )),
        ),
    };
    Ok(vec![event])
}
