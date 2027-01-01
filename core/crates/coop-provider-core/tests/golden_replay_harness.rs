use coop_contracts::TurnItem;
use coop_primitives::{MessageId, ProviderInstanceId, RunId};
use coop_provider_core::{
    ANY_PLACEHOLDER, FallbackCandidate, FallbackExhaustionReason, FallbackRequest,
    FallbackResolution, MAX_DIAGNOSTIC_NAME_LENGTH, MAX_DIAGNOSTIC_REASON_LENGTH,
    MAX_DIAGNOSTIC_SUMMARY_LENGTH, PROVIDER_STOP_REASON_SIGNAL, ProviderAdapterEvent,
    ProviderAvailabilitySnapshot, ProviderCapabilities, ProviderCoreError, ProviderDriver,
    ProviderDriverMetadata, ProviderFailure, ProviderFailureClass, QuotaFallbackScheduler,
    ReplayEntry, ReplayExitStatus, SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES,
    SubagentAssistantMessage, SubagentRunDescriptor, SubagentRunStatus, WORKSPACE_PLACEHOLDER,
    compute_subagent_run_result, frame_matches, is_completed_run_failure_item,
    is_explicit_quota_or_billing_failure, materialize_replay_transcript_workspace,
    materialize_workspace_placeholder, model_supports_vision_input, parse_replay_ndjson,
    run_driver_replay, run_driver_replay_with_outbound, subagent_thread_title,
    summarize_completed_run_failure,
};
use serde_json::{Map, Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct EchoReplayDriver {
    meta: ProviderDriverMetadata,
}

impl EchoReplayDriver {
    fn new(kind: &'static str) -> Self {
        Self {
            meta: ProviderDriverMetadata {
                driver_kind: kind,
                display_name: "Echo Replay Driver",
                supports_usage: false,
                capabilities: ProviderCapabilities::default(),
            },
        }
    }
}

impl ProviderDriver for EchoReplayDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.meta
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: self.meta.driver_kind.to_owned(),
            available: true,
            reason: None,
            models: vec![String::from("echo-1")],
        }
    }

    fn normalize_raw_frame(
        &self,
        raw: &Value,
    ) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        let Some(kind) = raw.get("kind").and_then(Value::as_str) else {
            return Err(ProviderCoreError::MalformedFrame {
                driver: self.meta.driver_kind.to_owned(),
                reason: String::from("missing kind"),
            });
        };
        if kind == "message" {
            return Ok(vec![ProviderAdapterEvent::MessageUpdated {
                driver: self.meta.driver_kind.to_owned(),
                message: raw.clone(),
                extra: Map::new(),
            }]);
        }
        Ok(Vec::new())
    }
}

fn make_failure(
    class: ProviderFailureClass,
    message: &str,
    code: Option<&str>,
) -> ProviderFailure {
    ProviderFailure {
        class,
        message: message.to_owned(),
        code: code.map(ToOwned::to_owned),
        retryable: Some(false),
        reset_at: None,
    }
}

#[test]
fn ndjson_parser_rejects_malformed_headers_and_handles_blank_lines() -> TestResult {
    assert!(matches!(
        parse_replay_ndjson("  \r\n\t\n"),
        Err(ProviderCoreError::ReplayEmpty)
    ));
    assert!(matches!(
        parse_replay_ndjson("{\"type\":\"runtime_exit\",\"status\":\"success\"}\n"),
        Err(ProviderCoreError::ReplayMissingHeader)
    ));
    assert!(matches!(
        parse_replay_ndjson(
            "{\"type\":\"transcript_start\",\"provider\":\"  \",\"protocol\":\"p\",\"version\":\"1\",\"scenario\":\"s\"}\n"
        ),
        Err(ProviderCoreError::ReplayParse { line_number: 1, .. })
    ));
    assert!(matches!(
        parse_replay_ndjson(concat!(
            "{\"type\":\"transcript_start\",\"provider\":\"p\",\"protocol\":\"proto\",\"version\":\"1\",\"scenario\":\"s\"}\n",
            "{\"type\":\"transcript_start\",\"provider\":\"p\",\"protocol\":\"proto\",\"version\":\"1\",\"scenario\":\"s2\"}\n"
        )),
        Err(ProviderCoreError::ReplayParse { line_number: 2, .. })
    ));
    assert!(matches!(
        parse_replay_ndjson("{not-json}\n"),
        Err(ProviderCoreError::ReplayParse { line_number: 1, .. })
    ));
    Ok(())
}

#[test]
fn workspace_and_any_wildcard_matching_covers_nested_structures() -> TestResult {
    let ndjson = concat!(
        "{\"type\":\"transcript_start\",\"provider\":\"echo\",\"protocol\":\"echo.json\",\"version\":\"1\",\"scenario\":\"wildcards\",\"metadata\":{\"source\":\"golden\"}}\n",
        "\n",
        "{\"type\":\"expect_outbound\",\"label\":\"start\",\"frame\":{\"cwd\":\"<workspace>\",\"requestId\":\"<any>\",\"files\":[\"<workspace>/src/main.rs\",{\"path\":\"<workspace>/README.md\",\"token\":\"<any>\"}]}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"msg1\",\"afterMs\":0,\"frame\":{\"kind\":\"message\",\"text\":\"ok\"}}\n",
        "{\"type\":\"runtime_exit\",\"status\":\"success\"}\n"
    );
    let transcript = parse_replay_ndjson(ndjson)?;
    assert_eq!(WORKSPACE_PLACEHOLDER, "<workspace>");
    assert_eq!(ANY_PLACEHOLDER, "<any>");
    assert_eq!(transcript.provider, "echo");
    assert_eq!(transcript.scenario, "wildcards");
    assert_eq!(transcript.entries.len(), 3);

    let ws = "/home/dev/coop";
    let mat = materialize_replay_transcript_workspace(&transcript, ws);
    let ReplayEntry::ExpectOutbound { frame, .. } = &mat.entries[0] else {
        return Err("expected ExpectOutbound at index 0".into());
    };
    assert_eq!(frame.get("cwd"), Some(&json!(ws)));
    assert_eq!(frame.get("requestId"), Some(&json!("<any>")));
    assert_eq!(frame.pointer("/files/0"), Some(&json!("/home/dev/coop/src/main.rs")));

    let raw_expected = match &transcript.entries[0] {
        ReplayEntry::ExpectOutbound { frame, .. } => frame,
        _ => return Err("missing raw expected frame".into()),
    };
    let actual_ok = json!({
        "cwd": ws,
        "requestId": 77,
        "files": ["/home/dev/coop/src/main.rs", { "path": "/home/dev/coop/README.md", "token": { "nested": true } }]
    });
    assert!(frame_matches(raw_expected, &actual_ok, Some(ws)));
    assert!(!frame_matches(raw_expected, &actual_ok, None));

    let extra_key = json!({
        "cwd": ws,
        "requestId": 77,
        "extra": true,
        "files": ["/home/dev/coop/src/main.rs", { "path": "/home/dev/coop/README.md", "token": "t" }]
    });
    assert!(!frame_matches(raw_expected, &extra_key, Some(ws)));

    let short_arr = json!({
        "cwd": ws,
        "requestId": 77,
        "files": ["/home/dev/coop/src/main.rs"]
    });
    assert!(!frame_matches(raw_expected, &short_arr, Some(ws)));

    let materialized_leaf = materialize_workspace_placeholder(
        &json!({ "nested": [{ "p": "dir=<workspace>" }, 42] }),
        ws,
    );
    assert_eq!(materialized_leaf.pointer("/nested/0/p"), Some(&json!("dir=/home/dev/coop")));
    assert_eq!(materialized_leaf.pointer("/nested/1"), Some(&json!(42)));

    let driver = EchoReplayDriver::new("echo");
    let events = run_driver_replay_with_outbound(&driver, &transcript, &[actual_ok], Some(ws))?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type(), "message.updated");

    assert!(matches!(
        run_driver_replay_with_outbound(&driver, &transcript, &[], Some(ws)),
        Err(ProviderCoreError::ReplayMismatch { index: 0, .. })
    ));
    assert!(matches!(
        run_driver_replay_with_outbound(&driver, &transcript, &[extra_key], Some(ws)),
        Err(ProviderCoreError::ReplayMismatch { index: 0, .. })
    ));
    Ok(())
}

#[test]
fn runtime_exit_error_propagates_and_cancelled_stops_cleanly() -> TestResult {
    let driver = EchoReplayDriver::new("echo");
    let err_ndjson = concat!(
        "{\"type\":\"transcript_start\",\"provider\":\"echo\",\"protocol\":\"echo.json\",\"version\":\"1\",\"scenario\":\"exit-err\"}\n",
        "{\"type\":\"runtime_exit\",\"status\":\"error\",\"error\":{\"reason\":\"boom\"}}\n",
        "{\"type\":\"emit_inbound\",\"frame\":{\"kind\":\"message\",\"text\":\"unreachable\"}}\n"
    );
    let err_tx = parse_replay_ndjson(err_ndjson)?;
    assert_eq!(ReplayExitStatus::Error.as_str(), "error");
    let err = run_driver_replay(&driver, &err_tx);
    assert!(matches!(err, Err(ProviderCoreError::ReplayRuntimeExit { status, .. }) if status == "error"));

    let cancel_ndjson = concat!(
        "{\"type\":\"transcript_start\",\"provider\":\"echo\",\"protocol\":\"echo.json\",\"version\":\"1\",\"scenario\":\"exit-cancel\"}\n",
        "{\"type\":\"emit_inbound\",\"frame\":{\"kind\":\"message\",\"text\":\"before\"}}\n",
        "{\"type\":\"runtime_exit\",\"status\":\"cancelled\"}\n",
        "{\"type\":\"emit_inbound\",\"frame\":{\"kind\":\"message\",\"text\":\"after\"}}\n"
    );
    let cancel_tx = parse_replay_ndjson(cancel_ndjson)?;
    let events = run_driver_replay(&driver, &cancel_tx)?;
    assert_eq!(events.len(), 1);
    Ok(())
}

#[test]
fn quota_fallback_classifier_and_scheduler_enforce_billing_and_vision_rules() -> TestResult {
    let billing_and_quota = [
        make_failure(ProviderFailureClass::UsageLimit, "HTTP 429 Too Many Requests", Some("rate_limit_exceeded")),
        make_failure(ProviderFailureClass::TransportError, "HTTP/1.1 402 Payment Required", None),
        make_failure(ProviderFailureClass::TransportError, r#"socket hang up: {"status": 402}"#, None),
        make_failure(ProviderFailureClass::ProviderError, "TypeError: fetch network error - 402 insufficient_balance", None),
        make_failure(ProviderFailureClass::ProviderError, "账户余额不足，请充值", None),
        make_failure(ProviderFailureClass::ProviderError, "账户欠费", None),
        make_failure(ProviderFailureClass::ProviderError, "欠费停机", None),
        make_failure(ProviderFailureClass::ProviderError, "credit balance is too low", Some("402")),
    ];
    for failure in &billing_and_quota {
        assert!(
            is_explicit_quota_or_billing_failure(Some(failure), SubagentRunStatus::Failed),
            "expected quota/billing match for: {}",
            failure.message
        );
    }

    let false_positives = [
        make_failure(ProviderFailureClass::ProviderError, "Process exited with code: 402", None),
        make_failure(ProviderFailureClass::ProviderError, "Command failed with code=402", None),
        make_failure(ProviderFailureClass::ProviderError, "Listening on port 402", None),
        make_failure(ProviderFailureClass::ProviderError, "SyntaxError at line 429", None),
        make_failure(ProviderFailureClass::TransportError, "ECONNREFUSED 127.0.0.1:429", Some("ECONNREFUSED")),
        make_failure(ProviderFailureClass::ValidationError, "HTTP 402 Payment Required", Some("402")),
        make_failure(ProviderFailureClass::PermissionError, "denied reading payment_required.md", None),
    ];
    for failure in &false_positives {
        assert!(
            !is_explicit_quota_or_billing_failure(Some(failure), SubagentRunStatus::Failed),
            "unexpected match for: {}",
            failure.message
        );
    }
    assert!(!is_explicit_quota_or_billing_failure(
        Some(&billing_and_quota[0]),
        SubagentRunStatus::Cancelled
    ));

    let primary = ProviderInstanceId::new("inst:primary")?;
    let text_only = ProviderInstanceId::new("inst:text-only")?;
    let vision = ProviderInstanceId::new("inst:vision")?;
    assert!(!model_supports_vision_input("deepseek-chat", None));
    assert!(!model_supports_vision_input("qwen2.5-coder", None));
    assert!(!model_supports_vision_input("glm-4.6", None));
    assert!(model_supports_vision_input("glm-4.6v", None));
    assert!(model_supports_vision_input("claude-sonnet-4", None));
    assert!(model_supports_vision_input("custom-model", Some(true)));
    assert!(!model_supports_vision_input("gpt-4o", Some(false)));

    let global_chain = vec![
        FallbackCandidate {
            instance_id: text_only.clone(),
            model: String::from("deepseek-r1"),
            supports_vision: None,
        },
        FallbackCandidate {
            instance_id: vision.clone(),
            model: String::from("claude-sonnet-4"),
            supports_vision: None,
        },
    ];
    let scheduler = QuotaFallbackScheduler::new(0);
    // Zero cooldown clamps to at least 1 minute.
    let res = scheduler.schedule_fallback(
        &FallbackRequest {
            failed_instance_id: &primary,
            preset_fallback_chain: Some(&[]),
            global_fallback_chain: &global_chain,
            has_attachments: true,
            cooldown_minutes: Some(0),
            now_ms: 1_000,
        },
        |_| true,
    );
    assert_eq!(
        res,
        FallbackResolution::Selected {
            selection: global_chain[1].clone()
        }
    );
    assert!(scheduler.is_cooling_down(&primary, 60_999));
    assert!(!scheduler.is_cooling_down(&primary, 61_000));

    let same_only = [FallbackCandidate {
        instance_id: primary.clone(),
        model: String::from("gpt-5"),
        supports_vision: None,
    }];
    let same_err = scheduler.schedule_fallback(
        &FallbackRequest {
            failed_instance_id: &primary,
            preset_fallback_chain: Some(&same_only),
            global_fallback_chain: &global_chain,
            has_attachments: false,
            cooldown_minutes: Some(5),
            now_ms: 100_000,
        },
        |_| true,
    );
    assert!(matches!(
        same_err,
        FallbackResolution::Exhausted {
            reason: FallbackExhaustionReason::SameInstanceCoolingDown,
            ..
        }
    ));

    scheduler.record_cooldown(text_only.clone(), 100_000, Some(5));
    scheduler.record_cooldown(vision.clone(), 100_000, Some(5));
    let all_err = scheduler.schedule_fallback(
        &FallbackRequest {
            failed_instance_id: &primary,
            preset_fallback_chain: None,
            global_fallback_chain: &global_chain,
            has_attachments: false,
            cooldown_minutes: Some(5),
            now_ms: 100_000,
        },
        |_| true,
    );
    assert!(matches!(
        all_err,
        FallbackResolution::Exhausted {
            reason: FallbackExhaustionReason::AllCoolingDown,
            ..
        }
    ));
    scheduler.clear_cooldown(&vision);
    assert!(!scheduler.is_cooling_down(&vision, 100_000));
    Ok(())
}

#[test]
fn subagent_projection_covers_all_7_diagnostic_types_and_bounds() -> TestResult {
    assert_eq!(
        SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES,
        &[
            "command_execution",
            "dynamic_tool",
            "file_change",
            "file_search",
            "web_search",
            "approval_request",
            "error",
        ]
    );

    let items: Vec<TurnItem> = [
        json!({ "type": "command_execution", "id": "i1", "runId": "r:1", "ordinal": 1, "status": "completed", "exitCode": 2, "input": "cargo test", "output": "test failed" }),
        json!({ "type": "command_execution", "id": "i2", "runId": "r:1", "ordinal": 2, "status": "completed", "outputIndicatesFailure": true, "input": "npm run lint", "output": "error" }),
        json!({ "type": "dynamic_tool", "id": "i3", "runId": "r:1", "ordinal": 3, "status": "failed", "toolName": "mcp_edit", "output": { "error": "outside workspace" } }),
        json!({ "type": "file_change", "id": "i4", "runId": "r:1", "ordinal": 4, "status": "failed", "fileName": "src/lib.rs", "title": "write denied" }),
        json!({ "type": "file_search", "id": "i5", "runId": "r:1", "ordinal": 5, "status": "failed", "pattern": "*.rs", "title": "rg failed" }),
        json!({ "type": "web_search", "id": "i6", "runId": "r:1", "ordinal": 6, "status": "failed", "patterns": ["rust", "acp"], "title": "timeout" }),
        json!({ "type": "approval_request", "id": "i7", "runId": "r:1", "ordinal": 7, "status": "cancelled", "requestKind": "command", "reason": "denied by policy" }),
        json!({ "type": "error", "id": "i8", "runId": "r:1", "ordinal": 8, "status": "failed", "failure": { "class": "provider_error", "message": "upstream 500" } }),
    ]
    .into_iter()
    .map(serde_json::from_value)
    .collect::<Result<Vec<_>, _>>()?;

    for item in &items {
        assert!(is_completed_run_failure_item(item), "expected failure: {}", item.type_tag());
        let summary = summarize_completed_run_failure(item);
        assert!(summary.starts_with("Latest failed item: "));
        assert!(summary.chars().count() <= MAX_DIAGNOSTIC_SUMMARY_LENGTH);
        assert!(!summary.contains('\n'));
    }

    let oversized_cmd: TurnItem = serde_json::from_value(json!({
        "type": "command_execution",
        "id": "i-long",
        "runId": "r:1",
        "ordinal": 9,
        "status": "failed",
        "input": "cmd ".repeat(40),
        "output": "boom ".repeat(120)
    }))?;
    let bounded = summarize_completed_run_failure(&oversized_cmd);
    const {
        assert!(MAX_DIAGNOSTIC_NAME_LENGTH == 80 && MAX_DIAGNOSTIC_REASON_LENGTH == 240);
    }
    assert!(bounded.chars().count() <= MAX_DIAGNOSTIC_SUMMARY_LENGTH);
    assert!(bounded.ends_with("..."));

    let run = SubagentRunDescriptor {
        run_id: RunId::new("r:1")?,
        status: SubagentRunStatus::Completed,
        requested_model: String::from("claude-opus-4"),
        executed_model: Some(String::from("claude-sonnet-4")),
        stop_notice: None,
    };
    let stop_notice_item: TurnItem = serde_json::from_value(json!({
        "type": "system_notice",
        "id": format!("notice:{PROVIDER_STOP_REASON_SIGNAL}:1"),
        "runId": "r:1",
        "ordinal": 5,
        "signal": PROVIDER_STOP_REASON_SIGNAL,
        "message": "Stopped due to max_tokens."
    }))?;
    let earlier_assistant: TurnItem = serde_json::from_value(json!({
        "type": "assistant_message",
        "id": "asst:1",
        "runId": "r:1",
        "ordinal": 1,
        "messageId": "msg:1",
        "text": "Working on it."
    }))?;
    let empty_fail = compute_subagent_run_result(&run, &[], &[earlier_assistant.clone(), items[2].clone(), stop_notice_item]);
    assert!(empty_fail.has_completed_run_failure);
    assert!(empty_fail.message_id.is_none());
    assert!(empty_fail.turn_item_id.is_none());
    assert!(empty_fail.text.contains("Requested model claude-opus-4; the provider reported running claude-sonnet-4."));
    assert!(empty_fail.text.contains("Child task completed without an assistant result."));
    assert!(empty_fail.text.contains("dynamic_tool (mcp_edit)"));
    assert!(empty_fail.text.contains("outside workspace"));
    assert_eq!(empty_fail.notice.as_deref(), Some("Stopped due to max_tokens."));

    let final_assistant: TurnItem = serde_json::from_value(json!({
        "type": "assistant_message",
        "id": "asst:2",
        "runId": "r:1",
        "ordinal": 10,
        "messageId": "msg:2",
        "text": "Recovered cleanly."
    }))?;
    let final_msg = SubagentAssistantMessage {
        id: MessageId::new("msg:2")?,
        run_id: Some(RunId::new("r:1")?),
        text: String::from("Recovered cleanly."),
        updated_at_ms: 20,
        created_at_ms: 10,
    };
    let recovered = compute_subagent_run_result(&run, &[final_msg], &[items[2].clone(), final_assistant]);
    assert!(!recovered.has_completed_run_failure);
    assert_eq!(recovered.message_id, Some(MessageId::new("msg:2")?));
    assert!(recovered.text.ends_with("Recovered cleanly."));

    let title = subagent_thread_title("Parent", None, &"x".repeat(120), 2);
    assert_eq!(title.chars().count(), 72);
    assert!(title.ends_with("..."));
    Ok(())
}
