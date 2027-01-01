use super::*;
use crate::provider_execution::{
    ProviderExecution,
    tests::{TestResult, dispatch, fixture},
};
use coop_orchestrator::ClaimPlanOptions;

#[test]
fn opening_context_is_never_charged_to_the_turn() {
    let mut progress = Progress::default();
    record(
        &mut progress,
        &json!({
            "usedTokens": 700, "maxTokens": 4096,
            "usage": {"inputTokens": 650, "outputTokens": 50, "cachedTokens": 90}
        }),
        Meter::Opening,
    );
    assert_eq!(
        progress.usage(&Value::Null),
        json!({"usedTokens":700,"maxTokens":4096})
    );
    assert!(!progress.has_turn_usage());
    assert_eq!(progress.turn_usage()["usageStatus"], "unavailable");
    for _ in 0..2 {
        record(
            &mut progress,
            &json!({
                "tokenUsage":{"promptTokens":15,"completionTokens":4,"cache_read_tokens":2,
                    "cache_write_tokens":3,"reasoning_tokens":1}
            }),
            Meter::Turn,
        );
    }
    assert_eq!(progress.usage(&Value::Null)["usedTokens"], 700);
    assert_eq!(
        progress.turn_usage(),
        json!({
            "usageScope":"main_agent","usageStatus":"complete","hasSubagents":false,
            "inputTokens":15,"outputTokens":4,"cachedInputTokens":2,"cacheCreationTokens":3,"reasoningTokens":1
        })
    );
}

#[test]
fn snapshots_replace_their_byte_charge_and_deltas_are_bounded() -> TestResult {
    let mut items = items::Items::default();
    let snapshot = json!({"itemId":"tool","kind":"toolCall"});
    for _ in 0..12 {
        items.account(&snapshot, &Value::Null, LIMIT)?;
    }
    let delta = json!({"method":"item/delta","params":{"delta":"好"}});
    items.account(&snapshot, &delta, LIMIT)?;
    assert!(items.account(&snapshot, &Value::Null, usize::MAX).is_err());
    Ok(())
}

#[tokio::test]
async fn msp_snapshots_commit_independent_final_messages_reasoning_tools_and_usage() -> TestResult {
    let (dir, sink) = fixture()?;
    let program = Program {
        driver: "muse",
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
        [("muse".into(), program)].into(),
    )?;
    let mut commit = dispatch(&sink, "muse", "muse")?;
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
    verify_interrupt_tail(&job)?;
    let mut invalid = job.for_recovery(job.text.clone());
    invalid.one_off_selection =
        Some(json!({"model":"muse","options":[{"id":"thinking","value":true}]}));
    assert!(
        request(&invalid, None).is_err_and(|e| e.to_string().contains("unsupported muse option"))
    );
    for accepted in [true, false] {
        let effect = format!("message:preset-budget-steer:{accepted}");
        assert!(job.steering.budget_hint(effect.clone(), "finish".into()));
        let hint = job.steering.take_hint().ok_or("missing hint")?;
        let mut steering = Steering {
            pending: Some((4, hint.effect_id)),
        };
        steering.settle(&job, accepted)?;
        steering.settle(&job, false)?;
        assert_eq!(job.steering.take_budget_receipt(), Some((effect, accepted)));
        assert!(job.steering.take_budget_receipt().is_none());
    }
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &ctx, &job);
    let start = std::time::Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    state.set_timing_now(start);
    running(&job, &mut state, "session".into()).await?;
    let mut stream = items::Items::default();
    state.set_timing_now(at(5000));
    state.mark_prompt_dispatched();
    state.set_timing_now(at(5400));
    for item in [
        json!({"kind":"agentMessage","itemId":"a","status":"inProgress","text":"start"}),
        json!({"kind":"agentMessage","itemId":"a","status":"completed","text":"final"}),
        json!({"kind":"reasoning","itemId":"r","status":"inProgress","summary":["first"]}),
        json!({"kind":"reasoning","itemId":"r","status":"completed","summary":["first","second"]}),
    ] {
        stream.update(&mut state, &item, false).await?;
    }
    assert_eq!(
        state.timing_usage(50),
        json!({"outputTokens":50,"ttftMs":400})
    );
    for (ms, item) in [6200, 7200, 8200, 14200].into_iter().zip([
        json!({"kind":"commandExecution","itemId":"cmd","status":"inProgress","command":"echo hi"}),
        json!({"kind":"toolCall","itemId":"call","status":"inProgress","tool":"lookup","input":{"id":7}}),
        json!({"kind":"toolCall","itemId":"call","status":"completed","output":"found"}),
        json!({"kind":"commandExecution","itemId":"cmd","status":"failed","visibleOutput":"error","exitCode":1}),
    ]) {
        state.set_timing_now(at(ms));
        stream.update(&mut state, &item, false).await?;
    }
    let mut message =
        json!({"kind":"agentMessage","itemId":"b","status":"inProgress","text":"done"});
    state.set_timing_now(at(15000));
    stream.update(&mut state, &message, true).await?;
    state.set_timing_now(at(20000));
    // A visibleOutput delta leaves the message's text unchanged.
    message["visibleOutput"] = json!("log");
    stream.update(&mut state, &message, true).await?;
    message["status"] = json!("completed");
    stream.update(&mut state, &message, false).await?;
    assert_eq!(state.timing_usage(50)["outputDurationMs"], 1200 + 800);
    todo(&mut state, &json!({"items":[{"text":"test","status":"inProgress"},{"text":"omit","status":"skipped"}]})).await?;
    usage(
        &mut state,
        &json!({"usedTokens":64,"windowTokens":8000,"usage":{"cacheReadTokens":12}}),
        Meter::Context,
    )
    .await?;
    let (rows, usage) = sink.kernel().read(|db| {
        let mut stmt = db.prepare(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
            WHERE thread_id='muse' AND type<>'user_message' ORDER BY ordinal",
        )?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let usage: String = db.query_row(
            "SELECT json_extract(payload_json,'$.contextUsage')
            FROM orchestration_v2_projection_provider_threads WHERE thread_id='muse'",
            [],
            |r| r.get(0),
        )?;
        Ok((rows, usage))
    })?;
    let items: Vec<Value> = rows
        .iter()
        .map(|s| serde_json::from_str(s))
        .collect::<serde_json::Result<_>>()?;
    assert_eq!(items.len(), 6);
    assert_eq!(items[0]["text"], "final");
    assert_eq!(items[0]["streaming"], false);
    assert_eq!(items[1]["text"], "first\nsecond");
    assert_eq!(items[2]["type"], "command_execution");
    assert_eq!(items[2]["input"], "echo hi");
    assert_eq!(items[2]["output"], "error");
    assert_eq!(items[2]["status"], "failed");
    assert_eq!(items[3]["toolName"], "lookup");
    assert_eq!(items[3]["output"], "found");
    assert_eq!(items[4]["text"], "done");
    assert_eq!(items[4]["streaming"], false);
    let anchor = items[5]["updatedAt"]
        .as_str()
        .ok_or("missing plan update")?;
    assert_eq!(
        items[5]["steps"],
        json!([{"id":"step-0","text":"test","status":"running","durationAnchorAt":anchor}])
    );
    let tokens: Value = serde_json::from_str(&usage)?;
    assert_eq!(tokens["usedTokens"], 64);
    assert_eq!(tokens["maxTokens"], 8000);
    assert_eq!(tokens["cachedInputTokens"], 12);
    Ok(())
}

fn verify_interrupt_tail(job: &Job) -> TestResult {
    let mut machine = MuseSessionMachine::new();
    let request = request(job, None)?;
    assert!(!request.options.contains_key("runOrdinal"));
    assert!(!request.options.contains_key("resume"));
    let init = machine.initialize(request.read_only)?;
    machine.handle_frame(
        0,
        &json!({"id":init.frame["id"],"result":{
            "schema":{"version":1,"fingerprint":"future"},"grantedCapabilities":[]
        }}),
    )?;
    let open = machine.start_session("owned", "open", &request)?;
    machine.handle_frame(
        0,
        &json!({"id":open.frame["id"],"result":{"session":{"sessionId":"owned"}}}),
    )?;
    let turn = machine.start_turn(&request)?;
    machine.handle_frame(
        0,
        &json!({"id":turn.frame["id"],"result":{"turnId":request.turn_id.as_str()}}),
    )?;
    let abort = machine.interrupt("cancel")?;
    assert_eq!(abort.frame["params"]["turnId"], request.turn_id.as_str());
    let mut progress = Progress::default();
    let changed = json!({"method":"usage/changed","params":{"sessionId":"owned","inputTokens":30,"outputTokens":1}});
    assert!(cancellation_frame(&mut machine, &mut progress, &changed)?.is_empty());
    assert_eq!(progress.turn_usage()["inputTokens"], 30);
    for foreign in [
        json!({"method":"usage/changed","params":{"sessionId":"foreign","inputTokens":500}}),
        json!({"method":"usage/changed","params":{"sessionId":"owned","turnId":"stale","inputTokens":500}}),
        json!({"method":"usage/changed","params":{"sessionId":"owned","isReplay":true,"inputTokens":500}}),
        json!({"method":"usage/changed","params":{"sessionId":"owned","subagentOrigin":{"subagentId":"child"},"inputTokens":500}}),
    ] {
        assert!(cancellation_frame(&mut machine, &mut progress, &foreign)?.is_empty());
        assert_eq!(progress.turn_usage()["inputTokens"], 30);
    }
    for frame in [
        json!({"method":"session/contextUsage","params":{"sessionId":"owned","usedTokens":78,"windowTokens":1024}}),
        json!({"method":"session/tokenUsage","params":{"sessionId":"owned","usage":{"inputTokens":130,"outputTokens":5,"cacheReadTokens":31,"totalTokens":135}}}),
        json!({"method":"session/contextUsage","params":{"sessionId":"other","usedTokens":999,"windowTokens":123}}),
        json!({"method":"turn/completed","params":{"sessionId":"owned","turnId":request.turn_id.as_str(),"terminal":"cancelled"}}),
    ] {
        assert!(cancellation_frame(&mut machine, &mut progress, &frame)?.is_empty());
    }
    assert!(machine.active_turn().is_none());
    assert_eq!(
        progress.usage(&Value::Null),
        json!({
            "usedTokens":78,"maxTokens":1024,"inputTokens":130,"outputTokens":5,"cachedInputTokens":31
        })
    );
    Ok(())
}
