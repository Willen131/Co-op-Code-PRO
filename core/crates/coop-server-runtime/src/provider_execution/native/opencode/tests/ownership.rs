use super::*;

#[tokio::test]
async fn resumed_stream_ignores_previous_input_and_binds_the_first_owned_delta() -> TestResult {
    let session = session("oc-resume-owner")?;
    let mut state = session.running().await?;
    let server = Server {
        http: Client::builder().no_proxy().build()?,
        origin: String::new(),
    };
    let mut reply = Reply::default();
    let sent = std::time::Instant::now();
    state.set_timing_now(sent);
    state.mark_prompt_dispatched();
    let stale = [
        json!({"type":"session.execution.started","data":{"inputID":"old","executionID":"a"}}),
        json!({"type":"session.text.delta","data":{"executionID":"a","assistantMessageID":"old","ordinal":0,"delta":"old"}}),
        json!({"type":"session.execution.succeeded","data":{"executionID":"a","tokens":{"input":600,"output":90}}}),
        json!({"type":"session.execution.started","isReplay":true,"data":{"executionID":"b"}}),
        json!({"type":"session.step.ended","data":{"executionID":"b","tokens":{"input":400,"output":10}}}),
        json!({"type":"session.execution.started","data":{"_meta":{"replay":true}}}),
        json!({"type":"session.execution.succeeded","data":{"inputID":"old","tokens":{"input":400,"output":10}}}),
        json!({"type":"session.text.delta","data":{"executionID":"orphan","assistantMessageID":"other","ordinal":0,"delta":"old"}}),
        json!({"type":"session.execution.succeeded","data":{"executionID":"orphan"}}),
    ];
    for mut event in stale {
        event["data"]["sessionID"] = json!("sess-1");
        assert!(
            !v2::handle_v2_frame(
                &server,
                &event.to_string(),
                "sess-1",
                "new",
                &session.job,
                &mut state,
                &mut reply
            )
            .await?
        );
        assert!(!reply.has_started());
    }
    assert!(state.messages.is_empty());
    assert!(state.compaction.used.is_none());
    assert_eq!(state.timing_usage(100), json!({"outputTokens":100}));

    for (ms, mut event) in [
        (
            100,
            json!({"type":"session.execution.started","data":{"executionID":"tentative"}}),
        ),
        (
            800,
            json!({"type":"session.text.delta","data":{"inputID":"new","executionID":"current","assistantMessageID":"m","ordinal":0,"delta":"live"}}),
        ),
        (
            900,
            json!({"type":"session.execution.succeeded","data":{"executionID":"tentative","tokens":{"input":600,"output":90}}}),
        ),
        (
            1000,
            json!({"type":"session.execution.succeeded","data":{"executionID":"foreign","tokens":{"input":500,"output":90}}}),
        ),
        (
            1100,
            json!({"type":"session.execution.failed","data":{"executionID":"current","isReplay":true}}),
        ),
        (
            1200,
            json!({"type":"session.execution.succeeded","inputID":"old","data":{"executionID":"current"}}),
        ),
        (
            1300,
            json!({"type":"session.execution.succeeded","data":{"executionID":"current","tokens":{"input":20,"output":4}}}),
        ),
    ] {
        state.set_timing_now(sent + Duration::from_millis(ms));
        event["data"]["sessionID"] = json!("sess-1");
        let done = v2::handle_v2_frame(
            &server,
            &event.to_string(),
            "sess-1",
            "new",
            &session.job,
            &mut state,
            &mut reply,
        )
        .await?;
        assert_eq!(done, ms == 1300);
    }
    assert_eq!(state.messages, [("m:0".to_owned(), "live".to_owned())]);
    assert_eq!(state.compaction.used, Some(24));
    assert_eq!(state.timing_usage(100)["ttftMs"], 800);
    Ok(())
}

#[test]
fn cancellation_drain_rejects_old_input_and_replayed_usage_before_and_after_binding() {
    let mut reply = Reply::default();
    let mut progress = crate::provider_execution::compaction::Progress::default();
    for mut event in [
        json!({"type":"session.execution.started","data":{"inputID":"old","executionID":"a"}}),
        json!({"type":"session.execution.interrupted","data":{"executionID":"a"}}),
        json!({"type":"session.step.ended","data":{"executionID":"b","step":{"inputID":"new","id":"new-step","tokens":{"input":20,"output":5}}}}),
        json!({"type":"session.step.ended","data":{"executionID":"a","tokens":{"input":900,"output":800}}}),
        json!({"type":"session.execution.failed","isReplay":true,"data":{"executionID":"b","tokens":{"input":900,"output":800}}}),
        json!({"type":"session.execution.succeeded","data":{"executionID":"other"}}),
        json!({"type":"session.execution.interrupted","data":{"inputID":"old"}}),
    ] {
        event["data"]["sessionID"] = json!("s");
        assert!(!reply.drain_event("s", "new", true, &event, &mut progress));
    }
    assert_eq!(progress.used, Some(25));
    let terminal =
        json!({"type":"session.execution.interrupted","data":{"sessionID":"s","executionID":"b"}});
    assert!(reply.drain_event("s", "new", true, &terminal, &mut progress));
}

#[test]
fn only_unconfirmed_starts_can_be_superseded_on_resume() {
    let mut reply = Reply::default();
    let start = |id: &str| json!({"type":"session.execution.started","data":{"sessionID":"s","executionID":id}});
    assert!(reply.accept_v2_event("s", "new", true, &start("old")));
    assert!(reply.accept_v2_event("s", "new", true, &start("current")));
    assert!(!reply.accept_v2_event("s", "new", true, &start("old")));
    let step =
        json!({"type":"session.step.started","data":{"sessionID":"s","executionID":"current"}});
    assert!(reply.accept_v2_event("s", "new", true, &step));
    assert!(!reply.accept_v2_event("s", "new", true, &start("other")));
}

#[test]
fn resumed_idless_start_keeps_legacy_output_and_excludes_the_superseded_id() {
    let mut reply = Reply::default();
    let old =
        json!({"type":"session.execution.started","data":{"sessionID":"s","executionID":"old"}});
    let new = json!({"type":"session.execution.started","data":{"sessionID":"s","inputID":"new"}});
    let late =
        json!({"type":"session.execution.succeeded","data":{"sessionID":"s","executionID":"old"}});
    let done = json!({"type":"session.execution.succeeded","data":{"sessionID":"s"}});
    assert!(reply.accept_v2_event("s", "new", true, &old));
    assert!(reply.accept_v2_event("s", "new", true, &new));
    assert!(!reply.accept_v2_event("s", "new", true, &late));
    assert!(reply.accept_v2_event("s", "new", true, &done));
}
