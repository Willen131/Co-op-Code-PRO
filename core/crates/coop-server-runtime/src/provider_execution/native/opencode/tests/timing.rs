use super::*;
use std::time::Instant;

#[tokio::test]
async fn v1_excludes_prior_messages_tool_execution_retry_and_summary() -> TestResult {
    let session = session("oc1-timing")?;
    let mut state = session.running().await?;
    let mut reply = Reply::default();
    reply.prior_messages.insert("old".into());
    let sent = Instant::now();
    state.set_timing_now(sent);
    state.mark_prompt_dispatched();
    for (ms, kind, mut properties) in [
        (
            10,
            "message.updated",
            json!({"info":{"sessionID":"s","role":"assistant","id":"old"}}),
        ),
        (
            20,
            "message.part.delta",
            json!({"messageID":"old","partID":"p","field":"text","delta":"old"}),
        ),
        (
            30,
            "message.updated",
            json!({"info":{"sessionID":"s","role":"assistant","id":"a"}}),
        ),
        (
            600,
            "message.part.updated",
            json!({"part":{"sessionID":"s","messageID":"a","id":"p","callID":"call","type":"tool","tool":"read","state":{"status":"pending"}}}),
        ),
        (
            1000,
            "message.part.delta",
            json!({"messageID":"a","partID":"p","field":"state.raw","delta":"{}"}),
        ),
        (
            1600,
            "message.part.updated",
            json!({"part":{"sessionID":"s","messageID":"a","id":"p","callID":"call","type":"tool","state":{"status":"running"}}}),
        ),
        (
            6600,
            "message.part.updated",
            json!({"part":{"sessionID":"s","messageID":"a","id":"p","type":"tool","state":{"status":"completed"}}}),
        ),
        (6700, "session.status", json!({"status":{"type":"retry"}})),
        (9700, "session.status", json!({"status":{"type":"busy"}})),
        (
            9900,
            "message.part.updated",
            json!({"part":{"sessionID":"s","messageID":"a","id":"r","type":"reasoning","text":""}}),
        ),
        (
            10200,
            "message.part.delta",
            json!({"messageID":"a","partID":"r","field":"text","delta":"think"}),
        ),
        (
            10500,
            "message.updated",
            json!({"info":{"sessionID":"s","role":"assistant","id":"summary","summary":true}}),
        ),
        (20500, "session.compacted", json!({})),
        (
            21300,
            "message.part.delta",
            json!({"messageID":"a","partID":"answer","field":"text","delta":"ok"}),
        ),
        (25000, "session.idle", json!({})),
    ] {
        state.set_timing_now(sent + Duration::from_millis(ms));
        properties["sessionID"] = json!("s");
        let event = json!({"type":kind,"properties":properties});
        reply.v1_event(&mut state, "s", &event).await?;
        if ms == 1000 {
            assert_eq!(state.timing_usage(100)["outputDurationMs"], 1000);
        }
    }
    // 1600 ms before execution, 500 ms after retry, 800 ms after compaction.
    assert_eq!(
        state.timing_usage(100),
        json!({"outputTokens":100,"ttftMs":600,"outputDurationMs":2900})
    );
    Ok(())
}

#[tokio::test]
async fn v2_times_input_deltas_and_resumption_but_not_replays_or_terminal_flush() -> TestResult {
    let session = session("oc2-timing")?;
    let mut state = session.running().await?;
    let server = Server {
        http: Client::builder().no_proxy().build()?,
        origin: "http://127.0.0.1:9".into(),
    };
    let mut reply = Reply::default();
    let sent = Instant::now();
    state.set_timing_now(sent);
    state.mark_prompt_dispatched();
    for (ms, kind, mut data) in [
        (10, "session.execution.started", json!({})),
        (
            20,
            "session.tool.called",
            json!({"executionID":"other","id":"old"}),
        ),
        (
            600,
            "session.tool.input.started",
            json!({"id":"call","name":"read"}),
        ),
        (
            1000,
            "session.tool.input.delta",
            json!({"id":"call","delta":"{}"}),
        ),
        (1600, "session.tool.called", json!({"id":"call","input":{}})),
        (
            3600,
            "session.tool.output.delta",
            json!({"id":"call","delta":"contents"}),
        ),
        (
            6600,
            "session.tool.success",
            json!({"id":"call","output":"contents"}),
        ),
        (6700, "session.retry.scheduled", json!({})),
        (9700, "session.step.started", json!({})),
        (
            10200,
            "session.reasoning.delta",
            json!({"assistantMessageID":"a","ordinal":0,"delta":"think"}),
        ),
        (
            10400,
            "session.reasoning.ended",
            json!({"assistantMessageID":"a","ordinal":0,"text":"think"}),
        ),
        (10500, "session.compaction.started", json!({"id":"summary"})),
        (
            20500,
            "session.compaction.ended",
            json!({"id":"summary","summary":"condensed"}),
        ),
        (
            21300,
            "session.text.delta",
            json!({"assistantMessageID":"a","ordinal":1,"delta":"ok"}),
        ),
        (
            22000,
            "session.text.ended",
            json!({"assistantMessageID":"a","ordinal":1,"text":"ok"}),
        ),
        (
            23000,
            "session.text.delta",
            json!({"assistantMessageID":"a","ordinal":1,"delta":"duplicate"}),
        ),
        (
            24000,
            "session.tool.input.delta",
            json!({"id":"call","delta":"late"}),
        ),
        (25000, "session.execution.succeeded", json!({})),
    ] {
        state.set_timing_now(sent + Duration::from_millis(ms));
        data["sessionID"] = json!("sess-1");
        if data["executionID"].is_null() {
            data["executionID"] = json!("current");
        }
        let frame = json!({"type":kind,"data":data});
        let done = v2::handle_v2_frame(
            &server,
            &frame.to_string(),
            "sess-1",
            "m1",
            &session.job,
            &mut state,
            &mut reply,
        )
        .await?;
        assert_eq!(done, kind == "session.execution.succeeded");
        if ms == 1000 {
            assert_eq!(state.timing_usage(100)["outputDurationMs"], 1000);
        }
    }
    assert_eq!(
        state.timing_usage(100),
        json!({"outputTokens":100,"ttftMs":600,"outputDurationMs":2900})
    );
    Ok(())
}

#[tokio::test]
async fn v1_synchronous_snapshot_only_locks_first_output() -> TestResult {
    let session = session("oc1-snapshot")?;
    let mut state = session.running().await?;
    let sent = Instant::now();
    state.set_timing_now(sent);
    state.mark_prompt_dispatched();
    state.set_timing_now(sent + Duration::from_secs(4));
    let response = json!({"parts":[
        {"type":"tool","id":"t","tool":"read","state":{"status":"completed","output":"contents"}}
    ]});
    Reply::default()
        .final_parts(&mut state, &response, "a")
        .await?;
    assert_eq!(
        state.timing_usage(100),
        json!({"outputTokens":100,"ttftMs":4000})
    );
    Ok(())
}

#[tokio::test]
async fn permission_and_form_reply_failures_release_the_native_wait() -> TestResult {
    let session = session("oc-interaction-timing")?;
    let mut state = session.running().await?;
    let server = Server {
        http: Client::builder().no_proxy().build()?,
        // Relative routes fail locally, without contacting an OpenCode server.
        origin: String::new(),
    };
    let sent = Instant::now();
    state.set_timing_now(sent);
    state.mark_prompt_dispatched();
    state.set_timing_now(sent + Duration::from_secs(1));
    state.stream_frame();
    for (ms, version, kind) in [
        (5000, OpenCodeGeneration::V1, "permission.asked"),
        (9000, OpenCodeGeneration::V2, "form.created"),
    ] {
        state.set_timing_now(sent + Duration::from_millis(ms));
        let data = json!({"id":kind,"sessionID":"sess-1"});
        let req = rpc::opencode_request(kind, &data).ok_or("missing request")?;
        let result =
            interaction::respond(&server, &session.job, &mut state, version, kind, req).await;
        assert!(result.is_err());
        state.set_timing_now(sent + Duration::from_millis(ms + 600));
        state.stream_frame();
    }
    assert_eq!(
        state.timing_usage(100),
        json!({"outputTokens":100,"ttftMs":1000,"outputDurationMs":2200})
    );
    Ok(())
}
