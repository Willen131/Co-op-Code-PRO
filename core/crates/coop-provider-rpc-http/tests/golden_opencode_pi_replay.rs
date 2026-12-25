use std::collections::BTreeMap;
use std::io::Cursor;
use std::time::Duration;

use coop_provider_core::{
    DiagnosticLogLevel, ProviderAdapterEvent, ThreadDisposition,
    TurnTerminalSuccessStatus, parse_replay_ndjson, run_driver_replay,
};
use coop_provider_rpc_http::{
    JsonlFramer, OPENCODE_LEGACY_PASSWORD_ENV, OPENCODE_PASSWORD_ENV,
    OPENCODE_SERVER_PASSWORD_ENV, OPENCODE_V2_SILENT_STREAM_MESSAGE, OpenCode2StreamEvent,
    OpenCodeGeneration, OpenCodeProviderDriver, OpenCodeQuestionDescriptor, PiInboundOutcome,
    PiMcpSessionConfig, PiProviderDriver, PiRpcCodec, PiRpcLaunchConfig, PiUiReply,
    RpcHttpProviderError, SseDecoder, await_sse_with_liveness, basic_auth_header,
    basic_auth_header_v2, build_extension_ui_response, build_opencode_v1_launch,
    build_pi_rpc_launch, build_v2_server_env, classify_startup_exit, decode_v2_sse_event,
    encode_opencode2_password, extra_routes, open_code_question_id, parse_open_code_model_slug,
    parse_server_url_from_output, parse_v1_sse_envelope, routes, select_opencode_generation,
    to_permission_reply, to_question_answers, wait_for_server_ready,
};
use serde_json::{Map, Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn opencode_v1_sse_golden_replay_and_launch_helpers() -> TestResult {
    assert_eq!(select_opencode_generation(None), OpenCodeGeneration::V1);
    assert_eq!(select_opencode_generation(Some("1.9.4")), OpenCodeGeneration::V1);
    assert_eq!(select_opencode_generation(Some("v2.1.0")), OpenCodeGeneration::V2);

    let launch = build_opencode_v1_launch("opencode", None, 4096, Some("p@ss:秘"), &BTreeMap::new());
    assert_eq!(launch.args, vec!["serve", "--hostname=127.0.0.1", "--port=4096"]);
    assert_eq!(launch.env.get(OPENCODE_SERVER_PASSWORD_ENV).map(String::as_str), Some("p@ss:秘"));
    assert!(basic_auth_header("p@ss:秘").starts_with("Basic "));

    // Unfinished trailing chunk must not resolve URL prematurely.
    assert_eq!(parse_server_url_from_output("server listening on http://127.0.0.1:409"), None);
    let ready_out = "booting\nserver listening on http://127.0.0.1:4096\n";
    assert_eq!(
        parse_server_url_from_output(ready_out).as_deref(),
        Some("http://127.0.0.1:4096")
    );
    let ready_url = wait_for_server_ready(Cursor::new(ready_out.as_bytes()), Duration::from_secs(2), "oc1").await?;
    assert_eq!(ready_url, "http://127.0.0.1:4096");
    assert_eq!(classify_startup_exit("Error: SQLITE_BUSY: database is locked"), Some("databaseLocked"));

    let slug = parse_open_code_model_slug("anthropic/claude-sonnet-4").ok_or("bad slug")?;
    assert_eq!((slug.provider_id.as_str(), slug.model_id.as_str()), ("anthropic", "claude-sonnet-4"));
    assert_eq!(to_permission_reply("accept"), "once");
    assert_eq!(to_permission_reply("acceptForSession"), "always");
    assert_eq!(to_permission_reply("decline"), "reject");

    let qs = [OpenCodeQuestionDescriptor {
        header: String::from("Target Env"),
        question: String::from("Which env?"),
    }];
    let mut ans = Map::new();
    ans.insert(open_code_question_id(0, "Target Env"), json!(["staging"]));
    assert_eq!(to_question_answers(&qs, &ans), vec![vec![String::from("staging")]]);

    // Decode chunked CRLF SSE stream including comment + multi-line data.
    let mut decoder = SseDecoder::new();
    let mut raw_frames = Vec::new();
    raw_frames.extend(decoder.push(": keepalive\r\n\r\ndata: {\"type\":\"server.connected\","));
    raw_frames.extend(decoder.push("\"properties\":{}}\r\n\r\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"session.created\",\"properties\":{\"info\":{\"id\":\"oc1-s1\"}}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"session.status\",\"properties\":{\"sessionID\":\"oc1-s1\",\"status\":{\"type\":\"busy\"}}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"message.updated\",\"properties\":{\"info\":{\"id\":\"m1\",\"role\":\"assistant\"}}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"message.part.updated\",\"properties\":{\"part\":{\"sessionID\":\"oc1-s1\",\"id\":\"p1\"}}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"message.part.delta\",\"properties\":{\"sessionID\":\"oc1-s1\",\"messageID\":\"m1\",\"partID\":\"p1\",\"field\":\"text\",\"delta\":\"ok\"}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"todo.updated\",\"properties\":{\"sessionID\":\"oc1-s1\",\"todos\":[{\"text\":\"verify\"}]}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"permission.asked\",\"properties\":{\"sessionID\":\"oc1-s1\",\"id\":\"perm-1\"}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"question.asked\",\"properties\":{\"sessionID\":\"oc1-s1\",\"id\":\"q-1\"}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"session.idle\",\"properties\":{\"sessionID\":\"oc1-s1\",\"messageID\":\"m1\"}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"session.error\",\"properties\":{\"sessionID\":\"oc1-s1\",\"error\":{\"name\":\"RateLimit\",\"message\":\"429\"}}}\n\n"));
    raw_frames.extend(decoder.push("data: {\"type\":\"vendor.unknown\",\"properties\":{}}\n"));
    raw_frames.extend(decoder.finish());
    assert_eq!(raw_frames.len(), 12);

    let mut ndjson = String::from(
        "{\"type\":\"transcript_start\",\"provider\":\"opencode\",\"protocol\":\"opencode-sdk.sse\",\"version\":\"1.9\",\"scenario\":\"v1_sse\"}\n",
    );
    for frame in &raw_frames {
        let (ev_type, props) = parse_v1_sse_envelope(&frame.data)?;
        let line = json!({
            "type": "emit_inbound",
            "frame": { "type": ev_type, "properties": props }
        });
        ndjson.push_str(&serde_json::to_string(&line)?);
        ndjson.push('\n');
    }

    let driver = OpenCodeProviderDriver::from_version(Some("1.9.4"));
    assert_eq!(driver.generation(), OpenCodeGeneration::V1);
    let events = run_driver_replay(&driver, &parse_replay_ndjson(&ndjson)?)?;
    assert_eq!(
        events.iter().map(ProviderAdapterEvent::event_type).collect::<Vec<_>>(),
        vec![
            "provider_session.updated",
            "provider_thread.updated",
            "provider_turn.updated",
            "message.updated",
            "turn_item.updated",
            "turn_item.updated",
            "plan.updated",
            "runtime_request.updated",
            "runtime_request.updated",
            "turn.terminal.completed",
            "turn.terminal.failed",
            "diagnostic.log",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn opencode_v2_sse_golden_replay_and_unreadable_fallback() -> TestResult {
    let mut base_env = BTreeMap::new();
    base_env.insert(OPENCODE_LEGACY_PASSWORD_ENV.to_owned(), String::from("old-pw"));
    let pw = encode_opencode2_password(&[7u8; 32]);
    let v2_env = build_v2_server_env(&base_env, &pw);
    assert!(!v2_env.contains_key(OPENCODE_LEGACY_PASSWORD_ENV));
    assert_eq!(v2_env.get(OPENCODE_PASSWORD_ENV).map(String::as_str), Some(pw.as_str()));
    assert!(basic_auth_header_v2(&pw).starts_with("Basic "));

    assert_eq!(routes::events().path, "/api/event");
    assert_eq!(routes::session_prompt("s/1").path, "/api/session/s%2F1/prompt");
    assert_eq!(extra_routes::goal_get().path, "/api/rpc/opencode.goal/get");
    assert_eq!(extra_routes::shell_jobs("s1").query.len(), 3);

    // 45s silent-stream liveness timeout maps to exact OpenCode2 message.
    let timeout_err = await_sse_with_liveness("http://127.0.0.1:4097/api/event", Duration::from_millis(5), async {
        tokio::time::sleep(Duration::from_millis(60)).await;
        Ok(())
    })
    .await;
    assert!(matches!(
        timeout_err,
        Err(RpcHttpProviderError::Transport { reason, .. })
        if reason == OPENCODE_V2_SILENT_STREAM_MESSAGE
    ));

    // Unreadable payload detection: missing executionID downgrades safely while unknown skips.
    assert_eq!(
        decode_v2_sse_event(r#"{"type":"session.execution.started","data":{"sessionID":"s2"}}"#),
        OpenCode2StreamEvent::UnreadableExecutionStarted { session_id: String::from("s2") }
    );
    assert_eq!(
        decode_v2_sse_event(r#"{"type":"session.execution.interrupted","data":{"sessionID":"s2"}}"#),
        OpenCode2StreamEvent::UnreadableExecutionEnded {
            execution_type: String::from("session.execution.interrupted"),
            session_id: String::from("s2"),
        }
    );
    assert_eq!(
        decode_v2_sse_event("{broken"),
        OpenCode2StreamEvent::Skipped { event_type: String::from("<unreadable>") }
    );

    let ndjson = concat!(
        r#"{"type":"transcript_start","provider":"opencode","protocol":"opencode2-http.sse","version":"2.1","scenario":"v2_sse_fallback"}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.created","data":{"sessionID":"oc2-s1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.execution.started","data":{"sessionID":"oc2-s1","executionID":"ex-1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.inbox.delivered","data":{"sessionID":"oc2-s1","inboxID":"in-1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.text.delta","data":{"sessionID":"oc2-s1","delta":"hi"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.tool.called","data":{"sessionID":"oc2-s1","tool":"shell"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"form.created","data":{"sessionID":"oc2-s1","formID":"f-1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.execution.succeeded","data":{"sessionID":"oc2-s1","executionID":"ex-1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.execution.started","data":{"sessionID":"oc2-s1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.execution.interrupted","data":{"sessionID":"oc2-s1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"session.execution.failed","data":{"sessionID":"oc2-s1"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"future.vendor.event","data":{"sessionID":"oc2-s1"}}}"#, "\n"
    );

    let driver = OpenCodeProviderDriver::from_version(Some("2.1.0"));
    assert_eq!(driver.generation(), OpenCodeGeneration::V2);
    let events = run_driver_replay(&driver, &parse_replay_ndjson(ndjson)?)?;
    assert_eq!(events.len(), 11);
    assert_eq!(events[0].event_type(), "provider_thread.updated");
    assert_eq!(events[1].event_type(), "provider_turn.updated");
    assert_eq!(events[2].event_type(), "provider_turn.updated");
    assert_eq!(events[3].event_type(), "turn_item.updated");
    assert_eq!(events[4].event_type(), "turn_item.updated");
    assert_eq!(events[5].event_type(), "runtime_request.updated");
    assert!(matches!(
        &events[6],
        ProviderAdapterEvent::TurnTerminalCompleted {
            status: TurnTerminalSuccessStatus::Completed,
            thread_disposition: ThreadDisposition::Reusable,
            ..
        }
    ));
    assert_eq!(events[7].extra().get("unreadableFallback"), Some(&json!(true)));
    assert!(matches!(
        &events[8],
        ProviderAdapterEvent::TurnTerminalCompleted {
            status: TurnTerminalSuccessStatus::Interrupted,
            extra,
            ..
        } if extra.get("unreadableFallback") == Some(&json!(true))
    ));
    assert!(matches!(
        &events[9],
        ProviderAdapterEvent::TurnTerminalFailed { failure, extra, .. }
        if extra.get("unreadableFallback") == Some(&json!(true))
            && failure.code.as_deref() == Some("session.execution.failed")
    ));
    assert!(matches!(&events[10], ProviderAdapterEvent::DiagnosticLog { level: DiagnosticLogLevel::Debug, .. }));
    Ok(())
}

#[test]
fn pi_rpc_launch_coop_correlation_streaming_and_extension_ui_replay() -> TestResult {
    let mut env = BTreeMap::new();
    env.insert(String::from("OLD_MCP_URL"), String::from("http://stale"));
    env.insert(String::from("OLD_MCP_BEARER_TOKEN"), String::from("stale"));
    env.insert(String::from("KEEP_VAR"), String::from("1"));
    let launch = build_pi_rpc_launch(&PiRpcLaunchConfig {
        binary_path: String::from("pi"),
        launch_args: vec![
            String::from("--resume"),
            String::from("--model"),
            String::from("sonnet"),
            String::from("--extension"),
            String::from("/ext/coop.ts"),
            String::from("--tools"),
            String::from("bash"),
        ],
        environment: env,
        mcp_session: Some(PiMcpSessionConfig {
            endpoint: String::from("http://127.0.0.1:8888/mcp"),
            authorization_header: String::from("Bearer secret-tok"),
        }),
        extension_path: Some(String::from("/ext/coop.ts")),
        session_path: Some(String::from("/sessions/s1.jsonl")),
        ephemeral: false,
        short_lived: true,
        disable_extensions: false,
        disable_tools: true,
        runtime_mode: Some(String::from("auto")),
    });
    assert!(launch.args.starts_with(&[String::from("--mode"), String::from("rpc"), String::from("--session"), String::from("/sessions/s1.jsonl")]));
    assert!(!launch.args.contains(&String::from("--resume")));
    assert!(!launch.args.contains(&String::from("--tools")));
    assert!(launch.args.contains(&String::from("--offline")));
    assert!(launch.args.contains(&String::from("--no-tools")));
    assert_eq!(launch.args.iter().filter(|a| a.as_str() == "/ext/coop.ts").count(), 1);
    assert!(!launch.env.contains_key("OLD_MCP_URL"));
    assert!(!launch.env.contains_key("OLD_MCP_BEARER_TOKEN"));
    assert_eq!(launch.env.get("COOP_CODE_MCP_BEARER_TOKEN").map(String::as_str), Some("secret-tok"));
    assert_eq!(launch.env.get("COOP_CODE_PI_RUNTIME_MODE").map(String::as_str), Some("approval-required"));

    // JsonlFramer handles split chunks, CRLF, oversized record drops, and EOF flush.
    let mut framer = JsonlFramer::new(32);
    let out1 = framer.push("{\"a\":1}\r\n{\"b\":");
    assert_eq!(out1.lines, vec![r#"{"a":1}"#]);
    let out2 = framer.push(&format!("{}\n{}", "x".repeat(40), "{\"tail\":true}"));
    assert_eq!(out2.dropped_lengths.len(), 1);
    assert!(out2.lines.is_empty());
    let out3 = framer.flush_eof();
    assert_eq!(out3.lines, vec![r#"{"tail":true}"#]);

    // PiRpcCodec correlates coop-0/coop-1, keeps unmatched responses as events, fails pending on EOF.
    let mut codec = PiRpcCodec::new();
    let (id0, req0) = codec.encode_request("get_state", Map::new());
    let (id1, _) = codec.encode_request("prompt", Map::new());
    assert_eq!((id0.as_str(), id1.as_str()), ("coop-0", "coop-1"));
    assert_eq!(req0.get("type"), Some(&json!("get_state")));
    assert_eq!(codec.pending_count(), 2);
    assert_eq!(codec.handle_inbound_line("not-json"), PiInboundOutcome::DroppedNonJson);
    assert!(matches!(
        codec.handle_inbound_line(r#"{"type":"response","id":"coop-0","command":"get_state","success":true,"data":{"ready":true}}"#),
        PiInboundOutcome::Response { id, command, result: Ok(data) }
        if id == "coop-0" && command == "get_state" && data.get("ready") == Some(&json!(true))
    ));
    assert!(matches!(
        codec.handle_inbound_line(r#"{"type":"response","id":"foreign-9","command":"x","success":true}"#),
        PiInboundOutcome::Event(_)
    ));
    let failed = codec.fail_all_pending("eof");
    assert_eq!(failed.len(), 1);
    assert!(matches!(&failed[0], PiInboundOutcome::Response { id, result: Err(msg), .. } if id == "coop-1" && msg == "eof"));

    // extension_ui_response distinguishes empty string "" from cancelled: true.
    assert_eq!(
        build_extension_ui_response("ui-1", &PiUiReply::Value(String::new())),
        json!({"type": "extension_ui_response", "id": "ui-1", "value": ""})
    );
    assert_eq!(
        build_extension_ui_response("ui-1", &PiUiReply::Cancelled),
        json!({"type": "extension_ui_response", "id": "ui-1", "cancelled": true})
    );
    assert_eq!(
        build_extension_ui_response("ui-2", &PiUiReply::Confirm(true)),
        json!({"type": "extension_ui_response", "id": "ui-2", "confirmed": true})
    );

    let ndjson = concat!(
        r#"{"type":"transcript_start","provider":"pi","protocol":"pi.rpc-jsonl","version":"1","scenario":"pi_stream_ui"}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"agent_start","sessionId":"pi-s1"}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"stale"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"fresh"}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0}}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"extension_ui_request","id":"ui-1","method":"confirm","title":"Run tests?"}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"extension_ui_request","id":"ui-2","method":"input","title":"Note"}}"#, "\n",
        r#"{"type":"emit_inbound","frame":{"type":"agent_settled","sessionId":"pi-s1","turnId":"t-1","aborted":true}}"#, "\n"
    );
    let driver = PiProviderDriver::new();
    let events = run_driver_replay(&driver, &parse_replay_ndjson(ndjson)?)?;
    assert_eq!(events.len(), 9);
    let ProviderAdapterEvent::TurnItemUpdated { turn_item, .. } = &events[5] else {
        return Err("expected text_end TurnItemUpdated".into());
    };
    assert_eq!(turn_item.get("text"), Some(&json!("fresh")));
    assert_eq!(events[6].event_type(), "runtime_request.updated");
    assert_eq!(events[7].event_type(), "runtime_request.updated");
    assert!(matches!(
        &events[8],
        ProviderAdapterEvent::TurnTerminalCompleted { status: TurnTerminalSuccessStatus::Interrupted, .. }
    ));
    let _ = Value::Null;
    Ok(())
}
