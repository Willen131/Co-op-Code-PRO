use super::meter::{context_window, usage};
use super::*;
use crate::provider_execution::{
    ProviderExecution,
    tests::{TestResult, dispatch, fixture},
};
use coop_orchestrator::ClaimPlanOptions;

#[test]
fn system_append_keeps_read_only_and_configured_prompt_flags() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), std::path::PathBuf::new())?;
    service.submit(&dispatch(&sink, "system", "codex")?, &dir.0)?;
    let mut job = service
        .jobs
        .lock()
        .values()
        .next()
        .ok_or("missing job")?
        .for_recovery("/skill:audit test".into());
    job.driver = "pi".into();
    job.access.read_only = true;
    job.run["modelSelection"]["options"] = json!([]);
    let router = std::sync::Arc::new(coop_mcp::McpServerRouter::new(
        coop_mcp::McpSessionRegistry::new("test", "http://127.0.0.1/mcp"),
    ));
    job.router = std::sync::Arc::downgrade(&router);
    let mut program = Program {
        driver: "pi",
        path: std::env::current_exe()?,
        args: vec!["--tools".into(), "bash".into(), "--extension=bad".into()],
        auth_method: None,
        environment: vec![],
    };
    let args = arguments(&program, &job)?;
    assert!(args.iter().any(|arg| arg == "--no-tools"));
    assert!(args.iter().any(|arg| arg == "--no-extensions"));
    assert!(
        !args
            .iter()
            .any(|arg| matches!(arg.as_str(), "bash" | "--extension=bad" | "--tools"))
    );
    assert!(
        args.windows(2)
            .any(|p| p[0] == "--append-system-prompt" && p[1].contains("read-only"))
    );
    assert_eq!(
        rpc::build_pi_prompt_fields(&job.text, &[])["message"],
        "/skill:audit test"
    );
    program.args.push("--append-system-prompt=local.md".into());
    let configured = arguments(&program, &job)?;
    assert_eq!(
        configured
            .iter()
            .filter(|arg| arg.starts_with("--append-system-prompt"))
            .count(),
        1
    );
    assert!(configured.contains(&"--append-system-prompt=local.md".to_owned()));
    Ok(())
}

#[test]
fn pi_ui_keeps_choice_values_prefill_and_distinguishes_decline() -> TestResult {
    let raw = ui_question(
        &json!({"method":"select","title":"Pick","options":[" A ",{"label":"B","value":"id-b"}]}),
    )
    .ok_or("missing prompt")?;
    assert_eq!(raw[0]["options"][0]["value"], " A ");
    assert_eq!(raw[0]["options"][1]["value"], "id-b");
    assert_eq!(raw[0]["allowCustomAnswer"], false);
    let edit = ui_question(&json!({"method":"editor","title":"Edit","prefill":"old"}))
        .ok_or("missing editor")?;
    assert_eq!(edit[0]["initialAnswer"], "old");
    for method in ["editor", "input"] {
        let q = ui_question(&json!({"method":method,"title":"Write","prefill":"draft"}))
            .ok_or("missing text question")?;
        let fields = questions::normalize_questions(&q)?;
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0]["allowCustomAnswer"], true);
        assert_eq!(fields[0]["options"], json!([]));
        assert_eq!(fields[0]["initialAnswer"], "draft");
        assert_eq!(fields[0]["required"], false);
    }
    assert!(ui_question(&json!({"method":"input","title":"Key","secret":true})).is_none());
    assert!(ui_question(&json!({"method":"select","title":"Empty","options":[]})).is_none());
    assert_eq!(confirmation(Some("accept")), PiUiReply::Confirm(true));
    assert_eq!(confirmation(Some("decline")), PiUiReply::Confirm(false));
    assert_eq!(confirmation(Some("cancel")), PiUiReply::Cancelled);
    Ok(())
}

#[test]
fn counts_context_not_just_uncached_prompt_tokens() {
    let (total, detail) = usage(&json!({"input":18,"cacheRead":20,"cacheWrite":2,"output":10}));
    assert_eq!(total, Some(50));
    assert_eq!(detail.input_tokens, Some(40));
    assert_eq!(detail.cached_input_tokens, Some(20));
    assert_eq!(detail.output_tokens, Some(10));
    assert_eq!(usage(&json!({"totalTokens":200,"input":12})).0, Some(200));
    assert_eq!(
        usage(&json!({"input":u64::MAX,"cacheRead":3})).0,
        Some(u64::MAX)
    );
    assert_eq!(usage(&json!({})).0, None);
    assert_eq!(
        context_window(&json!({"model":{"contextWindow":32000}})),
        Some(32000)
    );
}

#[test]
fn opening_and_settled_snapshots_do_not_inflate_per_message_totals() {
    let mut meter = Meter::default();
    let mut progress = Progress::default();
    meter.capture(
        &mut progress,
        &json!({"usage":{"input":400,"output":50},"model":{"limits":{"context":4096}}}),
        Reading::Opening,
    );
    assert_eq!(progress.used, Some(450));
    assert_eq!(progress.limit, Some(4096));
    assert!(!progress.has_turn_usage());
    meter.begin(&mut progress);
    meter.capture(
        &mut progress,
        &json!({"usage":{"input":20,"cacheRead":4,"cacheWrite":2,"output":1}}),
        Reading::Message,
    );
    for _ in 0..2 {
        meter.capture(
            &mut progress,
            &json!({"usage":{"output":6}}),
            Reading::Message,
        );
    }
    assert_eq!(progress.used, Some(32));
    assert_eq!(progress.turn_usage()["inputTokens"], 26);
    assert_eq!(progress.turn_usage()["outputTokens"], 6);
    meter.begin(&mut progress);
    let last = json!({"usage":{"input":30,"output":5,"contextWindowTokens":8192}});
    meter.capture(&mut progress, &last, Reading::Message);
    meter.capture(&mut progress, &last, Reading::Settled);
    assert_eq!(progress.used, Some(35));
    assert_eq!(progress.limit, Some(8192));
    assert_eq!(progress.breakdown().input_tokens, Some(30));
    assert_eq!(progress.breakdown().cached_input_tokens, None);
    let usage = progress.turn_usage();
    assert_eq!(usage["inputTokens"], 56);
    assert_eq!(usage["outputTokens"], 11);
    assert_eq!(usage["cachedInputTokens"], 4);
    assert_eq!(usage["cacheCreationTokens"], 2);
}

#[test]
fn settled_only_usage_is_available_after_cancellation() {
    let mut meter = Meter::default();
    let mut progress = Progress::default();
    let data = json!({"contextUsage":{"used_tokens":30,"maxTokens":16384},
        "usage":{"input":85,"output":11}});
    meter.capture(&mut progress, &data, Reading::Settled);
    assert_eq!(progress.used, Some(30));
    assert_eq!(progress.limit, Some(16384));
    assert_eq!(progress.turn_usage()["inputTokens"], 85);
    assert_eq!(progress.turn_usage()["outputTokens"], 11);
    assert_eq!(context_window(&json!({"model":{"maxTokens":55}})), None);
}

#[tokio::test]
async fn content_indexes_restart_and_parallel_tool_results_keep_their_ids() -> TestResult {
    let (dir, sink) = fixture()?;
    let program = Program {
        driver: "pi",
        path: std::env::current_exe()?,
        args: vec![],
        auth_method: None,
        environment: vec![],
    };
    let service = ProviderExecution::configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        [("pi".into(), program)].into(),
    )?;
    let mut commit = dispatch(&sink, "pi", "pi")?;
    for row in &mut commit.events {
        if row.event.event_type == "run.created" {
            row.event.payload["modelSelection"]["options"] = json!([]);
        }
    }
    service.submit(&commit, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    for (id, accepted) in [("coop-3", true), ("coop-4", false)] {
        let effect = format!("message:preset-budget-steer:{id}");
        assert!(job.steering.budget_hint(effect.clone(), "finish".into()));
        let hint = job.steering.take_hint().ok_or("missing hint")?;
        let mut pending = Some((id.to_owned(), hint.effect_id));
        settle_steer(&job, &mut pending, id, accepted)?;
        assert_eq!(job.steering.take_budget_receipt(), Some((effect, accepted)));
        assert!(settle_steer(&job, &mut pending, id, accepted).is_err());
        assert!(job.steering.take_budget_receipt().is_none());
    }
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &ctx, &job);
    for method in ["confirm", "select", "input", "editor"] {
        let frame = json!({"method":method,"title":"Before startup"});
        assert_eq!(
            ui_reply(&job, &mut state, &frame).await?,
            Some(PiUiReply::Cancelled)
        );
    }
    assert_eq!(
        ui_reply(&job, &mut state, &json!({"method":"notify"})).await?,
        None
    );
    assert!(state.pending_approval.is_none());
    running(&job, &mut state, "session".into()).await?;
    Meter::default()
        .publish(
            &mut state,
            &json!({"contextUsage":{"tokens":73,"contextWindow":2048}}),
            Reading::Opening,
        )
        .await?;
    let usage: String = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT json_extract(payload_json,'$.contextUsage')
           FROM orchestration_v2_projection_provider_threads WHERE thread_id='pi'",
            [],
            |r| r.get(0),
        )?)
    })?;
    let usage: Value = serde_json::from_str(&usage)?;
    assert_eq!(usage["usedTokens"], 73);
    assert_eq!(usage["maxTokens"], 2048);
    assert!(state.timing_usage(50)["ttftMs"].is_null());
    let start = std::time::Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    state.set_timing_now(start);
    state.mark_prompt_dispatched();
    let mut stream = stream::Stream::default();
    for (ms, part) in [(300, "one"), (500, " two")] {
        state.set_timing_now(at(ms));
        stream
            .update(&mut state, &json!({"type":"thinking_delta","delta":part}))
            .await?;
    }
    state.set_timing_now(at(600));
    stream
        .update(
            &mut state,
            &json!({"type":"thinking_end","content":"one two"}),
        )
        .await?;
    assert_eq!(
        state.timing_usage(50),
        json!({"outputTokens":50,"ttftMs":300,"outputDurationMs":500})
    );
    state.set_timing_now(at(700));
    stream
        .update(
            &mut state,
            &json!({"type":"text_delta","contentIndex":1,"delta":"first"}),
        )
        .await?;
    let call = json!({"type":"toolCall","id":"a","name":"read","arguments":{"path":"a"}});
    state.set_timing_now(at(800));
    stream
        .update(
            &mut state,
            &json!({"type":"toolcall_start","contentIndex":2,
        "partial":{"content":[null,null,call]}}),
        )
        .await?;
    state.set_timing_now(at(900));
    stream
        .update(
            &mut state,
            &json!({"type":"toolcall_delta","contentIndex":2,"delta":"{"}),
        )
        .await?;
    state.set_timing_now(at(1000));
    stream
        .update(
            &mut state,
            &json!({"type":"toolcall_end","contentIndex":2,"toolCall":call}),
        )
        .await?;
    state.set_timing_now(at(1100));
    stream
        .finish(&mut state, &json!({"content":[null,null,call]}))
        .await?;
    assert_eq!(state.timing_usage(50)["outputDurationMs"], 900);
    for (ms, key) in [(1200, "a"), (1600, "b")] {
        state.set_timing_now(at(ms));
        tool(
            &mut state,
            &json!({"type":"tool_execution_start","toolCallId":key,
            "toolName":"read","args":{"path":key}}),
        )
        .await?;
    }
    for (ms, key) in [(2200, "b"), (8200, "a"), (10000, "b")] {
        state.set_timing_now(at(ms));
        tool(
            &mut state,
            &json!({"type":"tool_execution_end","toolCallId":key,
            "isError":key=="b","result":{"file":key}}),
        )
        .await?;
    }
    // A completed call's replayed arguments cannot extend generation.
    stream.update(&mut state, &json!({
        "type":"toolcall_delta","contentIndex":2,"partial":{"content":[null,null,call]},"delta":"}"
    })).await?;
    assert_eq!(state.timing_usage(50)["outputDurationMs"], 1200);
    todo(
        &mut state,
        &json!({"steps":[{"text":"inspect","status":"in_progress"}]}),
    )
    .await?;
    todo(
        &mut state,
        &json!({"steps":[{"text":"inspect","status":"completed"}]}),
    )
    .await?;
    state.set_timing_now(at(10500));
    stream
        .update(
            &mut state,
            &json!({"type":"text_delta","contentIndex":1,"delta":"second"}),
        )
        .await?;
    stream.finish(&mut state, &json!({})).await?;
    // The duplicate result does not reset the clock after the last tool exited.
    assert_eq!(state.timing_usage(50)["outputDurationMs"], 1200 + 2300);
    assert!(
        tool(&mut state, &json!({"type":"tool_execution_end"}))
            .await
            .is_err()
    );
    let rows = sink.kernel().read(|db| {
        let mut stmt = db.prepare(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
            WHERE thread_id='pi' AND type<>'user_message' ORDER BY ordinal",
        )?;
        Ok(stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let items: Vec<Value> = rows
        .iter()
        .map(|s| serde_json::from_str(s))
        .collect::<serde_json::Result<_>>()?;
    assert_eq!(items.len(), 6);
    assert_eq!(items[0]["text"], "one two");
    assert_eq!(items[0]["streaming"], false);
    assert_eq!(items[1]["text"], "first");
    assert_eq!(items[1]["streaming"], false);
    assert_eq!(items[2]["output"]["file"], "a");
    assert_eq!(items[2]["input"]["path"], "a");
    assert_eq!(items[3]["output"]["file"], "b");
    assert_eq!(items[3]["status"], "failed");
    assert_eq!(items[4]["type"], "todo_list");
    assert_eq!(items[4]["steps"][0]["status"], "completed");
    assert_eq!(items[5]["text"], "second");
    assert_eq!(items[5]["streaming"], false);
    Ok(())
}
