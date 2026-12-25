use std::time::Duration;

use coop_primitives::RuntimeMode;
use coop_provider_core::{ProviderAdapterEvent, ProviderDriver};
use serde_json::{Value, json};

use crate::{
    ACP_OUTLIVING_SUBAGENT_POLL_INTERVAL_MS, AcpJsonRpcFrame, AcpMcpServerConfig,
    AcpPermissionDisposition, AcpPromptCompletionTracker, AcpProtocolGeneration, AcpRegistryDriver,
    AntigravityChildWork, AntigravityDriver, AntigravityMcpSessionContext,
    BUILTIN_ACP_REGISTRY_PRESETS, COOP_CODE_ACP_MCP_AUTHORIZATION_ENV,
    COOP_CODE_ACP_MCP_ENDPOINT_ENV, DetachedChildRecord, DetachedSubagentSettledStatus, FxDriver,
    GrokDriver, KIRO_ACP_ARGS, KiroDriver, OutlivingSubagentWatchdog, WatchdogPollOutcome,
    antigravity_client_info, antigravity_exposes_delegate_task, antigravity_session_meta,
    antigravity_session_system_prompt_append, antigravity_steers_with_prompt,
    build_acp_mcp_bridge_env, build_fx_config_requests, build_jsonrpc_notification,
    build_jsonrpc_request, build_kiro_compact_request, build_kiro_steer_request,
    build_negotiating_initialize_request, build_permission_response,
    build_session_cancel_notification, build_session_fork_request,
    build_session_load_or_resume_request, build_session_new_request,
    build_session_set_mode_request, build_session_set_model_request, build_xai_interject_request,
    detached_subagent_settled_status, evaluate_permission_policy,
    extract_kiro_steering_injected_id, find_registry_preset, grok_acp_spawn_args,
    hydrate_dev_replay_instance, is_active_detached_subagent_state, is_cancelled_fx_command,
    is_xai_interject_queued, kiro_autopilot_value, kiro_compact_supported,
    negotiate_initialize_response, parse_jsonrpc_frame, parse_kiro_steer_queued_id,
    prefers_http_mcp_transport,
};

#[test]
fn initialize_negotiation_handles_v2_and_antigravity_v1_quirk() -> Result<(), Box<dyn std::error::Error>> {
    let client = antigravity_client_info(Some("1.5.1"), "0.2.0");
    assert_eq!(client.name, "coop-code");
    let old_client = antigravity_client_info(Some("1.4.9"), "0.2.0");
    assert_eq!(old_client.name, "zed");

    let req = build_negotiating_initialize_request(
        &client,
        Some(&json!({ "auth": { "terminal": true } })),
        Some(&json!({ "custom": 1 })),
    );
    assert_eq!(req.get("protocolVersion"), Some(&json!(2)));
    assert!(req.get("info").is_some());
    assert!(req.get("capabilities").is_some());
    assert!(req.get("clientInfo").is_some());
    assert!(req.get("clientCapabilities").is_some());

    // Antigravity quirk: protocolVersion 2 with v1 agentInfo/agentCapabilities shape.
    let agy_resp = json!({
        "protocolVersion": 2,
        "agentInfo": { "name": "antigravity", "version": "1.5.1" },
        "agentCapabilities": { "sessionCapabilities": { "delete": {} } }
    });
    let negotiated_agy = negotiate_initialize_response(&agy_resp)?;
    assert_eq!(negotiated_agy.generation, AcpProtocolGeneration::V1);
    assert_eq!(negotiated_agy.protocol_version, 2);
    assert!(negotiated_agy.supports_session_delete());

    // True v2 carries `info`.
    let v2_resp = json!({
        "protocolVersion": 2,
        "info": { "name": "next-agent", "version": "2.0.0" },
        "capabilities": {}
    });
    let negotiated_v2 = negotiate_initialize_response(&v2_resp)?;
    assert_eq!(negotiated_v2.generation, AcpProtocolGeneration::V2);
    Ok(())
}

#[test]
fn session_builders_and_mcp_stdio_injection() {
    let server = AcpMcpServerConfig::stdio("coop-code", "node", vec!["bridge.js".to_owned()], vec![]);
    let (new_method, new_params) = build_session_new_request(
        AcpProtocolGeneration::V2,
        "/repo",
        std::slice::from_ref(&server),
        None,
    );
    assert_eq!(new_method, "session/new");
    assert_eq!(new_params.pointer("/mcpServers/0/type"), Some(&json!("stdio")));

    let (v1_load, _) = build_session_load_or_resume_request(
        AcpProtocolGeneration::V1,
        "s1",
        "/repo",
        &[],
        None,
        true,
    );
    assert_eq!(v1_load, "session/load");
    let (v2_resume, v2_params) = build_session_load_or_resume_request(
        AcpProtocolGeneration::V2,
        "s1",
        "/repo",
        &[server],
        None,
        true,
    );
    assert_eq!(v2_resume, "session/resume");
    assert_eq!(v2_params.pointer("/replayFrom/type"), Some(&json!("start")));
    assert_eq!(v2_params.pointer("/mcpServers/0/type"), Some(&json!("stdio")));

    let (fork_method, _) = build_session_fork_request(AcpProtocolGeneration::V2, "s1", "/repo", &[], None);
    assert_eq!(fork_method, "session/fork");

    assert_eq!(
        build_session_set_model_request(AcpProtocolGeneration::V1, "s1", "m").0,
        "session/set_model"
    );
    assert_eq!(
        build_session_set_model_request(AcpProtocolGeneration::V2, "s1", "m").0,
        "session/set_config_option"
    );
    assert_eq!(
        build_session_set_mode_request(AcpProtocolGeneration::V1, "s1", "auto").0,
        "session/set_mode"
    );
    assert_eq!(
        build_session_set_mode_request(AcpProtocolGeneration::V2, "s1", "auto").0,
        "session/set_config_option"
    );
    let cancel = build_session_cancel_notification("s1");
    assert!(cancel.get("id").is_none());
    assert_eq!(cancel.get("method"), Some(&json!("session/cancel")));
}

#[test]
fn frame_parser_and_prompt_completion_tracker() -> Result<(), Box<dyn std::error::Error>> {
    let req = build_jsonrpc_request(1, "session/prompt", json!({ "sessionId": "s1" }));
    assert!(matches!(
        parse_jsonrpc_frame(&req.to_string())?,
        AcpJsonRpcFrame::Request { method, .. } if method == "session/prompt"
    ));
    let notif = build_jsonrpc_notification("session/update", json!({}));
    assert!(matches!(
        parse_jsonrpc_frame(&notif.to_string())?,
        AcpJsonRpcFrame::Notification { method, .. } if method == "session/update"
    ));
    assert!(parse_jsonrpc_frame("not-json").is_err());

    let tracker = AcpPromptCompletionTracker::new();
    tracker.begin_prompt("s1")?;
    assert!(tracker.begin_prompt("s1").is_err());
    let done_v1 = tracker.complete_v1_rpc("s1", &json!({ "stopReason": "max_tokens" }));
    assert_eq!(done_v1.as_deref(), Some("max_tokens"));

    tracker.begin_prompt("s2")?;
    let idle = json!({
        "sessionId": "s2",
        "update": { "sessionUpdate": "state_update", "state": "idle" }
    });
    assert_eq!(
        tracker.observe_v2_update(&idle),
        Some(("s2".to_owned(), "end_turn".to_owned()))
    );
    Ok(())
}

#[test]
fn permission_policy_and_mcp_transport_detection() {
    assert_eq!(
        evaluate_permission_policy(true, RuntimeMode::Auto, Some("edit"), false),
        AcpPermissionDisposition::Deny
    );
    assert_eq!(
        evaluate_permission_policy(true, RuntimeMode::FullAccess, Some("execute"), false),
        AcpPermissionDisposition::Deny
    );
    assert_eq!(
        evaluate_permission_policy(true, RuntimeMode::ApprovalRequired, Some("read"), false),
        AcpPermissionDisposition::Allow
    );
    assert_eq!(
        evaluate_permission_policy(false, RuntimeMode::ApprovalRequired, Some("search"), false),
        AcpPermissionDisposition::Allow
    );
    assert_eq!(
        evaluate_permission_policy(false, RuntimeMode::Auto, Some("think"), false),
        AcpPermissionDisposition::Allow
    );
    assert_eq!(
        evaluate_permission_policy(false, RuntimeMode::AutoAcceptEdits, Some("edit"), false),
        AcpPermissionDisposition::Allow
    );
    assert_eq!(
        evaluate_permission_policy(false, RuntimeMode::AutoAcceptEdits, Some("execute"), false),
        AcpPermissionDisposition::Ask
    );
    assert_eq!(
        evaluate_permission_policy(false, RuntimeMode::AutoAcceptEdits, Some("fetch"), false),
        AcpPermissionDisposition::Ask
    );
    assert_eq!(
        evaluate_permission_policy(false, RuntimeMode::AutoAcceptEdits, None, false),
        AcpPermissionDisposition::Ask
    );

    let offered = vec![json!({ "optionId": "allow_once" })];
    assert_eq!(
        build_permission_response(Some("allow_once"), &offered),
        json!({ "outcome": { "outcome": "selected", "optionId": "allow_once" } })
    );
    assert_eq!(
        build_permission_response(Some("bogus"), &offered),
        json!({ "outcome": { "outcome": "cancelled" } })
    );
    assert_eq!(
        build_permission_response(None, &offered),
        json!({ "outcome": { "outcome": "cancelled" } })
    );

    let (env, server) = build_acp_mcp_bridge_env(
        "t1",
        "http://127.0.0.1:9999/mcp",
        "Bearer tok",
        "C:\\Program Files\\Co-op Code\\app.exe",
        Some("entry.js"),
    );
    assert!(env.iter().any(|(k, v)| k == COOP_CODE_ACP_MCP_ENDPOINT_ENV && v == "http://127.0.0.1:9999/mcp"));
    assert!(env.iter().any(|(k, v)| k == COOP_CODE_ACP_MCP_AUTHORIZATION_ENV && v == "Bearer tok"));
    assert_eq!(server.to_wire_json(AcpProtocolGeneration::V2).get("type"), Some(&json!("stdio")));

    assert!(prefers_http_mcp_transport("C:\\tools\\command-code.exe", &[]));
    assert!(prefers_http_mcp_transport(
        "node.exe",
        &["C:\\app\\node_modules\\command-code\\dist\\index.mjs".to_owned()]
    ));
    assert!(!prefers_http_mcp_transport("node.exe", &["other.js".to_owned()]));
}

#[test]
fn watchdog_and_antigravity_child_work_convergence() {
    assert_eq!(ACP_OUTLIVING_SUBAGENT_POLL_INTERVAL_MS, 15_000);
    assert!(is_active_detached_subagent_state(Some("SUBAGENT_STATE_RUNNING")));
    assert!(is_active_detached_subagent_state(Some("subagent_state_in_progress")));
    assert!(!is_active_detached_subagent_state(Some("SUBAGENT_STATE_COMPLETED")));
    assert_eq!(
        detached_subagent_settled_status(Some("SUBAGENT_STATE_DONE")),
        Some(DetachedSubagentSettledStatus::Completed)
    );
    assert_eq!(
        detached_subagent_settled_status(Some("SUBAGENT_STATE_KILLED")),
        Some(DetachedSubagentSettledStatus::Cancelled)
    );
    assert_eq!(
        detached_subagent_settled_status(Some("SUBAGENT_STATE_IDLE")),
        Some(DetachedSubagentSettledStatus::Idle)
    );

    assert!(!antigravity_exposes_delegate_task(None));
    assert!(!antigravity_exposes_delegate_task(Some(&AntigravityMcpSessionContext {
        read_only: true,
        mounted_profile_tier: Some("smart_tiered".to_owned()),
    })));
    assert!(!antigravity_exposes_delegate_task(Some(&AntigravityMcpSessionContext {
        read_only: false,
        mounted_profile_tier: Some("readonly_leaf".to_owned()),
    })));
    let writable = AntigravityMcpSessionContext {
        read_only: false,
        mounted_profile_tier: Some("smart_tiered".to_owned()),
    };
    assert!(antigravity_exposes_delegate_task(Some(&writable)));
    assert!(antigravity_session_system_prompt_append("base", true).contains("<coop_delegation_routing>"));
    assert!(!antigravity_session_system_prompt_append("base", false).contains("<coop_delegation_routing>"));

    let state = AntigravityChildWork::evaluate_children(&[
        DetachedChildRecord {
            child_id: "c1".to_owned(),
            detached_state: Some("SUBAGENT_STATE_RUNNING".to_owned()),
            reported_to_parent: false,
        },
        DetachedChildRecord {
            child_id: "c2".to_owned(),
            detached_state: Some("SUBAGENT_STATE_COMPLETED".to_owned()),
            reported_to_parent: false,
        },
        DetachedChildRecord {
            child_id: "c3".to_owned(),
            detached_state: Some("SUBAGENT_STATE_UNKNOWN_CUSTOM".to_owned()),
            reported_to_parent: false,
        },
    ]);
    assert_eq!(state.at_work, vec!["c1".to_owned()]);
    assert_eq!(
        state.settled_statuses,
        vec![("c2".to_owned(), DetachedSubagentSettledStatus::Completed)]
    );

    let wd = OutlivingSubagentWatchdog::new(Duration::from_millis(ACP_OUTLIVING_SUBAGENT_POLL_INTERVAL_MS));
    assert_eq!(wd.poll_interval(), Duration::from_secs(15));
    wd.track_subagent("sub-1");
    assert_eq!(wd.poll_once(true, false), WatchdogPollOutcome::Continue);
    wd.mark_settled("sub-1", DetachedSubagentSettledStatus::Completed);
    assert_eq!(
        wd.poll_once(true, false),
        WatchdogPollOutcome::FinalizeSilent { settled_count: 1 }
    );
    assert_eq!(
        wd.poll_once(true, true),
        WatchdogPollOutcome::ScheduleDeferred {
            reply_open: true,
            settled_count: 1
        }
    );
}

#[test]
fn all_five_drivers_expose_expected_metadata_and_extensions() -> Result<(), Box<dyn std::error::Error>> {
    let agy = AntigravityDriver::new();
    assert_eq!(agy.metadata().driver_kind, "antigravity");
    assert!(antigravity_steers_with_prompt(Some("1.5.0")));
    assert!(!antigravity_steers_with_prompt(Some("1.4.9")));
    assert!(antigravity_session_meta(
        Some(&json!({ "_meta": { "antigravity": { "systemPrompt": { "append": true } } } })),
        "hello",
        None
    ).is_some());

    let registry = AcpRegistryDriver::new()
        .with_dev_replay_instance(hydrate_dev_replay_instance("dev-1", "fixtures/sample.ndjson"));
    assert_eq!(registry.metadata().driver_kind, "acpRegistry");
    assert_eq!(BUILTIN_ACP_REGISTRY_PRESETS.len(), 7);
    assert!(find_registry_preset("claudeAcp").is_some());
    assert!(find_registry_preset("copilotAcp").is_some_and(|p| p.uses_http_mcp_by_default));
    assert!(find_registry_preset("devinAcp").is_some());
    assert!(find_registry_preset("droidAcp").is_some());
    assert!(find_registry_preset("kimiAcp").is_some());
    assert!(find_registry_preset("ompAcp").is_some());
    assert!(find_registry_preset("opencodeAcp").is_some());
    assert_eq!(registry.dev_replay_instances().len(), 1);
    let retrying = registry.normalize_raw_frame(&json!({
        "method": "_session/retrying",
        "params": { "category": "rate_limited", "detail": "backoff" }
    }))?;
    assert!(matches!(retrying.first(), Some(ProviderAdapterEvent::DiagnosticLog { .. })));

    let grok = GrokDriver::new();
    assert_eq!(grok.metadata().driver_kind, "grok");
    assert_eq!(grok_acp_spawn_args(Some(RuntimeMode::Auto)), &["--permission-mode", "auto", "agent", "stdio"]);
    assert_eq!(grok_acp_spawn_args(Some(RuntimeMode::FullAccess)), &["agent", "--always-approve", "stdio"]);
    assert_eq!(build_xai_interject_request("s1", "hi", &[]).0, "_x.ai/interject");
    assert!(is_xai_interject_queued(&json!({ "result": { "status": "queued" } })));
    let exit_plan = grok.normalize_raw_frame(&json!({ "method": "x.ai/exit_plan_mode", "params": {} }))?;
    assert!(matches!(exit_plan.first(), Some(ProviderAdapterEvent::RuntimeRequestUpdated { .. })));

    let kiro = KiroDriver::new();
    assert_eq!(kiro.metadata().driver_kind, "kiro");
    assert_eq!(KIRO_ACP_ARGS, &["acp", "--agent-engine=v3", "--auth-method=cli"]);
    assert_eq!(kiro_autopilot_value(RuntimeMode::FullAccess, false, false), "on");
    assert_eq!(kiro_autopilot_value(RuntimeMode::FullAccess, true, false), "off");
    assert!(kiro_compact_supported(Some(&json!({ "_meta": { "kiro": { "extensionMethods": ["_kiro/session/compact"] } } }))));
    assert_eq!(build_kiro_compact_request("s1").0, "_kiro/session/compact");
    assert!(build_kiro_steer_request("s1", "hi", true).is_err());
    assert_eq!(parse_kiro_steer_queued_id(&json!({ "queued": true, "messageId": "m1" })).as_deref(), Some("m1"));
    assert_eq!(
        extract_kiro_steering_injected_id(&json!({
            "sessionUpdate": "session_info_update",
            "_meta": { "kiro": { "kind": "steering_injected", "messageId": "m1" } }
        })).as_deref(),
        Some("m1")
    );

    let fx = FxDriver::new();
    assert_eq!(fx.metadata().driver_kind, "fx");
    assert_eq!(FxDriver::default_effort(), "medium");
    assert!(build_fx_config_requests("s1", &[], Some("m1"), None).is_err());
    let fx_reqs = build_fx_config_requests("s1", &["model".to_owned(), "effort".to_owned()], Some("m1"), None)?;
    assert_eq!(fx_reqs.len(), 2);
    assert_eq!(fx_reqs[1].1.get("value"), Some(&Value::String("medium".to_owned())));
    assert!(is_cancelled_fx_command(&json!({
        "command_result": { "exit_code": null, "signal": null, "timed_out": false, "termination_indeterminate": true }
    })));
    Ok(())
}

#[tokio::test]
async fn watchdog_event_driven_wakes_immediately_without_polling() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::Arc;
    // Huge 60s poll interval proves convergence happens purely via Notify, not periodic sleep.
    let wd = Arc::new(OutlivingSubagentWatchdog::new(Duration::from_secs(60)));

    // 1. Empty watchdog ignores short deadline and parks until a new subagent registers.
    let wd_reg = Arc::clone(&wd);
    let waiter = tokio::spawn(async move {
        let past_or_short = tokio::time::Instant::now() + Duration::from_millis(10);
        wd_reg.wait_for_change(Some(past_or_short)).await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!waiter.is_finished(), "empty watchdog must not wake on timer");
    wd.track_subagent("sub-1");
    let woke = tokio::time::timeout(Duration::from_millis(300), waiter).await??;
    assert!(woke);

    // 2. Settling tracked subagent immediately wakes `run_until_settled` (sub-second, not 60s).
    let wd_settle = Arc::clone(&wd);
    let settle_task = tokio::spawn(async move { wd_settle.run_until_settled(false).await });
    tokio::task::yield_now().await;
    wd.update_state("sub-1", Some("SUBAGENT_STATE_COMPLETED"));
    let outcome = tokio::time::timeout(Duration::from_millis(300), settle_task).await??;
    assert_eq!(outcome, WatchdogPollOutcome::FinalizeSilent { settled_count: 1 });

    // 3. `stop()` immediately wakes an active watchdog waiting on unsettled work.
    let wd_stop = Arc::new(OutlivingSubagentWatchdog::new(Duration::from_secs(60)));
    wd_stop.track_subagent("sub-2");
    let wd_stop_clone = Arc::clone(&wd_stop);
    let stop_task = tokio::spawn(async move { wd_stop_clone.run_until_settled(false).await });
    tokio::task::yield_now().await;
    wd_stop.stop();
    let stopped_outcome = tokio::time::timeout(Duration::from_millis(300), stop_task).await??;
    assert_eq!(stopped_outcome, WatchdogPollOutcome::Continue);
    assert!(wd_stop.is_stopped());
    Ok(())
}

#[test]
fn acp_capabilities_steer_frames_and_multimodal_image_blocks() -> Result<(), Box<dyn std::error::Error>> {
    use coop_provider_core::ResolvedAttachment;
    let agy = AntigravityDriver::new();
    let grok = GrokDriver::new();
    let kiro = KiroDriver::new();
    let fx = FxDriver::new();
    let reg = AcpRegistryDriver::new();

    for driver in [&agy.metadata(), &kiro.metadata(), &fx.metadata(), &reg.metadata()] {
        assert!(driver.capabilities.threads.can_rollback_thread, "{}", driver.driver_kind);
        assert!(!driver.capabilities.planning.emits_proposed_plan, "{}", driver.driver_kind);
        assert!(!driver.supports_usage, "{}", driver.driver_kind);
    }
    assert!(!grok.metadata().capabilities.threads.can_rollback_thread);
    assert!(!grok.metadata().capabilities.planning.emits_proposed_plan);
    assert!(!grok.metadata().supports_usage);

    let xai_frame = crate::build_xai_interject_frame(7, "s1", "pivot", &[]);
    assert_eq!(xai_frame["method"], json!("_x.ai/interject"));
    assert_eq!(xai_frame["params"]["sessionId"], json!("s1"));
    let kiro_steer = crate::build_kiro_steer_frame(8, "s1", "adjust", false)?;
    assert_eq!(kiro_steer["method"], json!("_session/steer"));
    assert!(crate::build_kiro_steer_frame(9, "s1", "adjust", true).is_err());
    let kiro_compact = crate::build_kiro_compact_frame(10, "s1");
    assert_eq!(kiro_compact["method"], json!("_kiro/session/compact"));

    let tmp = std::env::temp_dir().join(format!("coop-acp-img-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let img_path = tmp.join("sample.png");
    std::fs::write(&img_path, b"PNG!")?;
    let atts = vec![ResolvedAttachment {
        id: "att-1".into(), kind: "image".into(), name: "sample.png".into(),
        mime_type: "image/png".into(), path: img_path, extracted_text_path: None, source: None,
    }];
    assert!(crate::acp_supports_image_prompts(Some(&json!({"promptCapabilities": {"image": true}})), false));
    assert!(!crate::acp_supports_image_prompts(Some(&json!({})), false));
    assert!(crate::build_acp_prompt_blocks("look", &atts, false).is_err());
    let blocks = crate::build_acp_prompt_blocks("look", &atts, true)?;
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0], json!({"type": "text", "text": "look"}));
    assert_eq!(blocks[1], json!({"type": "image", "data": "UE5HIQ==", "mimeType": "image/png"}));
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}
