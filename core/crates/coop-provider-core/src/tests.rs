use std::path::PathBuf;

use coop_contracts::TurnItem;
use coop_primitives::{
    CategorizedError, CoopErrorKind, InteractionMode, MessageId, ProviderInstanceId,
    ProviderThreadId, ProviderTurnId, RunId, RuntimeMode, RuntimeRequestId, ThreadId, TurnId,
    TurnItemId,
};
use serde_json::{Map, Value, json};

use crate::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn error_taxonomy_and_alias_work() {
    let err = ProviderError::Unavailable {
        driver: String::from("claude"),
    };
    assert_eq!(err.to_string(), "provider `claude` is unavailable");
    assert_eq!(err.error_kind(), CoopErrorKind::EnvironmentMissing);
    let quota = ProviderCoreError::QuotaExhausted {
        driver: String::from("codex"),
        status: 429,
    };
    assert_eq!(quota.error_kind(), CoopErrorKind::Retryable);
    assert!(quota.is_retryable());
}

#[test]
fn capabilities_roundtrip_and_default_runtime_policy() -> TestResult {
    let legacy_json = json!({
        "sessions": {},
        "threads": { "canForkThread": true },
        "turns": { "terminalStatusQuality": "strong" },
        "streaming": { "streamsAssistantText": true },
        "tools": { "supportsMcpTools": true },
        "approvals": {},
        "planning": {},
        "subagents": { "supportsSubagents": true },
        "context": { "maxRecommendedHandoffChars": 32000 },
        "checkpointing": {},
        "identity": { "nativeThreadIds": "strong" }
    });
    let caps: ProviderCapabilities = serde_json::from_value(legacy_json)?;
    assert!(caps.threads.can_fork_thread);
    assert_eq!(caps.turns.terminal_status_quality, TerminalStatusQuality::Strong);
    assert_eq!(caps.context.max_recommended_handoff_chars, Some(32_000));
    assert_eq!(caps.identity.native_thread_ids, NativeRefStrength::Strong);
    assert_eq!(caps.runtime_policy.enforcement, RuntimePolicyEnforcement::ClientBoundary);
    let encoded = serde_json::to_value(&caps)?;
    let decoded: ProviderCapabilities = serde_json::from_value(encoded)?;
    assert_eq!(decoded, caps);
    Ok(())
}

#[test]
fn all_17_adapter_events_roundtrip_with_extra_passthrough() -> TestResult {
    let tid = ThreadId::new("thread:1")?;
    let rid = RunId::new("run:1")?;
    let mid = MessageId::new("msg:1")?;
    let ptid = ProviderThreadId::new("pth:1")?;
    let pturn = ProviderTurnId::new("pturn:1")?;
    let item_id = TurnItemId::new("item:1")?;
    let req_id = RuntimeRequestId::new("req:1")?;
    let mut extra = Map::new();
    extra.insert(String::from("vendorTag"), json!("v2-future"));

    let samples = vec![
        ProviderAdapterEvent::AppThreadCreated { driver: "claude".into(), app_thread: json!({"id":"t1"}), create_only: Some(true), extra: extra.clone() },
        ProviderAdapterEvent::ProviderSessionUpdated { driver: "claude".into(), provider_session: json!({"id":"s1"}), extra: extra.clone() },
        ProviderAdapterEvent::ProviderThreadUpdated { driver: "claude".into(), provider_thread: json!({"id":"pt1"}), pending_background_work: Some(false), session_scoped: None, retained_native_turn_ids: None, extra: extra.clone() },
        ProviderAdapterEvent::ProviderTurnUpdated { driver: "claude".into(), thread_id: Some(tid.clone()), provider_turn: json!({"id":"tu1"}), retained_runtime_request_ids: Some(vec![req_id.clone()]), extra: extra.clone() },
        ProviderAdapterEvent::NodeUpdated { driver: "claude".into(), node: json!({"id":"n1"}), extra: extra.clone() },
        ProviderAdapterEvent::SubagentUpdated { driver: "claude".into(), subagent: json!({"id":"sub1"}), extra: extra.clone() },
        ProviderAdapterEvent::MessageUpdated { driver: "claude".into(), message: json!({"id":"m1"}), extra: extra.clone() },
        ProviderAdapterEvent::TurnItemUpdated { driver: "claude".into(), turn_item: json!({"id":"i1"}), session_scoped: Some(true), extra: extra.clone() },
        ProviderAdapterEvent::SteerUpdated { driver: "claude".into(), thread_id: tid.clone(), run_id: rid.clone(), message_id: mid, status: SteerStatus::Pending, extra: extra.clone() },
        ProviderAdapterEvent::BackgroundWorkUpdated { driver: "claude".into(), provider_turn_id: pturn.clone(), pending: true, extra: extra.clone() },
        ProviderAdapterEvent::CommandOutputDelta { driver: "claude".into(), thread_id: tid.clone(), item_id, chunk: "ok\n".into(), extra: extra.clone() },
        ProviderAdapterEvent::PromptSuggestionUpdated { driver: "claude".into(), thread_id: tid.clone(), run_id: rid, text: "Next".into(), extra: extra.clone() },
        ProviderAdapterEvent::RuntimeRequestUpdated { driver: "claude".into(), thread_id: Some(tid), runtime_request: json!({"id":"r1"}), extra: extra.clone() },
        ProviderAdapterEvent::PlanUpdated { driver: "claude".into(), observed_at: Some("2026-12-20T00:00:00Z".into()), plan: json!({"steps":[]}), extra: extra.clone() },
        ProviderAdapterEvent::TurnTerminalCompleted { driver: "claude".into(), provider_thread_id: ptid.clone(), provider_turn_id: pturn.clone(), run_ordinal: 1, status: TurnTerminalSuccessStatus::Completed, reason: None, thread_disposition: ThreadDisposition::Reusable, retained_runtime_request_ids: None, extra: extra.clone() },
        ProviderAdapterEvent::TurnTerminalFailed { driver: "claude".into(), provider_thread_id: ptid, provider_turn_id: pturn, run_ordinal: 2, failure_item_ordinal: 3, failure: ProviderFailure { class: ProviderFailureClass::UsageLimit, message: "429".into(), code: Some("429".into()), retryable: Some(true), reset_at: None }, retry: None, retry_started_at: None, thread_disposition: ThreadDisposition::Reusable, child_turns_continue: None, retained_runtime_request_ids: Some(vec![req_id]), extra: extra.clone() },
        ProviderAdapterEvent::DiagnosticLog { driver: "claude".into(), level: DiagnosticLogLevel::Warn, message: "truncated".into(), frame: Some(json!({"truncated":true})), extra },
    ];
    assert_eq!(samples.len(), 17);
    for event in samples {
        let encoded = serde_json::to_string(&event)?;
        let decoded: ProviderAdapterEvent = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, event);
        assert_eq!(decoded.driver(), "claude");
        assert_eq!(decoded.extra().get("vendorTag"), Some(&json!("v2-future")));
    }
    Ok(())
}

#[test]
fn summarize_diagnostic_frame_bounds_oversized_payloads_and_keeps_routing_fields() -> TestResult {
    let small = json!({"method": "turn/start", "threadId": "t1", "status": "ok"});
    assert_eq!(
        summarize_diagnostic_frame(&small, DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES),
        small
    );

    let huge_body = "x".repeat(100_000);
    let oversized = json!({
        "threadId": "thread:route-1",
        "turnId": "turn:route-2",
        "method": "session/update",
        "status": 500,
        "error": { "code": "upstream_error", "message": "boom" },
        "payload": { "blob": huge_body },
        "items": [1, 2, 3, 4]
    });
    let bounded = summarize_diagnostic_frame(&oversized, DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES);
    let serialized = serde_json::to_string(&bounded)?;
    assert!(serialized.len() <= DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES);
    assert_eq!(bounded.get("truncated"), Some(&json!(true)));
    assert_eq!(bounded.get("threadId"), Some(&json!("thread:route-1")));
    assert_eq!(bounded.get("turnId"), Some(&json!("turn:route-2")));
    assert_eq!(bounded.get("method"), Some(&json!("session/update")));
    assert_eq!(bounded.get("status"), Some(&json!(500)));
    assert!(bounded.get("error").is_some());
    assert_eq!(bounded.get("items"), Some(&json!({"itemCount": 4})));
    Ok(())
}

#[test]
fn subagent_projection_lists_all_7_diagnostic_types_and_classifies_failures() -> TestResult {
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

    let cmd_nonzero: TurnItem = serde_json::from_value(json!({
        "type": "command_execution",
        "id": "diag:1",
        "runId": "run:1",
        "ordinal": 1,
        "status": "completed",
        "input": "touch /readonly/out.txt",
        "output": "permission denied: read-only file system",
        "exitCode": 1
    }))?;
    assert!(is_completed_run_failure_item(&cmd_nonzero));
    let cmd_summary = summarize_completed_run_failure(&cmd_nonzero);
    assert!(cmd_summary.contains("command_execution (touch /readonly/out.txt)"));
    assert!(cmd_summary.contains("exit code 1: permission denied"));

    let cmd_ok: TurnItem = serde_json::from_value(json!({
        "type": "command_execution",
        "id": "diag:ok",
        "runId": "run:1",
        "ordinal": 1,
        "status": "completed",
        "exitCode": 0
    }))?;
    assert!(!is_completed_run_failure_item(&cmd_ok));

    let approval_cancelled: TurnItem = serde_json::from_value(json!({
        "type": "approval_request",
        "id": "diag:2",
        "runId": "run:1",
        "ordinal": 2,
        "status": "cancelled",
        "requestKind": "command",
        "reason": "User denied shell execution"
    }))?;
    assert!(is_completed_run_failure_item(&approval_cancelled));
    let approval_summary = summarize_completed_run_failure(&approval_cancelled);
    assert!(approval_summary.contains("approval_request (command)"));
    assert!(approval_summary.contains("User denied shell execution"));

    let long_output = (0..200)
        .map(|i| format!("Error line {i}: {}", "x".repeat(20)))
        .collect::<Vec<_>>()
        .join("\n  ");
    let long_cmd: TurnItem = serde_json::from_value(json!({
        "type": "command_execution",
        "id": "diag:long",
        "runId": "run:1",
        "ordinal": 3,
        "status": "failed",
        "input": format!("node\nscript.js {}", "arg ".repeat(40)),
        "output": long_output
    }))?;
    let bounded = summarize_completed_run_failure(&long_cmd);
    assert!(!bounded.contains('\n'));
    assert!(bounded.chars().count() <= MAX_DIAGNOSTIC_SUMMARY_LENGTH);
    assert!(bounded.ends_with("..."));
    Ok(())
}

#[test]
fn compute_subagent_run_result_surfaces_completed_run_failure_and_model_note() -> TestResult {
    let run = SubagentRunDescriptor {
        run_id: RunId::new("run:sub-1")?,
        status: SubagentRunStatus::Completed,
        requested_model: String::from("gpt-5.4"),
        executed_model: Some(String::from("gpt-5.4-mini")),
        stop_notice: Some(String::from("Stopped after max_tokens.")),
    };
    let earlier_assistant: TurnItem = serde_json::from_value(json!({
        "type": "assistant_message",
        "id": "item:asst-1",
        "runId": "run:sub-1",
        "ordinal": 1,
        "messageId": "msg:asst-1",
        "text": "Starting tool call."
    }))?;
    let failed_tool: TurnItem = serde_json::from_value(json!({
        "type": "dynamic_tool",
        "id": "item:tool-2",
        "runId": "run:sub-1",
        "ordinal": 2,
        "status": "failed",
        "toolName": "mcp_write_patch",
        "output": { "error": "target path outside workspace" }
    }))?;

    let result = compute_subagent_run_result(&run, &[], &[earlier_assistant, failed_tool]);
    assert!(result.has_completed_run_failure);
    assert!(result.message_id.is_none());
    assert!(result.turn_item_id.is_none());
    assert!(result.text.starts_with("Requested model gpt-5.4; the provider reported running gpt-5.4-mini."));
    assert!(result.text.contains("Child task completed without an assistant result."));
    assert!(result.text.contains("dynamic_tool (mcp_write_patch)"));
    assert!(result.text.contains("target path outside workspace"));
    assert!(result.text.contains("Stopped after max_tokens."));
    Ok(())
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
fn quota_and_billing_classifier_matches_59b088b1_positive_and_negative_cases() {
    let positives = [
        make_failure(ProviderFailureClass::UsageLimit, "HTTP 429 Too Many Requests", Some("rate_limit_exceeded")),
        make_failure(ProviderFailureClass::ProviderError, "402 [code=insufficient_balance]", None),
        make_failure(ProviderFailureClass::ProviderError, r#"TypeError: fetch network error - 402 Payment Required: {"error":{"code":"insufficient_balance"}}"#, None),
        make_failure(ProviderFailureClass::TransportError, "HTTP/1.1 402 Payment Required", None),
        make_failure(ProviderFailureClass::TransportError, r#"fetch failed: {"status": 402, "error": "billing"}"#, None),
        make_failure(ProviderFailureClass::TransportError, "socket hang up: insufficient_balance", None),
        make_failure(ProviderFailureClass::ProviderError, "HTTP 402", None),
        make_failure(ProviderFailureClass::ProviderError, r#"{"statusCode": 402}"#, None),
        make_failure(ProviderFailureClass::ProviderError, r#"{"code": 402}"#, None),
        make_failure(ProviderFailureClass::ProviderError, "[code=402]", None),
        make_failure(ProviderFailureClass::ProviderError, "upstream returned error", Some("402")),
        make_failure(ProviderFailureClass::ProviderError, "402: account suspended", None),
        make_failure(ProviderFailureClass::ProviderError, "402", None),
        make_failure(ProviderFailureClass::ProviderError, "账户余额不足，请充值", None),
        make_failure(ProviderFailureClass::ProviderError, "账户欠费", None),
        make_failure(ProviderFailureClass::ProviderError, "欠费停机", None),
    ];
    for case in &positives {
        assert!(
            is_explicit_quota_or_billing_failure(Some(case), SubagentRunStatus::Failed),
            "expected positive for: {} ({:?})",
            case.message,
            case.code
        );
    }

    let negatives = [
        make_failure(ProviderFailureClass::ProviderError, "Read 402 bytes from stream", None),
        make_failure(ProviderFailureClass::ProviderError, "Parse failure at line 402", None),
        make_failure(ProviderFailureClass::ProviderError, "Listening on port 402", None),
        make_failure(ProviderFailureClass::ProviderError, "Process finished with exit code 402", None),
        make_failure(ProviderFailureClass::ProviderError, "Process exited with code: 402", None),
        make_failure(ProviderFailureClass::ProviderError, "Command failed with code=402", None),
        make_failure(ProviderFailureClass::ProviderError, "SyntaxError: Unexpected token at line 429", None),
        make_failure(ProviderFailureClass::TransportError, "connect ECONNREFUSED 127.0.0.1:429", Some("ECONNREFUSED")),
        make_failure(ProviderFailureClass::ValidationError, "HTTP 402 Payment Required", Some("402")),
        make_failure(ProviderFailureClass::PermissionError, "Permission denied editing payment_required.ts", None),
    ];
    for case in &negatives {
        assert!(
            !is_explicit_quota_or_billing_failure(Some(case), SubagentRunStatus::Failed),
            "expected negative for: {}",
            case.message
        );
    }
    assert!(!is_explicit_quota_or_billing_failure(
        Some(&positives[0]),
        SubagentRunStatus::Interrupted
    ));
}

#[test]
fn quota_fallback_scheduler_enforces_cooldown_vision_and_exhaustion_reasons() -> TestResult {
    let inst_a = ProviderInstanceId::new("deepseek-primary")?;
    let inst_b = ProviderInstanceId::new("qwen-coder")?;
    let inst_c = ProviderInstanceId::new("claude-vision")?;
    let scheduler = QuotaFallbackScheduler::new(0);
    let until = scheduler.record_cooldown(inst_a.clone(), 1_000, Some(0));
    assert_eq!(until, 61_000);
    assert!(scheduler.is_cooling_down(&inst_a, 60_999));
    assert!(!scheduler.is_cooling_down(&inst_a, 61_000));

    let chain = vec![
        FallbackCandidate { instance_id: inst_a.clone(), model: "deepseek-v4".into(), supports_vision: None },
        FallbackCandidate { instance_id: inst_b.clone(), model: "qwen3-coder".into(), supports_vision: None },
        FallbackCandidate { instance_id: inst_c.clone(), model: "claude-sonnet-4-5".into(), supports_vision: None },
    ];
    let res = scheduler.schedule_fallback(
        &FallbackRequest {
            failed_instance_id: &inst_a,
            preset_fallback_chain: None,
            global_fallback_chain: &chain,
            has_attachments: true,
            cooldown_minutes: Some(5),
            now_ms: 100_000,
        },
        |_| true,
    );
    assert_eq!(
        res,
        FallbackResolution::Selected {
            selection: chain[2].clone()
        }
    );

    let same_only = vec![FallbackCandidate {
        instance_id: inst_a.clone(),
        model: "deepseek-chat".into(),
        supports_vision: None,
    }];
    let same_res = scheduler.schedule_fallback(
        &FallbackRequest {
            failed_instance_id: &inst_a,
            preset_fallback_chain: Some(&same_only),
            global_fallback_chain: &chain,
            has_attachments: false,
            cooldown_minutes: Some(5),
            now_ms: 100_000,
        },
        |_| true,
    );
    assert!(matches!(
        same_res,
        FallbackResolution::Exhausted {
            reason: FallbackExhaustionReason::SameInstanceCoolingDown,
            ..
        }
    ));

    scheduler.record_cooldown(inst_b.clone(), 100_000, Some(5));
    scheduler.record_cooldown(inst_c.clone(), 100_000, Some(5));
    let all_cool = scheduler.schedule_fallback(
        &FallbackRequest {
            failed_instance_id: &inst_a,
            preset_fallback_chain: None,
            global_fallback_chain: &chain,
            has_attachments: false,
            cooldown_minutes: Some(5),
            now_ms: 100_000,
        },
        |_| true,
    );
    assert!(matches!(
        all_cool,
        FallbackResolution::Exhausted {
            reason: FallbackExhaustionReason::AllCoolingDown,
            ..
        }
    ));

    let none_avail = scheduler.schedule_fallback(
        &FallbackRequest {
            failed_instance_id: &inst_a,
            preset_fallback_chain: None,
            global_fallback_chain: &[],
            has_attachments: false,
            cooldown_minutes: Some(5),
            now_ms: 100_000,
        },
        |_| true,
    );
    assert!(matches!(
        none_avail,
        FallbackResolution::Exhausted {
            reason: FallbackExhaustionReason::NoAvailableCandidate,
            ..
        }
    ));
    Ok(())
}

struct MockDriver {
    meta: ProviderDriverMetadata,
}

impl ProviderDriver for MockDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.meta
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: self.meta.driver_kind.to_owned(),
            available: true,
            reason: None,
            models: vec![String::from("mock-1")],
        }
    }

    fn normalize_raw_frame(&self, raw: &Value) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        let Some(kind) = raw.get("kind").and_then(Value::as_str) else {
            return Err(ProviderCoreError::MalformedFrame {
                driver: self.meta.driver_kind.to_owned(),
                reason: String::from("missing kind"),
            });
        };
        if kind == "msg" {
            return Ok(vec![ProviderAdapterEvent::MessageUpdated {
                driver: self.meta.driver_kind.to_owned(),
                message: raw.clone(),
                extra: Map::new(),
            }]);
        }
        Ok(Vec::new())
    }
}

#[test]
fn replay_ndjson_wildcards_and_driver_replay_work() -> TestResult {
    let ndjson = concat!(
        "{\"type\":\"transcript_start\",\"provider\":\"mock\",\"protocol\":\"json\",\"version\":\"1\",\"scenario\":\"basic\"}\n",
        "\n",
        "{\"type\":\"expect_outbound\",\"label\":\"init\",\"frame\":{\"cwd\":\"<workspace>\",\"requestId\":\"<any>\"}}\n",
        "{\"type\":\"emit_inbound\",\"frame\":{\"kind\":\"msg\",\"text\":\"hello\"},\"afterMs\":5}\n",
        "{\"type\":\"runtime_exit\",\"status\":\"success\"}\n"
    );
    let transcript = parse_replay_ndjson(ndjson)?;
    assert_eq!(transcript.provider, "mock");
    assert_eq!(transcript.entries.len(), 3);

    let materialized = materialize_replay_transcript_workspace(&transcript, "/repo/app");
    if let ReplayEntry::ExpectOutbound { ref frame, .. } = materialized.entries[0] {
        assert_eq!(frame.get("cwd"), Some(&json!("/repo/app")));
        assert!(frame_matches(
            frame,
            &json!({"cwd": "/repo/app", "requestId": 42}),
            Some("/repo/app")
        ));
        assert!(!frame_matches(
            frame,
            &json!({"cwd": "/other", "requestId": 42}),
            Some("/repo/app")
        ));
    } else {
        return Err("expected ExpectOutbound at index 0".into());
    }

    let driver = MockDriver {
        meta: ProviderDriverMetadata {
            driver_kind: "mock",
            display_name: "Mock Driver",
            supports_usage: false,
            capabilities: ProviderCapabilities::default(),
        },
    };
    let req = ProviderTurnRequest {
        thread_id: ThreadId::new("thread:1")?,
        turn_id: TurnId::new("turn:1")?,
        model: String::from("mock-1"),
        prompt: String::from("hi"),
        cwd: Some(PathBuf::from("/repo/app")),
        runtime_mode: RuntimeMode::Auto,
        interaction_mode: InteractionMode::Default,
        read_only: false,
        mcp_endpoint: None,
        mcp_auth_token: None,
        options: Map::new(),
    };
    assert_eq!(req.model, "mock-1");
    assert!(driver.probe_availability().available);

    let events = run_driver_replay(&driver, &transcript)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type(), "message.updated");

    let outbound = vec![json!({"cwd": "/repo/app", "requestId": "req-99"})];
    let verified = run_driver_replay_with_outbound(&driver, &transcript, &outbound, Some("/repo/app"))?;
    assert_eq!(verified.len(), 1);

    assert!(matches!(parse_replay_ndjson("   \n"), Err(ProviderCoreError::ReplayEmpty)));
    assert!(matches!(
        parse_replay_ndjson("{\"type\":\"runtime_exit\",\"status\":\"success\"}"),
        Err(ProviderCoreError::ReplayMissingHeader)
    ));
    Ok(())
}
