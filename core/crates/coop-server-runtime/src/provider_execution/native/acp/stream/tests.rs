use super::*;
use crate::provider_execution::tests::{Fixture, TestResult};

pub(super) fn stream_job(
    driver: &'static str,
) -> TestResult<(
    Fixture,
    crate::EventSink,
    EffectExecutionContext,
    std::sync::Arc<Job>,
)> {
    use crate::provider_execution::{
        ProviderExecution,
        tests::{dispatch_with_options, review_fixture},
    };
    use coop_orchestrator::ClaimPlanOptions;
    let (dir, sink) = review_fixture()?;
    let program = Program {
        driver,
        path: std::env::current_exe()?,
        args: Vec::new(),
        auth_method: None,
        environment: Vec::new(),
    };
    let service = ProviderExecution::configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        [(program.driver.to_owned(), program)].into(),
    )?;
    let prompt =
        dispatch_with_options(&sink, "acp-events", driver, "approval-required", json!([]))?;
    service.submit(&prompt, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_900_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    let effect = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    Ok((dir, sink, effect, job))
}

#[tokio::test]
async fn compaction_replay_and_terminal_failure_keep_their_own_metadata() -> TestResult {
    let driver = "grok";
    let (_dir, sink, effect, job) = stream_job(driver)?;
    let mut state = Turn::new(&sink, &effect, &job);
    running(&job, &mut state, "session".into()).await?;
    let mut ctx = Prompt {
        state: &mut state,
        job: &job,
        driver,
        generation: acp::AcpProtocolGeneration::V2,
        prompt_steer: false,
    };
    let mut stream = Stream::default();
    stream
        .handle(
            &mut ctx,
            &json!({"sessionUpdate":"usage_update","used":700,"inputTokens":20,"outputTokens":4}),
        )
        .await?;
    let completed = json!({"sessionUpdate":"compaction_update","status":"completed",
        "compactionId":"c1","tokensAfter":48,"usage":{"inputTokens":650,"outputTokens":42}});
    stream.handle(&mut ctx, &completed).await?;
    stream.handle(&mut ctx, &completed).await?;
    let usage = ctx.state.compaction.turn_usage();
    assert_eq!(usage["inputTokens"], 20);
    assert_eq!(usage["outputTokens"], 4);
    assert_eq!(usage["compactionUsage"], completed["usage"]);
    assert_eq!(ctx.state.compaction.used, Some(48));
    let failed = json!({"sessionUpdate":"state_update","state":"idle","stopReason":"failed",
        "error":{"message":"Quota exceeded","statusCode":429,"retryable":true}});
    assert!(stream.handle(&mut ctx, &failed).await.is_err());
    let error = ctx.state.failure.as_ref().ok_or("missing ACP failure")?;
    assert_eq!(
        error.class,
        coop_provider_core::ProviderFailureClass::UsageLimit
    );
    assert_eq!(error.retryable, Some(true));
    assert_eq!(error.message, "Quota exceeded");
    Ok(())
}

#[test]
fn interleaved_thoughts_keep_native_message_ids_separate() {
    let mut slots = std::collections::HashMap::new();
    for (id, part) in [("a", "first"), ("b", "other"), ("a", "second")] {
        let frame = json!({"messageId": id});
        slots
            .entry(thought_key(&frame).to_owned())
            .or_insert_with(String::new)
            .push_str(part);
    }
    assert_eq!(slots.len(), 2);
    assert_eq!(slots["a"], "firstsecond");
    assert_eq!(slots["b"], "other");
    assert_eq!(thought_key(&json!({})), "acp:thought");
}

#[test]
fn content_snapshots_preserve_structured_outputs_and_accept_text_chunks() {
    let content = json!([{"type":"content","content":{"type":"text","text":"a"}},
        {"type":"content","content":{"type":"text","text":"b"}}]);
    assert_eq!(
        tool_output(&json!({"content":content}), false),
        Some(json!("ab"))
    );
    let structured = json!({"files":["a.rs"]});
    assert_eq!(
        tool_output(&json!({"content":content,"rawOutput":structured}), false),
        Some(structured)
    );
    assert!(tool_output(&json!({"content":[]}), false).is_none());
}

#[test]
fn sparse_tool_updates_retain_name_title_kind_locations_and_raw_input() {
    let mut item = json!({});
    let locations = json!([{"path":"skills/search/SKILL.md","line":4}]);
    tool_spec(
        &json!({
            "sessionUpdate":"tool_call","toolName":"view_file","kind":"read",
            "title":"Read a document","locations":locations
        }),
        false,
    )
    .merge(&mut item);
    tool_spec(
        &json!({
            "sessionUpdate":"tool_call_update","rawInput":{"offset":4},"title":"Reading"
        }),
        false,
    )
    .merge(&mut item);
    tool_spec(
        &json!({
            "sessionUpdate":"tool_call_update","status":"completed","kind":"other",
            "rawInput":{},"locations":[],"rawOutput":"done"
        }),
        false,
    )
    .merge(&mut item);
    assert_eq!(
        item,
        json!({
            "type":"dynamic_tool","status":"completed","toolName":"view_file","kind":"read",
            "title":"Reading","input":{"offset":4,"locations":locations},"output":"done"
        })
    );
}

#[test]
fn read_kind_precedes_display_title_and_locations_keep_scalar_input() {
    let mut item = json!({});
    tool_spec(
        &json!({
            "sessionUpdate":"tool_call","kind":"read","title":"Reading tools","rawInput":"source"
        }),
        false,
    )
    .merge(&mut item);
    tool_spec(
        &json!({
            "sessionUpdate":"tool_call_update","locations":[{"path":"skills/tools/SKILL.md"}]
        }),
        false,
    )
    .merge(&mut item);
    assert_eq!(item["toolName"], "read");
    assert_eq!(
        item["input"],
        json!({"rawInput":"source","locations":[{"path":"skills/tools/SKILL.md"}]})
    );
}

#[test]
fn sparse_updates_do_not_supply_placeholder_names_or_inputs() -> Result {
    let patch = tool_spec(
        &json!({"sessionUpdate":"tool_call_update","kind":"other",
        "status":"completed","rawOutput":"OK"}),
        false,
    );
    assert!(patch.status == ToolStatus::Completed);
    let ToolKind::Dynamic {
        name,
        input,
        output,
    } = patch.kind
    else {
        return Err("unexpected tool type".into());
    };
    assert_eq!((name, input, output), (None, None, Some(json!("OK"))));
    assert_eq!(
        text(&json!({"type":"content","content":{"type":"text","text":"delta"}})),
        Some("delta")
    );
    assert_eq!(
        text(&json!({"type":"diff","patch":{"text":"patch"}})),
        Some("patch")
    );
    Ok(())
}

#[test]
fn failed_tool_diagnostics_are_bounded_and_never_replace_body_text() {
    for (status, field) in [
        ("failed", json!({"error":"problem"})),
        (
            "error",
            json!({"error":{"message":"problem","detail":"hidden"}}),
        ),
        (
            "cancelled",
            json!({"error":{"message":" ","detail":"problem"}}),
        ),
        ("canceled", json!({"errorMessage":"problem"})),
        ("interrupted", json!({"message":"problem"})),
        ("failed", json!({"statusMessage":"problem"})),
    ] {
        let mut frame = field;
        frame["status"] = json!(status);
        frame["rawOutput"] = json!({});
        frame["content"] = json!([{"type":"text","text":" "}]);
        assert_eq!(tool_output(&frame, false), Some(json!("problem")));
        assert_eq!(tool_output(&frame, true), None);
        frame["rawOutput"] = json!("body");
        assert_eq!(tool_output(&frame, false), Some(json!("body")));
    }
    let long = "错".repeat(MAX_TOOL_ERROR_BYTES);
    let frame = json!({"status":"failed","error":{"detail":long}});
    assert_eq!(
        tool_output(&frame, false),
        Some(json!(
            &long[..long.floor_char_boundary(MAX_TOOL_ERROR_BYTES)]
        ))
    );
    for status in ["completed", "running", "pending"] {
        assert_eq!(
            tool_output(&json!({"status":status,"message":"ignored"}), false),
            None
        );
    }
}

#[tokio::test]
async fn tool_diagnostics_do_not_satisfy_empty_turn_guard_or_double_count() -> TestResult {
    let (_dir, sink, effect, job) = stream_job("kiro")?;
    let mut state = Turn::new(&sink, &effect, &job);
    running(&job, &mut state, "session".into()).await?;
    let mut stream = Stream::default();
    for (id, status) in [
        ("a", "error"),
        ("a", "failed"),
        ("b", "cancelled"),
        ("c", "completed"),
    ] {
        stream
            .tool(
                &mut state,
                &json!({"sessionUpdate":"tool_call_update","toolCallId":id,
            "status":status,"error":{"message":"private diagnostic"}}),
            )
            .await?;
    }
    state.record_policy_denial(42);
    assert_eq!(
        state.terminal_result(Ok(())),
        Err(ProviderExecError::failed(
            "Provider returned no assistant output or proposed plan (succeeded=1, failed=1, cancelled=1, policy_denied=1, unfinished_todo=false, delegated=false)"
        ))
    );
    state.messages.push(("m".into(), "Access denied".into()));
    state.terminal_result(Ok(()))?;
    Ok(())
}
