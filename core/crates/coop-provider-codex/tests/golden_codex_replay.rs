use std::time::{Duration, Instant};

use coop_primitives::{InteractionMode, RuntimeMode};
use coop_provider_codex::{
    AdditionalContextEntry, ApprovalDecision, ApprovalPolicyContext, CODEX_CLIENT_INFO_NAME,
    CODEX_OPT_OUT_NOTIFICATIONS, CodexDriver, CodexProviderError, CyberAccessProgram,
    InboundFrame, InitializeAction, InitializeGate, InitializeState, JsonRpcError, JsonRpcId,
    JsonRpcRouter, MAX_CONSECUTIVE_STRAY_LINES, PendingTurnTracker, ThreadStartParamsInput,
    TurnStartParamsInput, build_thread_fork_params, build_thread_read_params,
    build_thread_resume_params, build_thread_start_params, build_turn_interrupt_params,
    build_turn_start_params, build_turn_steer_params, codex_app_server_args,
    handle_reverse_request, permissions_response_from_decision, permits_auto_approval,
};
use coop_provider_core::{
    ProviderAdapterEvent, ProviderDriver, ThreadDisposition, TurnTerminalSuccessStatus,
    parse_replay_ndjson, run_driver_replay_with_outbound,
};
use serde_json::{Map, Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn base_ctx(runtime_mode: RuntimeMode, interaction_mode: InteractionMode, read_only: bool) -> ApprovalPolicyContext {
    ApprovalPolicyContext {
        runtime_mode,
        interaction_mode,
        read_only,
        approval_policy: None,
        trusted_mcp_servers: Vec::new(),
        sandbox_type: None,
    }
}

#[test]
fn codex_initialize_gate_and_stray_line_router_replay() -> TestResult {
    let args = codex_app_server_args(&[String::from("--model"), String::from("gpt-5.4")]);
    assert_eq!(args, vec!["app-server", "-c", "thread_unload_delay_secs=0", "--model", "gpt-5.4"]);

    let router = JsonRpcRouter::new(4096);
    let gate = InitializeGate::new(Duration::from_secs(30));
    let t0 = Instant::now();
    let params = InitializeGate::build_initialize_params(CODEX_CLIENT_INFO_NAME, "Co-op Code", "0.2.0");
    assert_eq!(
        params.pointer("/capabilities/optOutNotificationMethods"),
        Some(&json!(CODEX_OPT_OUT_NOTIFICATIONS))
    );

    let action = gate.begin(&router, params.clone(), t0)?;
    let InitializeAction::SendRequest { id, line } = action else {
        return Err("expected SendRequest".into());
    };
    assert_eq!(id, JsonRpcId::Number(1));
    assert!(line.contains("\"method\":\"initialize\""));
    assert_eq!(gate.begin(&router, params, t0)?, InitializeAction::InFlight);

    // Tolerate 100 stray stdout lines, reset counter on valid frame, then accept string IDs.
    for _ in 0..MAX_CONSECUTIVE_STRAY_LINES {
        assert_eq!(router.ingest_line("banner noise")?, None);
    }
    assert_eq!(router.consecutive_stray_lines(), MAX_CONSECUTIVE_STRAY_LINES);
    let str_resp = router.ingest_line(r#"{"id":"1","result":{"userAgent":"codex/0.9"}}"#)?;
    assert!(matches!(str_resp, Some(InboundFrame::Response { method: Some(m), .. }) if m == "initialize"));
    assert_eq!(router.consecutive_stray_lines(), 0);

    let init_notif = gate.handle_response(&router, Ok(&json!({"userAgent":"codex/0.9"})))?;
    let parsed_notif: Value = serde_json::from_str(&init_notif)?;
    assert_eq!(parsed_notif.get("method"), Some(&json!("initialized")));
    assert!(parsed_notif.get("params").is_none());
    assert!(matches!(gate.state(), InitializeState::Initialized { .. }));

    // `-32600` + exact "Already initialized" recovers cleanly.
    let gate2 = InitializeGate::new(Duration::from_secs(30));
    let _ = gate2.begin(&router, json!({}), t0)?;
    let already = JsonRpcError {
        code: -32600,
        message: String::from("Already initialized"),
        data: None,
    };
    let recovered = gate2.handle_response(&router, Err(&already))?;
    assert!(recovered.contains("\"method\":\"initialized\""));

    // 101st consecutive stray line fails loudly.
    for _ in 0..MAX_CONSECUTIVE_STRAY_LINES {
        assert_eq!(router.ingest_line("noise")?, None);
    }
    assert!(matches!(
        router.ingest_line("noise-101"),
        Err(CodexProviderError::StrayLineLimitExceeded { limit: 100 })
    ));

    let tiny_router = JsonRpcRouter::new(16);
    assert!(matches!(
        tiny_router.ingest_line(r#"{"method":"x","params":"too-long"}"#),
        Err(CodexProviderError::FrameTooLarge { limit: 16, .. })
    ));
    Ok(())
}

#[test]
fn codex_multiturn_ndjson_replay_with_steer_and_interrupt() -> TestResult {
    let ndjson = concat!(
        "{\"type\":\"transcript_start\",\"provider\":\"codex\",\"protocol\":\"codex.app-server\",\"version\":\"2026-12\",\"scenario\":\"multiturn_steer_interrupt\"}\n",
        "{\"type\":\"expect_outbound\",\"label\":\"thread_read\",\"frame\":{\"id\":\"<any>\",\"method\":\"thread/read\",\"params\":{\"threadId\":\"thr-1\",\"includeTurns\":false}}}\n",
        "{\"type\":\"expect_outbound\",\"label\":\"turn_1_start\",\"frame\":{\"id\":\"<any>\",\"method\":\"turn/start\",\"params\":{\"threadId\":\"thr-1\",\"cwd\":\"<workspace>\",\"input\":[{\"type\":\"text\",\"text\":\"Inspect repo\"}]}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"turn_1_started\",\"frame\":{\"method\":\"turn/started\",\"params\":{\"threadId\":\"thr-1\",\"turn\":{\"id\":\"turn-1\",\"status\":\"inProgress\"}}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"item_cmd_start\",\"frame\":{\"method\":\"item/started\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"turn-1\",\"item\":{\"id\":\"cmd-1\",\"type\":\"commandExecution\",\"command\":\"ls\"}}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"item_cmd_delta\",\"frame\":{\"method\":\"item/commandExecution/outputDelta\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"turn-1\",\"itemId\":\"cmd-1\",\"delta\":\"README.md\\n\"}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"item_cmd_done\",\"frame\":{\"method\":\"item/completed\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"turn-1\",\"item\":{\"id\":\"cmd-1\",\"type\":\"commandExecution\",\"exitCode\":0}}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"msg_delta\",\"frame\":{\"method\":\"item/agentMessage/delta\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"turn-1\",\"itemId\":\"msg-1\",\"delta\":\"Found README.\"}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"reason_delta\",\"frame\":{\"method\":\"item/reasoning/summaryTextDelta\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"turn-1\",\"itemId\":\"rsn-1\",\"delta\":\"Thinking...\"}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"plan_delta\",\"frame\":{\"method\":\"item/plan/delta\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"turn-1\",\"itemId\":\"pln-1\",\"delta\":\"1. Check docs\"}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"turn_1_done\",\"frame\":{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"thr-1\",\"turn\":{\"id\":\"turn-1\",\"status\":\"completed\"}}}}\n",
        "{\"type\":\"expect_outbound\",\"label\":\"turn_2_steer\",\"frame\":{\"id\":\"<any>\",\"method\":\"turn/steer\",\"params\":{\"threadId\":\"thr-1\",\"expectedTurnId\":\"turn-2\",\"input\":[{\"type\":\"text\",\"text\":\"Stop after tests\"}]}}}\n",
        "{\"type\":\"expect_outbound\",\"label\":\"turn_2_interrupt\",\"frame\":{\"id\":\"<any>\",\"method\":\"turn/interrupt\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"turn-2\"}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"turn_2_interrupted\",\"frame\":{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"thr-1\",\"turn\":{\"id\":\"turn-2\",\"status\":\"interrupted\",\"reason\":\"user_interrupt\"}}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"unknown_ext\",\"frame\":{\"method\":\"vendor/futureEvent\",\"params\":{\"threadId\":\"thr-1\",\"note\":\"keep\"}}}\n",
        "{\"type\":\"emit_inbound\",\"label\":\"turn_3_failed\",\"frame\":{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"thr-1\",\"turn\":{\"id\":\"turn-3\",\"status\":\"failed\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"429\"}}}}}\n",
        "{\"type\":\"runtime_exit\",\"status\":\"success\"}\n"
    );

    let ws = "F:/repo";
    let transcript = parse_replay_ndjson(ndjson)?;
    let outbound = vec![
        json!({"id": 1, "method": "thread/read", "params": build_thread_read_params("thr-1", false)}),
        json!({"id": 2, "method": "turn/start", "params": {"threadId": "thr-1", "cwd": ws, "input": [{"type": "text", "text": "Inspect repo"}]}}),
        json!({"id": 3, "method": "turn/steer", "params": build_turn_steer_params("thr-1", "turn-2", vec![json!({"type": "text", "text": "Stop after tests"})])}),
        json!({"id": 4, "method": "turn/interrupt", "params": build_turn_interrupt_params("thr-1", "turn-2")}),
    ];

    let driver = CodexDriver::new().with_availability(true, None, vec![String::from("gpt-5.4")]);
    assert!(driver.probe_availability().available);
    let events = run_driver_replay_with_outbound(&driver, &transcript, &outbound, Some(ws))?;
    assert_eq!(events.len(), 11);
    assert_eq!(events[0].event_type(), "provider_turn.updated");
    assert_eq!(events[1].event_type(), "turn_item.updated");
    assert_eq!(events[2].event_type(), "command_output.delta");
    assert_eq!(events[3].event_type(), "turn_item.updated");
    assert_eq!(events[4].event_type(), "message.updated");
    assert_eq!(events[5].event_type(), "turn_item.updated");
    assert_eq!(events[6].event_type(), "plan.updated");
    assert!(matches!(
        &events[7],
        ProviderAdapterEvent::TurnTerminalCompleted {
            status: TurnTerminalSuccessStatus::Completed,
            thread_disposition: ThreadDisposition::Reusable,
            ..
        }
    ));
    assert!(matches!(
        &events[8],
        ProviderAdapterEvent::TurnTerminalCompleted {
            status: TurnTerminalSuccessStatus::Interrupted,
            reason: Some(r),
            ..
        } if r == "user_interrupt"
    ));
    assert_eq!(events[9].event_type(), "diagnostic.log");
    assert!(matches!(
        &events[10],
        ProviderAdapterEvent::TurnTerminalFailed { failure, .. }
        if failure.code.as_deref() == Some("rate_limit_exceeded") && failure.message == "429"
    ));
    Ok(())
}

#[test]
fn codex_turn_started_and_completed_before_rpc_reply_correlate_cleanly() {
    let tracker = PendingTurnTracker::new();
    // Race 1: turn/started arrives before turn/start RPC reply.
    tracker.register_pending("thr-a", "app-turn-1", "att-1");
    let started = tracker.on_turn_started("thr-a", "nat-1");
    assert_eq!(started.as_ref().map(|r| r.app_turn_id.as_str()), Some("app-turn-1"));
    assert_eq!(started.as_ref().and_then(|r| r.native_turn_id.as_deref()), Some("nat-1"));
    let reply = tracker.on_turn_start_reply("thr-a", "nat-1");
    assert_eq!(reply.as_ref().map(|r| r.attempt_id.as_str()), Some("att-1"));
    assert!(tracker.active_turn("nat-1").is_some());
    let done = tracker.on_turn_completed("thr-a", "nat-1");
    assert_eq!(done.as_ref().map(|r| r.completed), Some(true));
    assert!(tracker.active_turn("nat-1").is_none());

    // Race 2: turn/completed arrives before both turn/started and turn/start RPC reply.
    tracker.register_pending("thr-b", "app-turn-2", "att-2");
    let early_done = tracker.on_turn_completed("thr-b", "nat-2");
    assert_eq!(early_done.as_ref().map(|r| (r.app_turn_id.as_str(), r.completed)), Some(("app-turn-2", true)));
    let late_started = tracker.on_turn_started("thr-b", "nat-2");
    assert_eq!(late_started.as_ref().map(|r| r.completed), Some(true));
    let late_reply = tracker.on_turn_start_reply("thr-b", "nat-2");
    assert_eq!(late_reply.as_ref().map(|r| r.app_turn_id.as_str()), Some("app-turn-2"));
}

#[test]
fn codex_non_generated_extension_fields_and_thread_lifecycle_builders() -> TestResult {
    let mut extra = Map::new();
    extra.insert(String::from("personality"), json!("concise"));
    let thread_params = build_thread_start_params(&ThreadStartParamsInput {
        cwd: Some(String::from("/repo")),
        model: Some(String::from("gpt-5.4")),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        read_only: true,
        is_delegated_subagent: true,
        approval_policy: None,
        sandbox_policy: None,
        mcp_servers: Some(json!({"coop-code": {"url": "http://127.0.0.1:9999"}})),
        extra,
    });
    assert_eq!(thread_params.get("threadSource"), Some(&json!("subagent")));
    assert_eq!(thread_params.get("approvalPolicy"), Some(&json!("untrusted")));
    assert_eq!(thread_params.pointer("/sandboxPolicy/type"), Some(&json!("readOnly")));
    assert_eq!(thread_params.pointer("/collaborationMode/mode"), Some(&json!("plan")));

    let mut additional_context = Map::new();
    additional_context.insert(
        String::from("handoff"),
        serde_json::to_value(AdditionalContextEntry::untrusted("prior summary"))?,
    );
    let turn_params = build_turn_start_params(&TurnStartParamsInput {
        thread_id: String::from("thr-1"),
        input: vec![json!({"type": "text", "text": "Continue"})],
        cwd: Some(String::from("/repo")),
        model: Some(String::from("gpt-5.4")),
        summary: None,
        runtime_mode: RuntimeMode::Auto,
        interaction_mode: InteractionMode::Plan,
        read_only: false,
        approval_policy: None,
        sandbox_policy: None,
        effort: Some(String::from("high")),
        service_tier: Some(String::from("fast")),
        collaboration_mode: None,
        additional_context: Some(additional_context),
        cyber_access_program: Some(CyberAccessProgram(json!({"enabled": true}))),
    });
    assert_eq!(turn_params.get("summary"), Some(&json!("auto")));
    assert_eq!(turn_params.get("approvalsReviewer"), Some(&json!("auto_review")));
    assert_eq!(turn_params.pointer("/collaborationMode/mode"), Some(&json!("plan")));
    assert_eq!(turn_params["sandboxPolicy"]["type"], "readOnly");
    assert_eq!(
        turn_params.pointer("/collaborationMode/settings/reasoning_effort"),
        Some(&json!("high"))
    );
    assert_eq!(turn_params.pointer("/additionalContext/handoff/kind"), Some(&json!("untrusted")));
    assert_eq!(turn_params.pointer("/cyberAccessProgram/enabled"), Some(&json!(true)));

    let steer = build_turn_steer_params("thr-1", "turn-1", vec![json!({"type": "text", "text": "nudge"})]);
    assert!(steer.get("additionalContext").is_none());
    assert_eq!(steer.get("expectedTurnId"), Some(&json!("turn-1")));

    let fork = build_thread_fork_params("thr-1", Some("turn-3"), &Map::new());
    assert_eq!(fork.get("excludeTurns"), Some(&json!(true)));
    assert_eq!(fork.get("lastTurnId"), Some(&json!("turn-3")));

    let resume = build_thread_resume_params("thr-1", &Map::new());
    assert_eq!(resume.get("threadId"), Some(&json!("thr-1")));
    Ok(())
}

#[test]
fn codex_all_7_reverse_approvals_and_read_only_hard_deny() -> TestResult {
    let full = base_ctx(RuntimeMode::FullAccess, InteractionMode::Default, false);
    let ro_full = base_ctx(RuntimeMode::FullAccess, InteractionMode::Default, true);
    let plan_full = base_ctx(RuntimeMode::FullAccess, InteractionMode::Plan, false);
    let ro_sandbox = ApprovalPolicyContext {
        sandbox_type: Some(String::from("readOnly")),
        ..full.clone()
    };
    assert!(permits_auto_approval(&full));
    assert!(!permits_auto_approval(&ro_full));
    assert!(!permits_auto_approval(&plan_full));
    assert!(!permits_auto_approval(&ro_sandbox));

    // Read-only hard-denies even explicit Accept override across approval methods.
    for method in [
        "item/commandExecution/requestApproval",
        "item/fileChange/requestApproval",
    ] {
        let out = handle_reverse_request(method, &json!({"itemId": "i1"}), &ro_full, Some(ApprovalDecision::Accept), None)?;
        assert_eq!(
            out,
            coop_provider_codex::ReverseApprovalOutcome::Responded {
                method: coop_provider_codex::ApprovalRequestMethod::from_wire(method)
                    .ok_or("unknown method")?,
                response: json!({"decision": "decline"}),
                auto_approved: false,
                hard_denied: true,
            }
        );
    }

    let perm_params = json!({"itemId": "p1", "permissions": {"network": true}});
    assert_eq!(
        permissions_response_from_decision(ApprovalDecision::AcceptForSession, &json!({"network": true})),
        json!({"permissions": {"network": true}, "scope": "session"})
    );
    let perm_denied = handle_reverse_request("item/permissions/requestApproval", &perm_params, &ro_sandbox, None, None)?;
    assert!(matches!(
        perm_denied,
        coop_provider_codex::ReverseApprovalOutcome::Responded { response, hard_denied: true, auto_approved: false, .. }
        if response == json!({"permissions": {}, "scope": "turn"})
    ));

    let url_elicit = handle_reverse_request(
        "mcpServer/elicitation/request",
        &json!({"mode": "url", "serverName": "browser"}),
        &full,
        Some(ApprovalDecision::Accept),
        None,
    )?;
    assert!(matches!(
        url_elicit,
        coop_provider_codex::ReverseApprovalOutcome::Responded { response, .. }
        if response == json!({"action": "cancel"})
    ));

    let form_elicit = handle_reverse_request(
        "mcpServer/elicitation/request",
        &json!({"mode": "form", "requestedSchema": {"type": "object", "properties": {"choice": {"enum": ["allow_once", "allow_session"]}}, "required": ["choice"]}}),
        &full,
        Some(ApprovalDecision::AcceptForSession),
        None,
    )?;
    assert!(matches!(
        form_elicit,
        coop_provider_codex::ReverseApprovalOutcome::Responded { response, .. }
        if response.pointer("/content/choice") == Some(&json!("allow_session"))
            && response.pointer("/_meta/persist") == Some(&json!("session"))
    ));

    for legacy in ["execCommandApproval", "applyPatchApproval"] {
        let out = handle_reverse_request(legacy, &json!({"callId": "c1"}), &plan_full, Some(ApprovalDecision::Accept), None)?;
        assert!(matches!(
            out,
            coop_provider_codex::ReverseApprovalOutcome::Responded { response, hard_denied: true, .. }
            if response == json!({"decision": {"denied": {"rejection": "User declined the request."}}})
        ));
    }

    let mut answers = Map::new();
    answers.insert(String::from("q1"), json!(["yes", "now"]));
    let user_input = handle_reverse_request("item/tool/requestUserInput", &json!({"itemId": "u1"}), &full, None, Some(&answers))?;
    assert!(matches!(
        user_input,
        coop_provider_codex::ReverseApprovalOutcome::Responded { response, .. }
        if response == json!({"answers": {"q1": {"answers": ["yes", "now"]}}})
    ));
    Ok(())
}
