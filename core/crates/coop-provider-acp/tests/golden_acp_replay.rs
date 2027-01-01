use std::time::Duration;

use coop_primitives::RuntimeMode;
use coop_provider_acp::{
    AcpMcpServerConfig, AcpPermissionDisposition,
    AcpPromptCompletionTracker, AcpProtocolGeneration, AcpProviderError, AcpRegistryDriver,
    AntigravityChildWork, AntigravityDriver, AntigravityMcpSessionContext, DetachedChildRecord,
    DetachedSubagentSettledStatus, FX_ACP_ARGS, FX_DEFAULT_EFFORT, FxDriver, GrokDriver,
    KIRO_ACP_ARGS, KiroDriver, OutlivingSubagentWatchdog, WatchdogPollOutcome,
    antigravity_client_info, antigravity_permission_disposition, antigravity_session_meta,
    antigravity_steers_with_prompt, build_fx_config_requests, build_kiro_compact_request,
    build_kiro_steer_request, build_permission_response, build_session_load_or_resume_request,
    build_session_set_config_option_request, build_session_set_model_request,
    build_xai_interject_request, evaluate_permission_policy, extract_kiro_steering_injected_id,
    fx_session_meta, grok_acp_spawn_args, hydrate_dev_replay_instance, is_cancelled_fx_command,
    is_xai_interject_queued, kiro_autopilot_value, kiro_compact_supported,
    negotiate_initialize_response, parse_jsonrpc_frame, parse_kiro_steer_queued_id,
};
use coop_provider_core::{
    DiagnosticLogLevel, ProviderAdapterEvent, ProviderDriver, parse_replay_ndjson,
    run_driver_replay, run_driver_replay_with_outbound,
};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

// Verbatim baseline fixtures from apps/server/scripts/dev-replay-agent-fixtures/*.ndjson.
const APPROVAL_FIXTURE: &str = concat!(
    r#"{"type":"transcript_start","provider":"acpRegistry","protocol":"acp.ndjson-jsonrpc","version":"1","scenario":"dev_replay_approval"}"#, "\n",
    r#"{"type":"expect_outbound","frame":{"kind":"request","method":"session/prompt","params":{"sessionId":"<session>","prompt":[{"type":"text","text":"Start"}]}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"tool_call","toolCallId":"edit","kind":"edit","title":"Edit notes.txt","rawInput":{"path":"<workspace>/notes.txt"},"status":"pending"}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"request","method":"session/request_permission","params":{"sessionId":"<session>","toolCall":{"toolCallId":"edit","kind":"edit","title":"Edit notes.txt","rawInput":{"path":"<workspace>/notes.txt"}},"options":[{"optionId":"allow-once","kind":"allow_once","name":"Allow once"},{"optionId":"reject-once","kind":"reject_once","name":"Decline"}]}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"tool_call_update","toolCallId":"edit","status":"completed","rawOutput":"Edit approved."}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"The edit was approved."}}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"response","method":"session/prompt","result":{"stopReason":"end_turn"}}}"#, "\n"
);

const COMMAND_OUTPUT_FIXTURE: &str = concat!(
    r#"{"type":"transcript_start","provider":"acpRegistry","protocol":"acp.ndjson-jsonrpc","version":"1","scenario":"dev_replay_command_output"}"#, "\n",
    r#"{"type":"expect_outbound","frame":{"kind":"request","method":"session/prompt","params":{"sessionId":"<session>","prompt":[{"type":"text","text":"Start"}]}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"tool_call","toolCallId":"print","kind":"execute","title":"Print JSON","rawInput":{"command":"node -e \"console.log(JSON.stringify({stdout:'hello',stderr:'',interrupted:false,requestId:'keep-me'}))\""},"status":"pending"}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"tool_call_update","toolCallId":"print","status":"completed","rawOutput":{"stdout":"{\"stdout\":\"hello\",\"stderr\":\"\",\"interrupted\":false,\"requestId\":\"keep-me\"}\n","exitCode":0}}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"The command printed one JSON line."}}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"response","method":"session/prompt","result":{"stopReason":"end_turn"}}}"#, "\n"
);

const SHOWCASE_FIXTURE: &str = concat!(
    r#"{"type":"transcript_start","provider":"acpRegistry","protocol":"acp.ndjson-jsonrpc","version":"1","scenario":"dev_replay_showcase"}"#, "\n",
    r#"{"type":"expect_outbound","frame":{"kind":"request","method":"session/prompt","params":{"sessionId":"<session>","prompt":[{"type":"text","text":"Start"}]}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"The project has a single math module in src/math.ts."}}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"tool_call","toolCallId":"check","kind":"execute","title":"Check the math module","rawInput":{"command":"node --check src/math.ts"},"status":"pending"}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"request","method":"session/request_permission","params":{"sessionId":"<session>","toolCall":{"toolCallId":"check","kind":"execute","title":"Check the math module","rawInput":{"command":"node --check src/math.ts"}},"options":[{"optionId":"allow-once","kind":"allow_once","name":"Allow once"},{"optionId":"reject-once","kind":"reject_once","name":"Decline"}]}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"tool_call_update","toolCallId":"check","status":"completed","rawOutput":{"stdout":"","exitCode":0}}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"notification","method":"session/update","params":{"sessionId":"<session>","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"The syntax check passed. This turn is a replay."}}}}}"#, "\n",
    r#"{"type":"emit_inbound","frame":{"kind":"response","method":"session/prompt","result":{"stopReason":"end_turn"}}}"#, "\n"
);

#[test]
fn dev_replay_baseline_fixtures_replay_through_acp_registry_driver() -> TestResult {
    let instance = hydrate_dev_replay_instance("replay:dev", "dev-replay-agent-fixtures/approval.ndjson");
    assert_eq!(instance.protocol, "acp.ndjson-jsonrpc");
    let driver = AcpRegistryDriver::new().with_dev_replay_instance(instance);
    assert_eq!(driver.dev_replay_instances().len(), 1);
    assert!(driver.should_use_http_mcp("github-copilot-cli", "node", &[]));
    assert!(driver.should_use_http_mcp("unknown", r"C:\Tools\command-code.exe", &[]));

    let outbound = [json!({
        "kind": "request",
        "method": "session/prompt",
        "params": { "sessionId": "<session>", "prompt": [{ "type": "text", "text": "Start" }] }
    })];

    let approval_tx = parse_replay_ndjson(APPROVAL_FIXTURE)?;
    let approval_events = run_driver_replay_with_outbound(&driver, &approval_tx, &outbound, Some("/repo"))?;
    assert_eq!(
        approval_events.iter().map(ProviderAdapterEvent::event_type).collect::<Vec<_>>(),
        vec![
            "turn_item.updated",
            "runtime_request.updated",
            "turn_item.updated",
            "message.updated",
            "diagnostic.log",
        ]
    );
    let offered = [json!({"optionId": "allow-once"}), json!({"optionId": "reject-once"})];
    assert_eq!(
        build_permission_response(Some("allow-once"), &offered),
        json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}})
    );
    assert_eq!(
        build_permission_response(Some("forged"), &offered),
        json!({"outcome": {"outcome": "cancelled"}})
    );
    assert_eq!(
        evaluate_permission_policy(true, RuntimeMode::FullAccess, Some("edit"), false),
        AcpPermissionDisposition::Deny
    );

    let cmd_tx = parse_replay_ndjson(COMMAND_OUTPUT_FIXTURE)?;
    let cmd_events = run_driver_replay_with_outbound(&driver, &cmd_tx, &outbound, None)?;
    assert_eq!(cmd_events.len(), 4);
    assert_eq!(cmd_events[1].event_type(), "turn_item.updated");

    let showcase_tx = parse_replay_ndjson(SHOWCASE_FIXTURE)?;
    let showcase_events = run_driver_replay_with_outbound(&driver, &showcase_tx, &outbound, None)?;
    assert_eq!(showcase_events.len(), 6);
    assert_eq!(showcase_events[2].event_type(), "runtime_request.updated");
    Ok(())
}

#[test]
fn antigravity_v2_version_v1_shape_quirk_and_prompt_routing() -> TestResult {
    // Antigravity reports protocolVersion: 2 while returning v1 agentInfo/agentCapabilities.
    let agy_init = json!({
        "protocolVersion": 2,
        "agentInfo": { "name": "antigravity", "version": "1.5.2" },
        "agentCapabilities": {
            "_meta": { "antigravity": { "systemPrompt": { "append": true } } }
        },
        "authMethods": [{ "id": "oauth-personal" }]
    });
    let neg_v1 = negotiate_initialize_response(&agy_init)?;
    assert_eq!(neg_v1.generation, AcpProtocolGeneration::V1);
    assert_eq!(neg_v1.protocol_version, 2);
    assert_eq!(neg_v1.agent_info.and_then(|v| v.get("name").cloned()), Some(json!("antigravity")));

    // Real v2 response carries `info` and `capabilities`.
    let real_v2 = json!({
        "protocolVersion": 2,
        "info": { "name": "future-acp", "version": "2.0.0" },
        "capabilities": { "sessionCapabilities": { "delete": {} } }
    });
    let neg_v2 = negotiate_initialize_response(&real_v2)?;
    assert_eq!(neg_v2.generation, AcpProtocolGeneration::V2);
    assert!(neg_v2.supports_session_delete());

    let mcp = [AcpMcpServerConfig::stdio("coop-code", "node", vec![], vec![])];
    let (m_v2, p_v2) = build_session_load_or_resume_request(AcpProtocolGeneration::V2, "s1", "/repo", &mcp, None, true);
    assert_eq!(m_v2, "session/resume");
    assert_eq!(p_v2.get("replayFrom"), Some(&json!({"type": "start"})));
    assert_eq!(p_v2.pointer("/mcpServers/0/type"), Some(&json!("stdio")));
    let (set_m, set_p) = build_session_set_model_request(AcpProtocolGeneration::V2, "s1", "gemini-2.5");
    assert_eq!(set_m, "session/set_config_option");
    assert_eq!(set_p.get("configId"), Some(&json!("model")));

    assert!(antigravity_steers_with_prompt(Some("1.5.0")));
    assert!(!antigravity_steers_with_prompt(Some("1.4.9")));
    assert_eq!(antigravity_client_info(Some("1.5.0"), "0.2.0").name, "zed");
    assert_eq!(antigravity_client_info(Some("1.5.1"), "0.2.0").name, "coop-code");

    let caps = neg_v1.agent_capabilities.as_ref();
    let exposed = AntigravityMcpSessionContext { read_only: false, mounted_profile_tier: Some(String::from("full")) };
    let ro_ctx = AntigravityMcpSessionContext { read_only: true, mounted_profile_tier: Some(String::from("full")) };
    let leaf_ctx = AntigravityMcpSessionContext { read_only: false, mounted_profile_tier: Some(String::from("readonly_leaf")) };

    let meta_full = antigravity_session_meta(caps, "base", Some(&exposed));
    assert!(meta_full.and_then(|m| m.pointer("/antigravity/systemPrompt/append").cloned())
        .and_then(|v| v.as_str().map(str::to_owned))
        .is_some_and(|s| s.contains("<coop_delegation_routing>")));
    for suppressed in [None, Some(&ro_ctx), Some(&leaf_ctx)] {
        let meta = antigravity_session_meta(caps, "base", suppressed);
        assert_eq!(meta.and_then(|m| m.pointer("/antigravity/systemPrompt/append").cloned()), Some(json!("base")));
    }

    assert_eq!(
        antigravity_permission_disposition(true, RuntimeMode::Auto, Some("execute"), false),
        AcpPermissionDisposition::Deny
    );
    let agy_driver = AntigravityDriver::new();
    assert_eq!(AntigravityDriver::spawn_args(), &["acp"]);
    assert_eq!(AntigravityDriver::default_auth_method(), "oauth-personal");
    let tx = parse_replay_ndjson(concat!(
        r#"{"type":"transcript_start","provider":"antigravity","protocol":"acp.ndjson-jsonrpc","version":"1","scenario":"agy_msg"}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}}}"#, "\n"
    ))?;
    assert_eq!(run_driver_replay(&agy_driver, &tx)?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn antigravity_watchdog_and_child_work_allowlist_convergence() -> TestResult {
    let default_wd = OutlivingSubagentWatchdog::default();
    assert_eq!(default_wd.poll_once(true, false), WatchdogPollOutcome::Done);

    let bounded = OutlivingSubagentWatchdog::default().with_max_wait(Duration::ZERO);
    bounded.track_subagent("active");
    assert_eq!(bounded.run_until_settled(false).await, WatchdogPollOutcome::Continue);
    assert!(bounded.has_blocking_subagents());
    bounded.update_state("active", Some("SUBAGENT_STATE_DONE"));
    assert_eq!(bounded.run_until_settled(false).await, WatchdogPollOutcome::FinalizeSilent { settled_count: 1 });

    default_wd.track_subagent("sub-1");
    assert!(default_wd.has_blocking_subagents());
    assert_eq!(default_wd.poll_once(false, false), WatchdogPollOutcome::Continue);
    assert_eq!(default_wd.poll_once(true, false), WatchdogPollOutcome::Continue);

    default_wd.update_state("sub-1", Some("SUBAGENT_STATE_COMPLETED"));
    default_wd.update_state("sub-1", Some("SUBAGENT_STATE_IDLE"));
    default_wd.update_state("sub-1", Some("SUBAGENT_STATE_RUNNING"));
    default_wd.update_state("sub-1", None);
    assert!(!default_wd.has_blocking_subagents());
    assert_eq!(default_wd.poll_once(true, false), WatchdogPollOutcome::FinalizeSilent { settled_count: 1 });
    assert_eq!(default_wd.poll_once(true, true), WatchdogPollOutcome::ScheduleDeferred { reply_open: true, settled_count: 1 });

    default_wd.mark_settled("sub-1", DetachedSubagentSettledStatus::Idle);
    assert_eq!(default_wd.poll_once(true, false), WatchdogPollOutcome::ScheduleDeferred { reply_open: false, settled_count: 1 });

    let fast_wd = OutlivingSubagentWatchdog::default();
    fast_wd.track_subagent("sub-fast");
    fast_wd.mark_settled("sub-fast", DetachedSubagentSettledStatus::Failed);
    assert_eq!(fast_wd.run_until_settled(false).await, WatchdogPollOutcome::FinalizeSilent { settled_count: 1 });

    let children = AntigravityChildWork::evaluate_children(&[
        DetachedChildRecord { child_id: String::from("c-alive"), detached_state: Some(String::from("SUBAGENT_STATE_RUNNING")), reported_to_parent: false },
        DetachedChildRecord { child_id: String::from("c-reported"), detached_state: Some(String::from("SUBAGENT_STATE_RUNNING")), reported_to_parent: true },
        DetachedChildRecord { child_id: String::from("c-both"), detached_state: Some(String::from("SUBAGENT_STATE_DONE")), reported_to_parent: true },
        DetachedChildRecord { child_id: String::from("c-unknown"), detached_state: Some(String::from("SUBAGENT_STATE_MYSTERY")), reported_to_parent: false },
        DetachedChildRecord { child_id: String::from("c-failed"), detached_state: Some(String::from("SUBAGENT_STATE_ERROR")), reported_to_parent: false },
    ]);
    assert_eq!(children.at_work, vec!["c-alive"]);
    assert_eq!(
        children.settled_statuses,
        vec![
            (String::from("c-reported"), DetachedSubagentSettledStatus::Idle),
            (String::from("c-both"), DetachedSubagentSettledStatus::Idle),
            (String::from("c-failed"), DetachedSubagentSettledStatus::Failed),
        ]
    );
    assert_eq!(AntigravityChildWork::infer_child_status(Some("SUBAGENT_STATE_KILLED"), false, Some("running")), "interrupted");
    Ok(())
}

#[test]
fn interactive_turn_capabilities_and_reverse_rpc_replay() -> TestResult {
    let info = antigravity_client_info(None, "0.1.0");
    let hello = coop_provider_acp::build_turn_initialize_request(&info);
    for field in ["clientCapabilities", "capabilities"] {
        assert_eq!(hello[field], json!({"elicitation":{"form":{}}}));
    }
    let transcript = parse_replay_ndjson(concat!(
        r#"{"type":"transcript_start","provider":"acpRegistry","protocol":"acp.ndjson-jsonrpc","version":"1","scenario":"forms"}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"id":1,"method":"session/request_user_input","params":{"sessionId":"s","question":"Which?"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"id":2,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"_meta":{"cognition.ai/subagent_context":{"parentAgentId":"parent"}}}}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"id":"form","method":"elicitation/create","params":{"sessionId":"s","mode":"form","message":"Pick","requestedSchema":{"type":"object","properties":{"count":{"type":"integer"}}}}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"id":3,"method":"_x.ai/exit_plan_mode","params":{"sessionId":"s"}}}"#, "\n"
    ))?;
    let events = run_driver_replay(&AcpRegistryDriver::new(), &transcript)?;
    assert!(matches!(events.as_slice(), [
        ProviderAdapterEvent::RuntimeRequestUpdated { runtime_request: question, .. },
        ProviderAdapterEvent::RuntimeRequestUpdated { runtime_request: form, .. },
        ProviderAdapterEvent::DiagnosticLog { .. },
    ] if question["question"] == "Which?" && form["requestedSchema"]["properties"]["count"]["type"] == "integer"));
    let tracker = AcpPromptCompletionTracker::new();
    tracker.begin_prompt("s")?;
    let idle = json!({"sessionId":"s","update":{"sessionUpdate":"state_update","state":"idle"}});
    let mut child = idle.clone();
    child["_meta"] = json!({"cognition.ai/subagent_context":{"parentAgentId":"parent"}});
    assert!(tracker.observe_v2_update(&child).is_none());
    assert!(tracker.has_active_prompt("s"));
    assert_eq!(tracker.observe_v2_update(&idle), Some(("s".into(), "end_turn".into())));
    Ok(())
}

#[test]
fn grok_interject_kiro_steer_and_fx_effort_golden_replay() -> TestResult {
    // Grok: supervised mode never inherits `--always-approve`; interject checks status=queued.
    assert_eq!(grok_acp_spawn_args(Some(RuntimeMode::ApprovalRequired)), &["--permission-mode", "default", "agent", "stdio"]);
    assert_eq!(grok_acp_spawn_args(Some(RuntimeMode::Auto)), &["--permission-mode", "auto", "agent", "stdio"]);
    assert_eq!(grok_acp_spawn_args(Some(RuntimeMode::FullAccess)), &["agent", "--always-approve", "stdio"]);
    let (ij_method, ij_params) = build_xai_interject_request("grok-s1", "focus on tests", &[json!({"type": "image"})]);
    assert_eq!(ij_method, "_x.ai/interject");
    assert_eq!(ij_params.pointer("/content/0/type"), Some(&json!("image")));
    assert!(is_xai_interject_queued(&json!({"result": {"status": "queued"}})));
    assert!(!is_xai_interject_queued(&json!({"result": {"status": "rejected"}})));

    let grok = GrokDriver::new();
    let grok_tx = parse_replay_ndjson(concat!(
        r#"{"type":"transcript_start","provider":"grok","protocol":"acp.ndjson-jsonrpc","version":"1","scenario":"grok_ext"}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"method":"x.ai/exit_plan_mode","params":{"sessionId":"grok-s1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"method":"_x.ai/ask_user_question","params":{"sessionId":"grok-s1","question":"Proceed?"}}}"#, "\n"
    ))?;
    let grok_events = run_driver_replay(&grok, &grok_tx)?;
    assert_eq!(grok_events.iter().map(ProviderAdapterEvent::event_type).collect::<Vec<_>>(), vec!["runtime_request.updated", "runtime_request.updated"]);

    // Kiro: text-only _session/steer + steering_injected correlation + compact capability gate.
    assert_eq!(KiroDriver::spawn_args(), KIRO_ACP_ARGS);
    assert_eq!(kiro_autopilot_value(RuntimeMode::FullAccess, false, false), "on");
    assert_eq!(kiro_autopilot_value(RuntimeMode::FullAccess, true, false), "off");
    assert!(kiro_compact_supported(Some(&json!({"_meta": {"kiro": {"extensionMethods": ["_kiro/session/compact"]}}}))));
    assert!(!kiro_compact_supported(Some(&json!({}))));
    assert_eq!(build_kiro_compact_request("kiro-s1").0, "_kiro/session/compact");

    assert!(matches!(
        build_kiro_steer_request("kiro-s1", "img steer", true),
        Err(AcpProviderError::RequestRejected { .. })
    ));
    let (steer_m, steer_p) = build_kiro_steer_request("kiro-s1", "run cargo test", false)?;
    assert_eq!(steer_m, "_session/steer");
    assert_eq!(steer_p.get("message"), Some(&json!("run cargo test")));
    let queued_id = parse_kiro_steer_queued_id(&json!({"queued": true, "messageId": "m-42"}));
    assert_eq!(queued_id.as_deref(), Some("m-42"));
    let injected = extract_kiro_steering_injected_id(&json!({
        "sessionUpdate": "session_info_update",
        "_meta": { "kiro": { "kind": "steering_injected", "messageId": "m-42" } }
    }));
    assert_eq!(injected, queued_id);
    let kiro = KiroDriver::new();
    assert_eq!(kiro.normalize_raw_frame(&json!({"method": "session/update", "params": {"update": {"sessionUpdate": "plan", "entries": []}}}))?[0].event_type(), "plan.updated");

    // Fx: effort defaults to medium; missing model config fails loudly.
    assert_eq!(FxDriver::spawn_args(), FX_ACP_ARGS);
    assert_eq!(FxDriver::default_effort(), FX_DEFAULT_EFFORT);
    assert_eq!(fx_session_meta().pointer("/fx/profileMcpServers"), Some(&json!(true)));
    let fx_missing = build_fx_config_requests("fx-s1", &[String::from("effort")], Some("m1"), None);
    assert!(matches!(fx_missing, Err(AcpProviderError::MissingConfigOption { .. })));
    let fx_reqs = build_fx_config_requests("fx-s1", &[String::from("model"), String::from("effort")], Some("sonnet"), None)?;
    assert_eq!(fx_reqs.len(), 2);
    assert_eq!(fx_reqs[1].1, build_session_set_config_option_request("fx-s1", "effort", "medium").1);
    assert!(is_cancelled_fx_command(&json!({
        "command_result": { "exit_code": null, "signal": null, "timed_out": false, "termination_indeterminate": true }
    })));
    let fx = FxDriver::new();
    assert_eq!(fx.normalize_raw_frame(&json!({"method": "session/update", "params": {"update": {"sessionUpdate": "agent_thought_chunk"}}}))?[0].event_type(), "message.updated");
    Ok(())
}

#[test]
fn acp_malformed_session_update_resilience_and_completion_tracker() -> TestResult {
    let registry = AcpRegistryDriver::new();
    let tx = parse_replay_ndjson(concat!(
        r#"{"type":"transcript_start","provider":"acpRegistry","protocol":"acp.ndjson-jsonrpc","version":"1","scenario":"malformed_update"}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"method":"_session/retrying","params":{"attempt":2,"delayMs":500}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"future_unknown_variant","payload":123}}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"method":"session/update","params":{"sessionId":"s1","update":{}}}}"#, "\n"
    ))?;
    let events = run_driver_replay(&registry, &tx)?;
    assert_eq!(events.len(), 3);
    assert!(matches!(
        &events[0],
        ProviderAdapterEvent::DiagnosticLog { level: DiagnosticLogLevel::Warn, extra, .. }
        if extra.get("retry").and_then(|v| v.get("attempt")) == Some(&json!(2))
    ));
    assert!(matches!(&events[1], ProviderAdapterEvent::DiagnosticLog { level: DiagnosticLogLevel::Debug, .. }));
    assert!(matches!(&events[2], ProviderAdapterEvent::DiagnosticLog { level: DiagnosticLogLevel::Debug, .. }));

    assert!(registry.normalize_raw_frame(&Value::String(String::from("bad"))).is_err());
    assert!(parse_jsonrpc_frame("{broken").is_err());
    assert!(parse_jsonrpc_frame("   ").is_err());

    let tracker = AcpPromptCompletionTracker::new();
    tracker.begin_prompt("s-v1")?;
    assert!(matches!(tracker.begin_prompt("s-v1"), Err(AcpProviderError::ActivePromptConflict { .. })));
    assert_eq!(tracker.complete_v1_rpc("s-v1", &json!({"stopReason": "max_tokens"})).as_deref(), Some("max_tokens"));
    assert!(!tracker.has_active_prompt("s-v1"));

    tracker.begin_prompt("s-v2")?;
    assert_eq!(tracker.observe_v2_update(&json!({"sessionId": "s-v2", "update": {"sessionUpdate": "state_update", "state": "running"}})), None);
    assert_eq!(
        tracker.observe_v2_update(&json!({"sessionId": "s-v2", "update": {"sessionUpdate": "state_update", "state": "idle"}})),
        Some((String::from("s-v2"), String::from("end_turn")))
    );
    Ok(())
}
