use std::collections::BTreeMap;
use std::time::Duration;

use coop_provider_core::{ProviderAdapterEvent, ProviderDriver, TurnTerminalSuccessStatus};
use serde_json::{Map, json};

use crate::{
    COOP_CODE_MCP_BEARER_ENV, COOP_CODE_MCP_URL_ENV, COOP_CODE_PI_MCP_EXTENSION_PATH_ENV,
    COOP_CODE_PI_RUNTIME_MODE_ENV, JsonlFramer, OPENCODE_LEGACY_PASSWORD_ENV,
    OPENCODE_PASSWORD_ENV, OPENCODE_SERVER_PASSWORD_ENV, OpenCode2StreamEvent, OpenCodeGeneration,
    OpenCodeProviderDriver, OpenCodeQuestionDescriptor, PiInboundOutcome, PiMcpSessionConfig,
    PiProviderDriver, PiRpcCodec, PiRpcLaunchConfig, PiUiReply, RpcHttpProviderError, SseDecoder,
    await_sse_with_liveness, basic_auth_header, build_extension_ui_response,
    build_opencode_v1_launch, build_pi_rpc_launch, build_v2_server_env, decode_v2_sse_event,
    encode_opencode2_password, extra_routes, generate_opencode2_password,
    parse_server_url_from_output, routes, select_opencode_generation, to_permission_reply,
    to_question_answers, wait_for_server_ready,
};

#[test]
fn unauthorized_error_names_the_endpoint() {
    let error = RpcHttpProviderError::Unauthorized {
        endpoint: "127.0.0.1:4096".to_owned(),
    };
    assert_eq!(
        error.to_string(),
        "rpc endpoint `127.0.0.1:4096` rejected the credentials"
    );
    assert!(format!("{error:?}").contains("Unauthorized"));
}

#[test]
fn sse_decoder_handles_multiline_crlf_comments_and_finish() {
    let mut dec = SseDecoder::new();
    let f1 =
        dec.push(": heartbeat\r\nevent: message\r\nid: 7\r\ndata: {\"a\":1}\r\ndata: line2\r\n");
    assert!(f1.is_empty());
    let f2 = dec.push("\r\ndata: tail");
    assert_eq!(f2.len(), 1);
    assert_eq!(f2[0].event.as_deref(), Some("message"));
    assert_eq!(f2[0].id.as_deref(), Some("7"));
    assert_eq!(f2[0].data, "{\"a\":1}\nline2");
    let f3 = dec.finish();
    assert_eq!(f3.len(), 1);
    assert_eq!(f3[0].data, "tail");
}

#[test]
fn opencode_v1_launch_readiness_auth_and_replies() {
    let mut env = BTreeMap::new();
    env.insert(OPENCODE_SERVER_PASSWORD_ENV.to_owned(), "s3cr3t".to_owned());
    let launch = build_opencode_v1_launch("opencode", None, 4096, None, &env);
    assert_eq!(
        launch.args,
        vec!["serve", "--hostname=127.0.0.1", "--port=4096"]
    );
    assert_eq!(launch.timeout, Duration::from_secs(30));
    assert_eq!(
        launch
            .env
            .get(OPENCODE_SERVER_PASSWORD_ENV)
            .map(String::as_str),
        Some("s3cr3t")
    );
    assert_eq!(basic_auth_header("päss"), "Basic b3BlbmNvZGU6cMOkc3M=");
    // Unfinished trailing line must not satisfy readiness parser.
    assert_eq!(
        parse_server_url_from_output("opencode server listening on http://127.0.0.1:4096"),
        None
    );
    assert_eq!(
        parse_server_url_from_output("opencode server listening on http://127.0.0.1:4096\n"),
        Some("http://127.0.0.1:4096".to_owned())
    );
    assert_eq!(to_permission_reply("accept"), "once");
    assert_eq!(to_permission_reply("acceptForSession"), "always");
    assert_eq!(to_permission_reply("acceptAlways"), "always");
    assert_eq!(to_permission_reply("decline"), "reject");
    let questions = vec![OpenCodeQuestionDescriptor {
        header: "Target".to_owned(),
        question: "Pick target".to_owned(),
    }];
    let mut answers = Map::new();
    answers.insert("question-0-target".to_owned(), json!(["web", "desktop"]));
    assert_eq!(
        to_question_answers(&questions, &answers),
        vec![vec!["web".to_owned(), "desktop".to_owned()]]
    );
}

#[tokio::test]
async fn opencode_v1_wait_for_server_ready_parses_and_times_out()
-> Result<(), Box<dyn std::error::Error>> {
    let data = b"booting...\nopencode server listening on http://127.0.0.1:5123\n";
    let url = wait_for_server_ready(&data[..], Duration::from_secs(1), "test").await?;
    assert_eq!(url, "http://127.0.0.1:5123");

    let (writer, reader) = tokio::io::duplex(64);
    let err = wait_for_server_ready(reader, Duration::from_millis(20), "timeout-test").await;
    drop(writer);
    assert!(matches!(err, Err(RpcHttpProviderError::Transport { .. })));
    Ok(())
}

#[test]
fn opencode_v1_normalizes_core_events() -> Result<(), Box<dyn std::error::Error>> {
    let driver = OpenCodeProviderDriver::from_version(Some("1.4.2"));
    assert_eq!(driver.generation(), OpenCodeGeneration::V1);
    assert_eq!(driver.metadata().driver_kind, "opencode");

    let cases = [
        json!({ "type": "server.connected", "properties": {} }),
        json!({ "type": "session.created", "properties": { "info": { "id": "s1" } } }),
        json!({ "type": "session.status", "properties": { "sessionID": "s1", "status": { "type": "busy" } } }),
        json!({ "type": "message.updated", "properties": { "info": { "id": "m1", "sessionID": "s1" } } }),
        json!({ "type": "message.part.updated", "properties": { "part": { "sessionID": "s1", "id": "p1" } } }),
        json!({ "type": "message.part.delta", "properties": { "sessionID": "s1", "messageID": "m1", "delta": "hi" } }),
        json!({ "type": "todo.updated", "properties": { "sessionID": "s1", "todos": [] } }),
        json!({ "type": "permission.asked", "properties": { "sessionID": "s1", "id": "perm1" } }),
        json!({ "type": "permission.replied", "properties": { "sessionID": "s1", "requestID": "perm1", "reply": "once" } }),
        json!({ "type": "question.asked", "properties": { "sessionID": "s1", "id": "q1" } }),
        json!({ "type": "question.replied", "properties": { "sessionID": "s1", "requestID": "q1", "answers": [["yes"]] } }),
        json!({ "type": "question.rejected", "properties": { "sessionID": "s1", "requestID": "q1" } }),
        json!({ "type": "session.compacted", "properties": { "sessionID": "s1" } }),
        json!({ "type": "session.error", "properties": { "sessionID": "s1", "error": { "message": "boom" } } }),
        json!({ "type": "session.idle", "properties": { "sessionID": "s1" } }),
    ];
    for frame in cases {
        let events = driver.normalize_raw_frame(&frame)?;
        assert_eq!(events.len(), 1);
    }
    Ok(())
}

#[test]
fn opencode_v2_password_env_routes_and_unreadable_fallback()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        select_opencode_generation(Some("2.0.1")),
        OpenCodeGeneration::V2
    );
    assert_eq!(
        select_opencode_generation(Some("v2.3.0")),
        OpenCodeGeneration::V2
    );
    assert_eq!(
        select_opencode_generation(Some("1.9.0")),
        OpenCodeGeneration::V1
    );
    assert_eq!(select_opencode_generation(None), OpenCodeGeneration::V1);

    let pw = generate_opencode2_password()?;
    assert_eq!(pw.len(), 43);
    assert_eq!(encode_opencode2_password(&[0u8; 32]).len(), 43);

    let mut base_env = BTreeMap::new();
    base_env.insert(OPENCODE_LEGACY_PASSWORD_ENV.to_owned(), "old".to_owned());
    base_env.insert("KEEP".to_owned(), "1".to_owned());
    let v2_env = build_v2_server_env(&base_env, &pw);
    assert!(!v2_env.contains_key(OPENCODE_LEGACY_PASSWORD_ENV));
    assert_eq!(v2_env.get(OPENCODE_PASSWORD_ENV), Some(&pw));
    assert_eq!(v2_env.get("KEEP").map(String::as_str), Some("1"));

    assert_eq!(routes::events().path, "/api/event");
    assert_eq!(
        routes::session_prompt("s/1").path,
        "/api/session/s%2F1/prompt"
    );
    assert_eq!(
        routes::session_revert_stage("s1").path,
        "/api/session/s1/revert/stage"
    );
    assert_eq!(
        extra_routes::form_reply("s1", "f1").path,
        "/api/session/s1/form/f1/reply"
    );
    assert_eq!(
        extra_routes::permission_reply("s1", "p1").path,
        "/api/session/s1/permission/p1/reply"
    );
    assert_eq!(extra_routes::goal_get().path, "/api/rpc/opencode.goal/get");

    let start_bad = r#"{"type":"session.execution.started","data":{"sessionID":"sess-9"}}"#;
    assert_eq!(
        decode_v2_sse_event(start_bad),
        OpenCode2StreamEvent::UnreadableExecutionStarted {
            session_id: "sess-9".to_owned()
        }
    );
    let end_bad = r#"{"type":"session.execution.failed","data":{"sessionID":"sess-9"}}"#;
    assert_eq!(
        decode_v2_sse_event(end_bad),
        OpenCode2StreamEvent::UnreadableExecutionEnded {
            execution_type: "session.execution.failed".to_owned(),
            session_id: "sess-9".to_owned()
        }
    );
    let driver = OpenCodeProviderDriver::new(OpenCodeGeneration::V2);
    let events = driver.normalize_raw_frame(&serde_json::from_str(end_bad)?)?;
    assert!(matches!(
        events.first(),
        Some(ProviderAdapterEvent::TurnTerminalFailed { .. })
    ));
    let skipped = decode_v2_sse_event(r#"not-json"#);
    assert!(matches!(skipped, OpenCode2StreamEvent::Skipped { .. }));
    Ok(())
}

#[tokio::test]
async fn opencode_v2_sse_liveness_timeout_fails() {
    let err = await_sse_with_liveness(
        "http://127.0.0.1:4096",
        Duration::from_millis(20),
        std::future::pending::<Result<(), RpcHttpProviderError>>(),
    )
    .await;
    assert!(matches!(err, Err(RpcHttpProviderError::Transport { .. })));
}

#[test]
fn pi_launch_strips_mcp_env_and_injects_session_credentials() {
    let mut env = BTreeMap::new();
    env.insert("PARENT_MCP_URL".to_owned(), "http://stale".to_owned());
    env.insert("parent_mcp_bearer_token".to_owned(), "stale-tok".to_owned());
    env.insert(
        COOP_CODE_PI_MCP_EXTENSION_PATH_ENV.to_owned(),
        "/old.ts".to_owned(),
    );
    env.insert("PATH".to_owned(), "/usr/bin".to_owned());

    let spec = build_pi_rpc_launch(&PiRpcLaunchConfig {
        binary_path: "pi".to_owned(),
        launch_args: vec![
            "--print".to_owned(),
            "--model".to_owned(),
            "sonnet".to_owned(),
        ],
        environment: env,
        mcp_session: Some(PiMcpSessionConfig {
            endpoint: "http://127.0.0.1:9999/mcp".to_owned(),
            authorization_header: "Bearer fresh-token".to_owned(),
        }),
        extension_path: Some("/ext/pi-coop-mcp-extension.ts".to_owned()),
        session_path: Some("/tmp/s.jsonl".to_owned()),
        ephemeral: false,
        short_lived: true,
        disable_extensions: false,
        disable_tools: false,
        runtime_mode: Some("auto".to_owned()),
    });

    assert_eq!(
        spec.args,
        vec![
            "--mode",
            "rpc",
            "--session",
            "/tmp/s.jsonl",
            "--model",
            "sonnet",
            "--offline",
            "--extension",
            "/ext/pi-coop-mcp-extension.ts",
        ]
    );
    assert!(!spec.env.contains_key("PARENT_MCP_URL"));
    assert!(!spec.env.contains_key("parent_mcp_bearer_token"));
    assert_eq!(
        spec.env
            .get(COOP_CODE_PI_MCP_EXTENSION_PATH_ENV)
            .map(String::as_str),
        Some("/ext/pi-coop-mcp-extension.ts")
    );
    assert_eq!(
        spec.env.get(COOP_CODE_MCP_URL_ENV).map(String::as_str),
        Some("http://127.0.0.1:9999/mcp")
    );
    assert_eq!(
        spec.env.get(COOP_CODE_MCP_BEARER_ENV).map(String::as_str),
        Some("fresh-token")
    );
    assert_eq!(
        spec.env
            .get(COOP_CODE_PI_RUNTIME_MODE_ENV)
            .map(String::as_str),
        Some("approval-required")
    );
}

#[test]
fn pi_codec_correlates_coop_ids_and_framer_drops_oversized() {
    let mut codec = PiRpcCodec::new();
    let (id0, req0) = codec.encode_request("get_state", Map::new());
    let (id1, _) = codec.encode_request("prompt", Map::new());
    assert_eq!(id0, "coop-0");
    assert_eq!(id1, "coop-1");
    assert_eq!(req0.get("id"), Some(&json!("coop-0")));
    assert_eq!(req0.get("type"), Some(&json!("get_state")));

    let out0 = codec.handle_inbound_line(
        r#"{"type":"response","id":"coop-0","command":"get_state","success":true,"data":{"ready":true}}"#,
    );
    assert_eq!(
        out0,
        PiInboundOutcome::Response {
            id: "coop-0".to_owned(),
            command: "get_state".to_owned(),
            result: Ok(json!({ "ready": true })),
        }
    );
    // Unmatched response id routes to event stream instead of being swallowed.
    let unknown = codec
        .handle_inbound_line(r#"{"type":"response","id":"coop-999","command":"x","success":true}"#);
    assert!(matches!(unknown, PiInboundOutcome::Event(_)));
    assert_eq!(codec.pending_count(), 1);
    let failed = codec.fail_all_pending("eof");
    assert_eq!(failed.len(), 1);

    let mut framer = JsonlFramer::new(10);
    let res = framer.push("01234567890\nshort\ntail");
    assert_eq!(res.dropped_lengths, vec![11]);
    assert_eq!(res.lines, vec!["short"]);
    assert_eq!(framer.flush_eof().lines, vec!["tail"]);
}

#[test]
fn pi_driver_streams_content_index_and_distinguishes_empty_vs_cancel()
-> Result<(), Box<dyn std::error::Error>> {
    let driver = PiProviderDriver::new();
    assert_eq!(driver.metadata().driver_kind, "pi");

    driver.normalize_raw_frame(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_start", "contentIndex": 0 }
    }))?;
    driver.normalize_raw_frame(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": "stale" }
    }))?;
    // Reconnect re-emits text_start for index 0 and abandons incomplete buffer.
    driver.normalize_raw_frame(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_start", "contentIndex": 0 }
    }))?;
    let ended = driver.normalize_raw_frame(&json!({
        "type": "message_update",
        "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": "fresh" }
    }))?;
    match ended.first() {
        Some(ProviderAdapterEvent::TurnItemUpdated { turn_item, .. }) => {
            assert_eq!(turn_item.get("text"), Some(&json!("fresh")));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let settled =
        driver.normalize_raw_frame(&json!({ "type": "agent_settled", "aborted": true }))?;
    assert!(matches!(
        settled.first(),
        Some(ProviderAdapterEvent::TurnTerminalCompleted {
            status: TurnTerminalSuccessStatus::Interrupted,
            ..
        })
    ));

    let empty_val = build_extension_ui_response("req-1", &PiUiReply::Value(String::new()));
    let cancelled = build_extension_ui_response("req-1", &PiUiReply::Cancelled);
    let confirmed = build_extension_ui_response("req-1", &PiUiReply::Confirm(true));
    assert_eq!(
        empty_val,
        json!({ "type": "extension_ui_response", "id": "req-1", "value": "" })
    );
    assert_eq!(
        cancelled,
        json!({ "type": "extension_ui_response", "id": "req-1", "cancelled": true })
    );
    assert_eq!(
        confirmed,
        json!({ "type": "extension_ui_response", "id": "req-1", "confirmed": true })
    );
    Ok(())
}

#[test]
fn sse_decoder_large_multiline_chunk_is_linear_and_exact() {
    let mut dec = SseDecoder::new();
    let mut payload = String::with_capacity(320_000);
    for i in 0..4_000usize {
        payload.push_str(": comment\r\nevent: tick\r\ndata: line1-");
        payload.push_str(&i.to_string());
        payload.push_str("\r\ndata: line2-");
        payload.push_str(&i.to_string());
        payload.push_str("\r\n\r\n");
    }
    payload.push_str("data: split-a\r");

    let start = std::time::Instant::now();
    let frames = dec.push(&payload);
    let elapsed = start.elapsed();
    assert_eq!(frames.len(), 4_000);
    assert_eq!(frames[0].event.as_deref(), Some("tick"));
    assert_eq!(frames[0].data, "line1-0\nline2-0");
    assert_eq!(frames[3_999].data, "line1-3999\nline2-3999");
    assert!(
        elapsed < Duration::from_secs(2),
        "expected O(N) decode, took {elapsed:?}"
    );

    let more = dec.push("\ndata: split-b\r\n\r\ndata: eof-tail");
    assert_eq!(more.len(), 1);
    assert_eq!(more[0].data, "split-a\nsplit-b");
    let flushed = dec.finish();
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].data, "eof-tail");
}

#[test]
fn opencode_v1_prompt_async_mcp_multimodal_and_out_of_order_deltas()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_provider_core::ResolvedAttachment;
    let tmp = std::env::temp_dir().join(format!("coop-oc1-test-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let img_path = tmp.join("pic one.png");
    let pdf_path = tmp.join("doc.pdf");
    let pasted_path = tmp.join("paste.pdf");
    std::fs::write(&img_path, [0x89, b'P', b'N', b'G'])?;
    std::fs::write(&pdf_path, b"%PDF-1.4\n")?;
    std::fs::write(&pasted_path, b"%PDF-1.4\n")?;

    let attachments = vec![
        ResolvedAttachment {
            id: "a1".into(),
            kind: "image".into(),
            name: "pic one.png".into(),
            mime_type: "image/png".into(),
            path: img_path.clone(),
            extracted_text_path: None,
            source: None,
        },
        ResolvedAttachment {
            id: "a2".into(),
            kind: "file".into(),
            name: "doc.pdf".into(),
            mime_type: "application/pdf".into(),
            path: pdf_path.clone(),
            extracted_text_path: None,
            source: None,
        },
        ResolvedAttachment {
            id: "a3".into(),
            kind: "file".into(),
            name: "paste.pdf".into(),
            mime_type: "application/pdf".into(),
            path: pasted_path.clone(),
            extracted_text_path: None,
            source: Some("pasted-text".into()),
        },
        ResolvedAttachment {
            id: "a4".into(),
            kind: "file".into(),
            name: "missing.png".into(),
            mime_type: "image/png".into(),
            path: tmp.join("nope.png"),
            extracted_text_path: None,
            source: None,
        },
    ];
    let slug = crate::parse_open_code_model_slug("anthropic/claude-sonnet-4").ok_or("bad slug")?;
    let route = crate::v1_routes::prompt_async("s/1", Some("/work/my repo"));
    assert_eq!(
        route.url_for("http://127.0.0.1:4096/"),
        "http://127.0.0.1:4096/session/s%2F1/prompt_async?directory=%2Fwork%2Fmy%20repo"
    );
    assert_eq!(
        crate::v1_routes::mcp_add(Some("/repo")).url_for("http://127.0.0.1:4096"),
        "http://127.0.0.1:4096/mcp?directory=%2Frepo"
    );

    let body = crate::build_opencode_v1_prompt_async_body(
        Some(&slug),
        "inspect",
        &attachments,
        Some("msg-1"),
        None,
        Some("high"),
    );
    let parts = body["parts"].as_array().ok_or("missing parts")?;
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0], json!({ "type": "text", "text": "inspect" }));
    assert_eq!(parts[1]["type"], json!("file"));
    assert!(
        parts[1]["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("file://") && u.contains("pic%20one.png"))
    );
    assert_eq!(parts[2]["mime"], json!("application/pdf"));

    let mcp_body = crate::build_opencode_v1_mcp_add_body(
        "coop-code",
        "http://127.0.0.1:9999/mcp",
        Some("Bearer tok"),
    );
    assert_eq!(mcp_body["config"]["type"], json!("remote"));
    assert_eq!(
        mcp_body["config"]["headers"]["Authorization"],
        json!("Bearer tok")
    );
    let _ = std::fs::remove_dir_all(&tmp);

    // Out-of-order message.part.delta before message.part.updated must buffer and flush losslessly.
    let driver = OpenCodeProviderDriver::from_version(Some("1.4.2"));
    assert!(driver.metadata().capabilities.threads.can_rollback_thread);
    let d1 = driver.normalize_raw_frame(&json!({
        "type": "message.part.delta",
        "properties": { "sessionID": "s1", "messageID": "m1", "partID": "p1", "field": "text", "delta": "hello " }
    }))?;
    let d2 = driver.normalize_raw_frame(&json!({
        "type": "message.part.delta",
        "properties": { "sessionID": "s1", "messageID": "m1", "partID": "p1", "field": "text", "delta": "world" }
    }))?;
    assert!(
        matches!(&d1[0], ProviderAdapterEvent::TurnItemUpdated { turn_item, .. } if turn_item["buffered"] == json!(true))
    );
    assert!(
        matches!(&d2[0], ProviderAdapterEvent::TurnItemUpdated { turn_item, .. } if turn_item["buffered"] == json!(true))
    );
    let snap = driver.normalize_raw_frame(&json!({
        "type": "message.part.updated",
        "properties": { "part": { "sessionID": "s1", "id": "p1", "type": "text", "text": "" } }
    }))?;
    assert!(matches!(
        &snap[0],
        ProviderAdapterEvent::TurnItemUpdated { turn_item, .. }
            if turn_item["part"]["text"] == json!("hello world") && turn_item["flushedDeltaCount"] == json!(2)
    ));
    let d3 = driver.normalize_raw_frame(&json!({
        "type": "message.part.delta",
        "properties": { "sessionID": "s1", "messageID": "m1", "partID": "p1", "field": "text", "delta": "!" }
    }))?;
    assert!(matches!(
        &d3[0],
        ProviderAdapterEvent::TurnItemUpdated { turn_item, .. }
            if turn_item["buffered"] == json!(false) && turn_item["text"] == json!("hello world!")
    ));
    let err_ev = driver.normalize_raw_frame(&json!({
        "type": "session.error",
        "properties": { "sessionID": "s1", "error": { "name": "ApiError", "data": { "message": "upstream 502" } } }
    }))?;
    assert!(
        matches!(&err_ev[0], ProviderAdapterEvent::TurnTerminalFailed { failure, .. } if failure.message == "upstream 502")
    );
    Ok(())
}

#[test]
fn opencode_v2_query_url_tolerance_form_mcp_revert_and_files()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_provider_core::ResolvedAttachment;
    assert_eq!(
        extra_routes::shell_jobs("s 1").url_for("http://127.0.0.1:4096/"),
        "http://127.0.0.1:4096/api/experimental/job?sessionID=s%201&kind=shell&descendants=true"
    );
    let mcp_name = crate::session_mcp_server_name("thread/1");
    assert_eq!(mcp_name, "coop-code-thread-1");
    assert_eq!(
        extra_routes::mcp_put_for_directory(&mcp_name, "/repo dir")
            .url_for("http://127.0.0.1:4096"),
        "http://127.0.0.1:4096/api/experimental/mcp/coop-code-thread-1?directory=%2Frepo%20dir"
    );
    assert_eq!(
        extra_routes::mcp_remove_for_directory(&mcp_name, "/repo").url_for("http://127.0.0.1:4096"),
        "http://127.0.0.1:4096/api/experimental/mcp/coop-code-thread-1?directory=%2Frepo"
    );
    assert_eq!(
        routes::session_revert_stage("s1").url_for("http://127.0.0.1:4096"),
        "http://127.0.0.1:4096/api/session/s1/revert/stage"
    );
    assert_eq!(
        routes::session_revert_commit("s1").url_for("http://127.0.0.1:4096"),
        "http://127.0.0.1:4096/api/session/s1/revert/commit"
    );
    assert_eq!(
        routes::session_revert_clear("s1").url_for("http://127.0.0.1:4096"),
        "http://127.0.0.1:4096/api/session/s1/revert"
    );
    assert_eq!(
        crate::build_v2_revert_stage_body("m-9", false),
        json!({"messageID": "m-9", "files": false})
    );
    assert_eq!(
        crate::build_v2_form_reply_body(json!({"choice": "ok"})),
        json!({"answer": {"choice": "ok"}})
    );

    // Unknown / extension frames without `data` object must never abort SSE decoding.
    assert_eq!(
        decode_v2_sse_event(r#"{"type":"server.heartbeat"}"#),
        OpenCode2StreamEvent::Skipped {
            event_type: "server.heartbeat".to_owned()
        }
    );
    assert_eq!(
        decode_v2_sse_event(r#"{"type":"vendor.extension","data":null}"#),
        OpenCode2StreamEvent::Skipped {
            event_type: "vendor.extension".to_owned()
        }
    );

    let driver = OpenCodeProviderDriver::new(OpenCodeGeneration::V2);
    let form_ev = driver.normalize_raw_frame(&json!({
        "type": "form.asked",
        "data": { "sessionID": "s1", "id": "form-1" }
    }))?;
    assert!(matches!(
        &form_ev[0],
        ProviderAdapterEvent::RuntimeRequestUpdated { runtime_request, .. }
            if runtime_request["kind"] == json!("form") && runtime_request["status"] == json!("pending")
    ));

    let tmp = std::env::temp_dir().join(format!("coop-oc2-test-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let img = tmp.join("shot.webp");
    std::fs::write(&img, [0x52, 0x49, 0x46, 0x46])?;
    let atts = vec![ResolvedAttachment {
        id: "img1".into(),
        kind: "image".into(),
        name: "shot.webp".into(),
        mime_type: "image/webp".into(),
        path: img,
        extracted_text_path: None,
        source: None,
    }];
    let local_body = crate::build_v2_prompt_body("m1", "check", &atts, false);
    assert_eq!(local_body["files"].as_array().map(Vec::len), Some(1));
    assert!(
        local_body["files"][0]["uri"]
            .as_str()
            .is_some_and(|u| u.starts_with("file://"))
    );
    let ext_body = crate::build_v2_prompt_body("m1", "check", &atts, true);
    assert!(ext_body.get("files").is_none());
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

#[test]
fn pi_compact_with_instructions_rollback_frames_and_ui_reply() {
    let mut codec = PiRpcCodec::new();
    let (_, bare_compact) = codec.encode_compact_request(None);
    assert_eq!(bare_compact, json!({"id": "coop-0", "type": "compact"}));
    let (_, custom_compact) = codec.encode_compact_request(Some("  keep test results  "));
    assert_eq!(
        custom_compact,
        json!({"id": "coop-1", "type": "compact", "customInstructions": "keep test results"})
    );
    let (_, entries_all) = codec.encode_get_entries_request(None);
    assert_eq!(entries_all, json!({"id": "coop-2", "type": "get_entries"}));
    let (_, entries_since) = codec.encode_get_entries_request(Some("entry-5"));
    assert_eq!(
        entries_since,
        json!({"id": "coop-3", "type": "get_entries", "since": "entry-5"})
    );
    let (_, fork_req) = codec.encode_fork_request("entry-7");
    assert_eq!(
        fork_req,
        json!({"id": "coop-4", "type": "fork", "entryId": "entry-7"})
    );
    let (_, state_req) = codec.encode_get_state_request();
    assert_eq!(state_req, json!({"id": "coop-5", "type": "get_state"}));
    assert!(crate::is_pi_fork_cancelled(&json!({"cancelled": true})));
    assert_eq!(
        crate::extract_pi_session_file(&json!({"sessionFile": "/tmp/fork.jsonl"})),
        Some("/tmp/fork.jsonl")
    );

    let ui_req = json!({"type": "extension_ui_request", "id": "ui-9", "method": "confirm"});
    assert_eq!(
        crate::build_extension_ui_response_for_request(&ui_req, &PiUiReply::Confirm(false)),
        Some(json!({"type": "extension_ui_response", "id": "ui-9", "confirmed": false}))
    );
    assert_eq!(
        crate::build_extension_ui_response_for_request(&ui_req, &PiUiReply::Value(String::new())),
        Some(json!({"type": "extension_ui_response", "id": "ui-9", "value": ""}))
    );
    assert_eq!(
        crate::build_extension_ui_response_for_request(&ui_req, &PiUiReply::Cancelled),
        Some(json!({"type": "extension_ui_response", "id": "ui-9", "cancelled": true}))
    );
}

#[test]
fn opencode_v2_unreadable_error_and_pi_image_prompt_fields()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        crate::extract_v2_error_message(
            r#"{"type":"session.execution.failed","data":{"sessionID":"s1","error":{"message":"rate limit"}}}"#
        )
        .as_deref(),
        Some("rate limit")
    );
    assert_eq!(
        crate::v1_routes::session_update("s/1", Some("/repo")).url_for("http://127.0.0.1:4096"),
        "http://127.0.0.1:4096/session/s%2F1?directory=%2Frepo"
    );

    let tmp = std::env::temp_dir().join(format!("coop-pi-img-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let png = tmp.join("a.png");
    std::fs::write(&png, [0x89, 0x50, 0x4E, 0x47])?;
    let svg = tmp.join("b.svg");
    std::fs::write(&svg, b"<svg/>")?;
    let atts = vec![
        coop_provider_core::ResolvedAttachment {
            id: "i1".into(),
            kind: "image".into(),
            name: "a.png".into(),
            mime_type: "image/png".into(),
            path: png,
            extracted_text_path: None,
            source: None,
        },
        coop_provider_core::ResolvedAttachment {
            id: "i2".into(),
            kind: "image".into(),
            name: "b.svg".into(),
            mime_type: "image/svg+xml".into(),
            path: svg,
            extracted_text_path: None,
            source: None,
        },
        coop_provider_core::ResolvedAttachment {
            id: "i3".into(),
            kind: "image".into(),
            name: "missing.png".into(),
            mime_type: "image/png".into(),
            path: tmp.join("missing.png"),
            extracted_text_path: None,
            source: None,
        },
    ];
    let fields = crate::build_pi_prompt_fields("describe image", &atts);
    assert_eq!(fields["message"], "describe image");
    let images = fields["images"].as_array().ok_or("missing images")?;
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["type"], "image");
    assert_eq!(images[0]["mimeType"], "image/png");
    assert_eq!(images[0]["data"], "iVBORw==");
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

#[test]
fn terminal_errors_keep_quota_metadata_across_http_and_pi() -> Result<(), Box<dyn std::error::Error>>
{
    let error = json!({"message":"busy","data":{"statusCode":429,"resetAt":"2030-01-01T00:00:00Z","isRetryable":false}});
    let pi = PiProviderDriver::new();
    let v1 = OpenCodeProviderDriver::new(OpenCodeGeneration::V1);
    let v2 = OpenCodeProviderDriver::new(OpenCodeGeneration::V2);
    for events in [
        pi.normalize_raw_frame(&json!({"type":"agent_settled","sessionId":"s","error":error}))?,
        v1.normalize_raw_frame(&json!({"type":"session.error","properties":{"sessionID":"s","error":error}}))?,
        v2.normalize_raw_frame(&json!({"type":"session.execution.failed","data":{"sessionID":"s","executionID":"e","error":error}}))?,
    ] {
        assert!(matches!(events.as_slice(), [ProviderAdapterEvent::TurnTerminalFailed {failure,..}]
            if failure.class==coop_provider_core::ProviderFailureClass::UsageLimit
            && failure.retryable==Some(false)
            && failure.reset_at.as_deref()==Some("2030-01-01T00:00:00Z")));
    }
    Ok(())
}
