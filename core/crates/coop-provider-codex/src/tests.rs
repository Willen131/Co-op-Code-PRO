use std::time::{Duration, Instant};

use coop_primitives::{InteractionMode, RuntimeMode};
use coop_provider_core::{ProviderAdapterEvent, ProviderDriver, TurnTerminalSuccessStatus};
use serde_json::{Map, Value, json};

use crate::{
    ApprovalDecision, ApprovalPolicyContext, ApprovalRequestMethod, CodexDriver,
    CodexProviderError, CollaborationMode, CyberAccessProgram, InboundFrame, InitializeAction,
    InitializeGate, InitializeState, JsonRpcError, JsonRpcId, JsonRpcRouter,
    MAX_CONSECUTIVE_STRAY_LINES, PendingTurnTracker, ReverseApprovalOutcome,
    ThreadStartParamsInput, TurnStartParamsInput, build_thread_fork_params,
    build_thread_read_params, build_thread_resume_params, build_thread_start_params,
    build_turn_interrupt_params, build_turn_start_params, build_turn_steer_params,
    codex_app_server_args, handle_reverse_request, permits_auto_approval,
};

#[test]
fn launch_args_and_unknown_method_error() {
    let args = codex_app_server_args(&[String::from("--profile"), String::from("dev")]);
    assert_eq!(
        args,
        vec![
            "app-server",
            "-c",
            "thread_unload_delay_secs=0",
            "--profile",
            "dev"
        ]
    );
    let err = CodexProviderError::UnknownMethod {
        method: String::from("item/tool/call"),
    };
    assert_eq!(
        err.to_string(),
        "codex app-server sent unknown JSON-RPC method `item/tool/call`"
    );
}

#[test]
fn router_ids_byte_cap_and_stray_line_budget() -> Result<(), CodexProviderError> {
    let router = JsonRpcRouter::new(256);
    let (id1, req1) = router.encode_request("thread/read", Some(json!({"threadId": "t1"})))?;
    let (id2, req2) = router.encode_request("thread/list", None)?;
    assert_eq!(id1, JsonRpcId::Number(1));
    assert_eq!(id2, JsonRpcId::Number(2));
    assert!(req1.contains("\"id\":1"));
    assert!(!req2.contains("\"params\""));
    assert_eq!(router.pending_count(), 2);

    let resp_num = router.ingest_line(r#"{"id":1,"result":{"ok":true}}"#)?;
    assert!(matches!(
        resp_num,
        Some(InboundFrame::Response {
            id: JsonRpcId::Number(1),
            method: Some(_),
            ..
        })
    ));
    let req_str =
        router.ingest_line(r#"{"id":"srv-9","method":"execCommandApproval","params":{}}"#)?;
    assert!(matches!(
        req_str,
        Some(InboundFrame::Request {
            id: JsonRpcId::String(ref s),
            ref method,
            ..
        }) if s == "srv-9" && method == "execCommandApproval"
    ));

    for _ in 0..MAX_CONSECUTIVE_STRAY_LINES {
        assert_eq!(router.ingest_line("not json noise")?, None);
    }
    assert_eq!(
        router.consecutive_stray_lines(),
        MAX_CONSECUTIVE_STRAY_LINES
    );
    let valid = router.ingest_line(r#"{"method":"custom/ping","extraField":42}"#)?;
    assert!(matches!(valid, Some(InboundFrame::Notification { .. })));
    assert_eq!(router.consecutive_stray_lines(), 0);

    for _ in 0..MAX_CONSECUTIVE_STRAY_LINES {
        assert_eq!(router.ingest_line("{\"no_method\":1}")?, None);
    }
    let overflow = router.ingest_line("101st stray line");
    assert!(matches!(
        overflow,
        Err(CodexProviderError::StrayLineLimitExceeded { limit: 100 })
    ));

    let too_big = "x".repeat(300);
    assert!(matches!(
        router.ingest_line(&too_big),
        Err(CodexProviderError::FrameTooLarge {
            limit: 256,
            actual: 300
        })
    ));
    Ok(())
}

#[test]
fn initialize_single_flight_recovery_and_timeout() -> Result<(), CodexProviderError> {
    let router = JsonRpcRouter::default();
    let gate = InitializeGate::new(Duration::from_secs(30));
    let t0 = Instant::now();
    let params = InitializeGate::build_initialize_params("coop_code", "Co-op Code", "0.2.0");
    assert_eq!(params["capabilities"]["experimentalApi"], json!(true));
    assert_eq!(
        params["capabilities"]["optOutNotificationMethods"],
        json!(["turn/diff/updated"])
    );

    let first = gate.begin(&router, params.clone(), t0)?;
    assert!(matches!(first, InitializeAction::SendRequest { .. }));
    let second = gate.begin(&router, params.clone(), t0 + Duration::from_secs(1))?;
    assert_eq!(second, InitializeAction::InFlight);

    let err_already = JsonRpcError {
        code: -32600,
        message: String::from("Already initialized"),
        data: None,
    };
    let notif = gate.handle_response(&router, Err(&err_already))?;
    assert_eq!(notif, r#"{"method":"initialized"}"#);
    assert!(matches!(gate.state(), InitializeState::Initialized { .. }));
    assert_eq!(
        gate.begin(&router, params.clone(), t0)?,
        InitializeAction::AlreadyInitialized
    );

    let gate_to = InitializeGate::new(Duration::from_secs(30));
    let _ = gate_to.begin(&router, params, t0)?;
    assert!(matches!(
        gate_to.check_timeout(t0 + Duration::from_secs(30)),
        Err(CodexProviderError::InitializeTimeout { secs: 30 })
    ));
    Ok(())
}

#[test]
fn thread_and_turn_builders_include_required_extension_fields() {
    let start_thread = build_thread_start_params(&ThreadStartParamsInput {
        cwd: Some(String::from("/repo")),
        model: Some(String::from("gpt-5")),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        read_only: true,
        is_delegated_subagent: true,
        ..ThreadStartParamsInput::default()
    });
    assert_eq!(start_thread["threadSource"], json!("subagent"));
    assert_eq!(start_thread["sandboxPolicy"], json!({"type": "readOnly"}));
    assert_eq!(start_thread["collaborationMode"], json!({"mode": "plan"}));
    let plan = build_thread_start_params(&ThreadStartParamsInput {
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Plan,
        sandbox_policy: Some(json!({"type":"dangerFullAccess"})),
        ..Default::default()
    });
    assert_eq!(plan["sandboxPolicy"]["type"], "readOnly");

    let extra = Map::new();
    assert_eq!(
        build_thread_resume_params("t1", &extra)["threadId"],
        json!("t1")
    );
    assert_eq!(
        build_thread_read_params("t1", false),
        json!({"threadId": "t1", "includeTurns": false})
    );
    let forked = build_thread_fork_params("t1", Some("turn-0"), &extra);
    assert_eq!(forked["excludeTurns"], json!(true));
    assert_eq!(forked["lastTurnId"], json!("turn-0"));

    let mut add_ctx = Map::new();
    add_ctx.insert(
        String::from("coop"),
        json!({"kind": "untrusted", "value": "hello"}),
    );
    let turn = build_turn_start_params(&TurnStartParamsInput {
        thread_id: String::from("t1"),
        input: vec![json!({"type": "text", "text": "hi"})],
        cwd: Some(String::from("/repo")),
        model: Some(String::from("gpt-5")),
        summary: None,
        runtime_mode: RuntimeMode::Auto,
        interaction_mode: InteractionMode::Default,
        read_only: false,
        approval_policy: None,
        sandbox_policy: None,
        effort: Some(String::from("high")),
        service_tier: Some(String::from("priority")),
        collaboration_mode: Some(CollaborationMode {
            mode: InteractionMode::Default,
            settings: None,
        }),
        additional_context: Some(add_ctx),
        cyber_access_program: Some(CyberAccessProgram(json!("standard"))),
    });
    assert_eq!(turn["collaborationMode"]["mode"], json!("default"));
    assert_eq!(turn["additionalContext"]["coop"]["value"], json!("hello"));
    assert_eq!(turn["cyberAccessProgram"], json!("standard"));
    assert_eq!(turn["approvalsReviewer"], json!("auto_review"));
    assert_eq!(
        build_turn_steer_params(
            "t1",
            "turn-1",
            vec![json!({"type": "text", "text": "more"})]
        )["expectedTurnId"],
        json!("turn-1")
    );
    assert_eq!(
        build_turn_interrupt_params("t1", "turn-1"),
        json!({"threadId": "t1", "turnId": "turn-1"})
    );
}

#[test]
fn pending_turn_tracker_correlates_early_start_and_completion() {
    let tracker = PendingTurnTracker::new();
    tracker.register_pending("thr-1", "app-turn-1", "attempt-1");
    let started = tracker.on_turn_started("thr-1", "native-turn-1");
    assert_eq!(
        started.as_ref().map(|r| r.app_turn_id.as_str()),
        Some("app-turn-1")
    );
    let reply = tracker.on_turn_start_reply("thr-1", "native-turn-1");
    assert_eq!(
        reply.as_ref().map(|r| r.native_turn_id.as_deref()),
        Some(Some("native-turn-1"))
    );
    let done = tracker.on_turn_completed("thr-1", "native-turn-1");
    assert_eq!(done.as_ref().map(|r| r.completed), Some(true));
    assert_eq!(tracker.active_turn("native-turn-1"), None);

    tracker.register_pending("thr-2", "app-turn-2", "attempt-2");
    let early_done = tracker.on_turn_completed("thr-2", "native-turn-2");
    assert_eq!(early_done.as_ref().map(|r| r.completed), Some(true));
    let late_reply = tracker.on_turn_start_reply("thr-2", "native-turn-2");
    assert_eq!(late_reply.as_ref().map(|r| r.completed), Some(true));
    assert_eq!(tracker.active_turn("native-turn-2"), None);
}

#[test]
fn reverse_approval_handlers_cover_all_seven_methods_and_hard_deny()
-> Result<(), CodexProviderError> {
    let full_ctx = ApprovalPolicyContext {
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        read_only: false,
        approval_policy: Some(String::from("never")),
        trusted_mcp_servers: Vec::new(),
        sandbox_type: Some(String::from("dangerFullAccess")),
    };
    let read_only_ctx = ApprovalPolicyContext {
        read_only: true,
        ..full_ctx.clone()
    };
    let plan_ctx = ApprovalPolicyContext {
        interaction_mode: InteractionMode::Plan,
        ..full_ctx.clone()
    };
    assert!(permits_auto_approval(&full_ctx));
    assert!(!permits_auto_approval(&read_only_ctx));
    assert!(!permits_auto_approval(&plan_ctx));

    let cmd = handle_reverse_request(
        "item/commandExecution/requestApproval",
        &json!({"itemId": "i1"}),
        &read_only_ctx,
        Some(ApprovalDecision::Accept),
        None,
    )?;
    assert!(matches!(
        cmd,
        ReverseApprovalOutcome::Responded {
            method: ApprovalRequestMethod::CommandExecutionRequestApproval,
            response,
            hard_denied: true,
            ..
        } if response == json!({"decision": "decline"})
    ));

    let fc = handle_reverse_request(
        "item/fileChange/requestApproval",
        &json!({"itemId": "i2"}),
        &plan_ctx,
        None,
        None,
    )?;
    assert!(matches!(
        fc,
        ReverseApprovalOutcome::Responded { response, hard_denied: true, .. }
            if response == json!({"decision": "decline"})
    ));

    let perm = handle_reverse_request(
        "item/permissions/requestApproval",
        &json!({"itemId": "i3", "permissions": {"fileSystem": {"write": ["src"]}}}),
        &full_ctx,
        Some(ApprovalDecision::AcceptForSession),
        None,
    )?;
    assert!(matches!(
        perm,
        ReverseApprovalOutcome::Responded { response, .. }
            if response["scope"] == json!("session")
    ));

    let elicit = handle_reverse_request(
        "mcpServer/elicitation/request",
        &json!({"serverName": "demo", "mode": "url", "elicitationId": "e1"}),
        &full_ctx,
        Some(ApprovalDecision::Accept),
        None,
    )?;
    assert!(matches!(
        elicit,
        ReverseApprovalOutcome::Responded { response, .. } if response == json!({"action": "cancel"})
    ));

    let exec = handle_reverse_request(
        "execCommandApproval",
        &json!({"callId": "c1"}),
        &full_ctx,
        Some(ApprovalDecision::Accept),
        None,
    )?;
    assert!(matches!(
        exec,
        ReverseApprovalOutcome::Responded { response, auto_approved: false, .. }
            if response == json!({"decision": "approved"})
    ));

    let patch = handle_reverse_request(
        "applyPatchApproval",
        &json!({"callId": "c2"}),
        &read_only_ctx,
        Some(ApprovalDecision::Accept),
        None,
    )?;
    assert!(matches!(
        patch,
        ReverseApprovalOutcome::Responded { response, hard_denied: true, .. }
            if response["decision"]["denied"].is_object()
    ));

    let mut answers = Map::new();
    answers.insert(String::from("q1"), json!(["yes"]));
    let user_input = handle_reverse_request(
        "item/tool/requestUserInput",
        &json!({"itemId": "u1"}),
        &full_ctx,
        None,
        Some(&answers),
    )?;
    assert!(matches!(
        user_input,
        ReverseApprovalOutcome::Responded { response, .. }
            if response == json!({"answers": {"q1": {"answers": ["yes"]}}})
    ));
    Ok(())
}

#[test]
fn driver_normalizes_codex_notifications_and_preserves_unknown_fields()
-> Result<(), coop_provider_core::ProviderCoreError> {
    let driver = CodexDriver::new().with_availability(true, None, vec![String::from("gpt-5")]);
    assert_eq!(driver.metadata().driver_kind, "codex");
    assert!(driver.probe_availability().available);
    assert!(
        driver
            .metadata()
            .capabilities
            .approvals
            .supports_apply_patch_approval
    );

    let frames: Vec<(Value, &str)> = vec![
        (
            json!({"method": "item/started", "params": {"threadId": "t1", "turnId": "r1", "item": {"id": "i1", "type": "commandExecution"}}, "customTop": "keep"}),
            "turn_item.updated",
        ),
        (
            json!({"method": "item/completed", "params": {"threadId": "t1", "turnId": "r1", "item": {"id": "i1", "type": "agentMessage"}}, "meta": 1}),
            "turn_item.updated",
        ),
        (
            json!({"method": "item/agentMessage/delta", "params": {"threadId": "t1", "turnId": "r1", "itemId": "m1", "delta": "hi", "vendorTag": "v"}}),
            "message.updated",
        ),
        (
            json!({"method": "item/reasoning/delta", "params": {"threadId": "t1", "turnId": "r1", "itemId": "rs1", "delta": "think"}}),
            "turn_item.updated",
        ),
        (
            json!({"method": "item/plan/delta", "params": {"threadId": "t1", "turnId": "r1", "itemId": "p1", "delta": "- step"}}),
            "plan.updated",
        ),
        (
            json!({"method": "item/commandExecution/outputDelta", "params": {"threadId": "t1", "turnId": "r1", "itemId": "c1", "delta": "out\n"}}),
            "command_output.delta",
        ),
        (
            json!({"method": "turn/started", "params": {"threadId": "t1", "turn": {"id": "r1", "status": "inProgress"}}}),
            "provider_turn.updated",
        ),
        (
            json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "r1", "status": "completed"}}}),
            "turn.terminal.completed",
        ),
        (
            json!({"method": "future/unknown", "params": {"foo": "bar"}}),
            "diagnostic.log",
        ),
    ];

    for (frame, expected_type) in frames {
        let events = driver.normalize_raw_frame(&frame)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type(), expected_type);
        if expected_type == "message.updated" {
            assert_eq!(events[0].extra().get("vendorTag"), Some(&json!("v")));
        }
        if expected_type == "turn.terminal.completed" {
            assert!(matches!(
                &events[0],
                ProviderAdapterEvent::TurnTerminalCompleted {
                    status: TurnTerminalSuccessStatus::Completed,
                    ..
                }
            ));
        }
    }
    Ok(())
}

#[test]
fn fresh_and_resumed_threads_merge_overrides_without_replacing_other_mcp_servers() {
    let extra = Map::from_iter([(
        "config".to_owned(),
        json!({
            "mcp_servers.custom": {"command":"custom"},
            "mcp_servers.coop-code-direct": {"url":"stale"},
            "features.custom": true
        }),
    )]);
    let mcp = crate::build_codex_mcp_server_config("test-endpoint", None, &["task_plan"]);
    for params in [
        build_thread_start_params(&ThreadStartParamsInput {
            extra: extra.clone(),
            mcp_servers: Some(mcp.clone()),
            ..Default::default()
        }),
        crate::build_thread_resume_params_from_input(&crate::ThreadResumeParamsInput {
            thread_id: "t".into(),
            extra: extra.clone(),
            mcp_servers: Some(mcp.clone()),
            ..Default::default()
        }),
        crate::build_thread_resume_params_with_mcp("t", Some(&mcp), &extra),
    ] {
        let config = &params["config"];
        assert_eq!(config["features.custom"], true);
        assert_eq!(config["tools.update_plan.enabled"], true);
        assert_eq!(config["mcp_optional_startup_grace_ms"], 10_000);
        assert_eq!(config["features.concurrent_reasoning_summaries"], true);
        assert_eq!(config["features.default_mode_request_user_input"], true);
        assert_eq!(config["mcp_servers.custom"]["command"], "custom");
        assert_eq!(config["mcp_servers.coop-code"], mcp["coop-code"]);
        assert_eq!(
            config["mcp_servers.coop-code-direct"],
            mcp["coop-code-direct"]
        );
        assert_eq!(params["mcpServers"], mcp);
        assert!(config.get("mcp_servers").is_none());
    }
}

#[test]
fn thread_start_and_resume_inject_mcp_servers_and_normalize_reasoning_tool_deltas()
-> Result<(), Box<dyn std::error::Error>> {
    let mcp = crate::build_codex_mcp_server_config(
        "http://127.0.0.1:4200/mcp",
        Some("secret-tok"),
        &["coop_background_wait"],
    );
    let start_params = build_thread_start_params(&ThreadStartParamsInput {
        cwd: Some(String::from("/repo")),
        mcp_servers: Some(mcp.clone()),
        ..ThreadStartParamsInput::default()
    });
    assert_eq!(
        start_params["config"]["mcp_servers.coop-code"]["url"],
        json!("http://127.0.0.1:4200/mcp")
    );
    assert_eq!(
        start_params["config"]["mcp_servers.coop-code-direct"]["enabled_tools"],
        json!(["coop_background_wait"])
    );

    let resume_params =
        crate::build_thread_resume_params_from_input(&crate::ThreadResumeParamsInput {
            thread_id: String::from("thr-42"),
            cwd: Some(String::from("/repo")),
            mcp_servers: Some(mcp.clone()),
            ..crate::ThreadResumeParamsInput::default()
        });
    assert_eq!(resume_params["threadId"], json!("thr-42"));
    assert_eq!(
        resume_params["config"]["mcp_servers.coop-code"]["http_headers"]["Authorization"],
        json!("Bearer secret-tok")
    );
    assert_eq!(
        resume_params["mcpServers"]["coop-code-direct"]["omit_tools_from"],
        json!(["code_mode", "deferred"])
    );

    let resume_compat =
        crate::build_thread_resume_params_with_mcp("thr-99", Some(&mcp), &Map::new());
    assert_eq!(resume_compat["threadId"], json!("thr-99"));
    assert!(resume_compat["config"]["mcp_servers.coop-code"].is_object());

    let driver = CodexDriver::new();
    let r_sum = driver.normalize_raw_frame(&json!({
        "method": "item/reasoning/summaryTextDelta",
        "params": {"threadId": "t1", "turnId": "r1", "itemId": "rs1", "summaryIndex": 2, "delta": "step"}
    }))?;
    assert!(matches!(
        &r_sum[0],
        ProviderAdapterEvent::TurnItemUpdated { turn_item, .. }
            if turn_item["part"] == json!("summary") && turn_item["summaryIndex"] == json!(2) && turn_item["delta"] == json!("step")
    ));
    let fc_delta = driver.normalize_raw_frame(&json!({
        "method": "item/fileChange/outputDelta",
        "params": {"threadId": "t1", "turnId": "r1", "itemId": "fc1", "delta": "+line\n"}
    }))?;
    assert!(matches!(
        &fc_delta[0],
        ProviderAdapterEvent::TurnItemUpdated { turn_item, .. }
            if turn_item["type"] == json!("fileChange") && turn_item["delta"] == json!("+line\n")
    ));
    let mcp_prog = driver.normalize_raw_frame(&json!({
        "method": "item/mcpToolCall/progress",
        "params": {"threadId": "t1", "turnId": "r1", "itemId": "m1", "message": "working", "progress": 50}
    }))?;
    assert!(matches!(
        &mcp_prog[0],
        ProviderAdapterEvent::TurnItemUpdated { turn_item, .. }
            if turn_item["type"] == json!("mcpToolCall") && turn_item["progress"] == json!(50)
    ));
    let plan_upd = driver.normalize_raw_frame(&json!({
        "method": "turn/plan/updated",
        "params": {"threadId": "t1", "turnId": "r1", "plan": [{"step": "test", "status": "inProgress"}]}
    }))?;
    assert!(
        matches!(&plan_upd[0], ProviderAdapterEvent::PlanUpdated { plan, .. } if plan["plan"].is_array())
    );
    let fail_info = driver.normalize_raw_frame(&json!({
        "method": "turn/completed",
        "params": {"threadId": "t1", "turn": {"id": "r1", "status": "failed", "error": {"message": "quota", "codexErrorInfo": "UsageLimitExceeded"}}}
    }))?;
    assert!(matches!(
        &fail_info[0],
        ProviderAdapterEvent::TurnTerminalFailed { failure, .. }
            if failure.code.as_deref() == Some("UsageLimitExceeded") && failure.message == "quota"
                && failure.class == coop_provider_core::ProviderFailureClass::UsageLimit
                && failure.retryable == Some(true)
    ));
    Ok(())
}

#[test]
fn cancelled_and_secret_questions_never_echo_answers_or_auto_fill_forms()
-> Result<(), CodexProviderError> {
    let policy = ApprovalPolicyContext {
        runtime_mode: RuntimeMode::FullAccess,
        trusted_mcp_servers: vec!["trusted".into()],
        ..Default::default()
    };
    let answers = Map::from_iter([("q".to_owned(), json!("old"))]);
    for (secret, decision) in [(true, None), (false, Some(ApprovalDecision::Cancel))] {
        let params = json!({"questions":[{"id":"q","isSecret":secret}]});
        assert!(
            matches!(handle_reverse_request("item/tool/requestUserInput",&params,&policy,decision,Some(&answers))?,
            ReverseApprovalOutcome::Responded {response,..} if response == json!({"answers":{}}))
        );
    }
    let form = json!({"serverName":"trusted","mode":"form","requestedSchema":{"type":"object",
        "properties":{"count":{"type":"integer","default":5}}}});
    assert!(crate::approvals::needs_elicitation_input(&form));
    assert!(
        matches!(handle_reverse_request("mcpServer/elicitation/request",&form,&policy,None,None)?,
        ReverseApprovalOutcome::Responded {response,auto_approved:false,..} if response == json!({"action":"cancel"}))
    );
    Ok(())
}

#[test]
fn mcp_auto_approval_requires_injected_name_and_fillable_form() -> Result<(), CodexProviderError> {
    let method = "mcpServer/elicitation/request";
    let ctx = ApprovalPolicyContext {
        runtime_mode: RuntimeMode::FullAccess,
        trusted_mcp_servers: vec!["coop-code".into()],
        ..Default::default()
    };
    let form = json!({"serverName":"coop-code","mode":"form"});
    let session = json!({"serverName":"coop-code","mode":"form","requestedSchema":{
        "properties":{"scope":{"oneOf":[{"const":"once"},{"const":"session"}]}},
        "required":["scope"]}});
    for (params, expected) in [
        (form.clone(), json!({"action":"accept"})),
        (
            session,
            json!({"action":"accept","content":{"scope":"session"},"_meta":{"persist":"session"}}),
        ),
        (
            json!({"serverName":"coop-code","_meta":{"persist":"always"}}),
            json!({"action":"accept"}),
        ),
    ] {
        assert!(
            matches!(handle_reverse_request(method,&params,&ctx,None,None)?,
            ReverseApprovalOutcome::Responded {response,auto_approved:true,hard_denied:false,..}
                if response == expected)
        );
    }
    for (policy, name) in [
        (
            ApprovalPolicyContext {
                trusted_mcp_servers: vec![],
                ..ctx.clone()
            },
            "coop-code",
        ),
        (
            ApprovalPolicyContext {
                runtime_mode: RuntimeMode::Auto,
                ..ctx.clone()
            },
            "coop-code",
        ),
        (ctx.clone(), "computer-use"),
        (ctx.clone(), "coop-code "),
    ] {
        assert!(
            matches!(handle_reverse_request(method,&json!({"mode":"form","serverName":name}),&policy,None,None)?,
            ReverseApprovalOutcome::NeedsUserInput{native_request_id,..} if native_request_id == name)
        );
    }
    let url = json!({"serverName":"coop-code","mode":"url"});
    for params in [
        url.clone(),
        json!({"serverName":"coop-code","mode":"form","url":"https://example.invalid"}),
        json!({"serverName":"coop-code","mode":"form",
        "requestedSchema":{"required":["secret"],"properties":{"secret":{"type":"string"}}}}),
    ] {
        assert!(
            matches!(handle_reverse_request(method,&params,&ctx,None,None)?,
            ReverseApprovalOutcome::Responded {response,auto_approved:false,hard_denied:false,..}
                if response == json!({"action":"cancel"}))
        );
        assert_eq!(crate::describe_mcp_elicitation(&params).options.len(), 2);
    }
    for policy in [
        ApprovalPolicyContext {
            read_only: true,
            ..ctx.clone()
        },
        ApprovalPolicyContext {
            interaction_mode: InteractionMode::Plan,
            ..ctx.clone()
        },
        ApprovalPolicyContext {
            sandbox_type: Some("readOnly".into()),
            ..ctx.clone()
        },
    ] {
        for params in [&form, &url] {
            assert!(
                matches!(handle_reverse_request(method,params,&policy,None,None)?,
                ReverseApprovalOutcome::Responded {response,auto_approved:false,hard_denied:true,..}
                    if response == json!({"action":"decline"}))
            );
        }
        assert!(
            matches!(handle_reverse_request(method,&url,&policy,Some(ApprovalDecision::Cancel),None)?,
            ReverseApprovalOutcome::Responded {response,..} if response["action"]=="cancel")
        );
    }
    assert!(
        matches!(handle_reverse_request(method,&url,&ctx,Some(ApprovalDecision::Decline),None)?,
        ReverseApprovalOutcome::Responded {response,..} if response["action"]=="decline")
    );
    Ok(())
}

#[test]
fn mcp_options_match_wire_decisions_and_required_fields() {
    let mut params = json!({"appName":" ","serverName":"computer-use","serverInfo":{"title":" App "},
        "_meta":{"appName":" Computer ","persist":["session","always"]}});
    let desc = crate::describe_mcp_elicitation(&params);
    assert_eq!(desc.app_name.as_deref(), Some("Computer"));
    assert_eq!(
        json!(desc.options),
        json!([
            {"decision":"cancel","label":"Cancel"},{"decision":"decline","label":"Decline"},
            {"decision":"acceptForSession","label":"Always allow this session"},
            {"decision":"acceptAlways","label":"Always allow"},{"decision":"accept","label":"Allow once"}
        ])
    );
    params["requestedSchema"] =
        json!({"properties":{"scope":{"enum":["once","permanent"]}},"required":["scope"]});
    params["_meta"] = json!({"persist":"session"});
    let desc = crate::describe_mcp_elicitation(&params);
    assert_eq!(desc.app_name.as_deref(), Some("App"));
    assert_eq!(desc.options.len(), 4);
    assert_eq!(desc.options[2].decision, ApprovalDecision::AcceptAlways);
    params["requestedSchema"] = json!({"properties":{"persist":{"type":"boolean"}}});
    assert_eq!(crate::describe_mcp_elicitation(&params).options.len(), 5);
}
