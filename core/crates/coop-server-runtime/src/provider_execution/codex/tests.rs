use super::{JsonRpcRouter, Turn, interrupt, session};
use crate::provider_execution::{
    EffectExecutionContext, ProviderExecution,
    tests::{TestResult, dispatch, fixture},
};
use coop_orchestrator::ClaimPlanOptions;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};

#[tokio::test]
async fn rejected_turn_start_preserves_structured_limit_reset() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "limit", "codex")?;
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
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &ctx, &job);
    let frames = br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"id":3,"error":{"code":-32000,"message":"try later","data":{"statusCode":429,"resetsAt":"2099-01-01T00:00:00Z"}}}
"#;
    let result = session(
        &JsonRpcRouter::default(),
        &job,
        &mut state,
        &mut Vec::new(),
        &frames[..],
    )
    .await;
    assert!(matches!(result, Err(super::ProviderExecError::Failed(_))));
    let failure = state.failure.ok_or("missing structured rejection")?;
    assert_eq!(
        failure.class,
        coop_provider_core::ProviderFailureClass::UsageLimit
    );
    assert_eq!(failure.reset_at.as_deref(), Some("2099-01-01T00:00:00Z"));
    Ok(())
}

#[tokio::test]
async fn codex_dispatch_and_correlated_generation_exclude_tool_and_retry_waits() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "timing", "codex")?;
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
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &ctx, &job);
    let at = std::time::Instant::now();
    state.set_timing_now(at);
    let frames = br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"id":3,"result":{"turn":{"id":"a"}}}
"#;
    let rpc = JsonRpcRouter::default();
    let mut updates = super::updates::Updates::default();
    let mut reader = tokio::io::BufReader::new(&frames[..]);
    let mut sent = Vec::new();
    let mut early = Vec::new();
    super::handshake(
        &rpc,
        &job,
        &mut state,
        &mut sent,
        &mut reader,
        &mut early,
        None,
    )
    .await?;
    state.thread_id = Some("t".into());
    state.turn_id = Some("a".into());
    state.publish("running", None).await?;
    for (ms, method, params) in [
        (
            150,
            "item/started",
            json!({"item":{"id":"a","type":"commandExecution","command":"pwd"}}),
        ),
        (
            250,
            "item/started",
            json!({"item":{"id":"b","type":"mcpToolCall","tool":"lookup"}}),
        ),
        (
            400,
            "item/completed",
            json!({"item":{"id":"a","type":"commandExecution"}}),
        ),
        (
            750,
            "item/completed",
            json!({"item":{"id":"b","type":"mcpToolCall"}}),
        ),
        (
            800,
            "item/reasoning/textDelta",
            json!({"itemId":"r","delta":"why"}),
        ),
        (900, "error", json!({"willRetry":true})),
        (
            1400,
            "item/agentMessage/delta",
            json!({"itemId":"m","delta":"one"}),
        ),
        (
            1500,
            "item/agentMessage/delta",
            json!({"itemId":"m","delta":" two"}),
        ),
    ] {
        state.set_timing_now(at + Duration::from_millis(ms));
        updates.apply(&job, &mut state, method, &params).await?;
    }
    let usage = state.timing_usage(60);
    assert_eq!(usage["ttftMs"], 150);
    assert_eq!(usage["outputDurationMs"], 300);
    Ok(())
}

#[tokio::test]
async fn codex_live_items_use_stable_slots_and_last_token_reading() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "events", "codex")?;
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
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &ctx, &job);
    let frames = br##"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"old","itemId":"m","delta":"prior"}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"a","itemId":"m","isReplay":true,"delta":"history"}}
{"method":"turn/plan/updated","params":{"threadId":"t","turnId":"a","plan":[{"step":"Read","status":"inProgress"}]}}
{"method":"item/reasoning/summaryTextDelta","params":{"threadId":"t","turnId":"a","itemId":"r","delta":"Why","summaryIndex":0}}
{"id":3,"result":{"turn":{"id":"a"}}}
{"method":"item/reasoning/summaryTextDelta","params":{"threadId":"t","turnId":"a","itemId":"r","delta":"?","summaryIndex":0}}
{"method":"item/reasoning/textDelta","params":{"threadId":"t","turnId":"a","itemId":"r","delta":"Next","contentIndex":0}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"r","type":"reasoning"}}}
{"method":"item/reasoning/textDelta","params":{"threadId":"t","turnId":"a","itemId":"r","delta":"late","contentIndex":0}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"a","itemId":"m","delta":"partial"}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"m","type":"agentMessage","text":"final"}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"m","type":"agentMessage","text":"duplicate"}}}
{"method":"item/started","params":{"threadId":"t","turnId":"a","item":{"id":"cmd","type":"commandExecution","command":"echo hello"}}}
{"method":"item/started","params":{"threadId":"t","turnId":"a","item":{"id":"f","type":"fileChange","changes":[{"path":"a","kind":{"type":"update","move_path":"b"}}]}}}
{"method":"item/commandExecution/outputDelta","params":{"threadId":"t","turnId":"a","itemId":"cmd","delta":"hel"}}
{"method":"item/fileChange/outputDelta","params":{"threadId":"t","turnId":"a","itemId":"f","delta":"+line"}}
{"method":"item/commandExecution/outputDelta","params":{"threadId":"t","turnId":"a","itemId":"cmd","delta":"lo"}}
{"method":"item/commandExecution/outputDelta","params":{"threadId":"t","turnId":"a","itemId":"absent","delta":"unowned"}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"f","type":"fileChange"}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"cmd","type":"commandExecution","exitCode":9}}}
{"method":"item/commandExecution/outputDelta","params":{"threadId":"t","turnId":"a","itemId":"cmd","delta":"late"}}
{"method":"item/started","params":{"threadId":"t","turnId":"a","item":{"id":"mcp","type":"mcpToolCall","tool":"lookup","arguments":{"x":42}}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"mcp","type":"mcpToolCall","result":{"content":["found"]}}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"dyn","type":"dynamicToolCall","tool":"load","success":false,"contentItems":[{"text":"not found"}]}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"web","type":"webSearch","action":{"type":"search","queries":["query","two"]},"query":"query","results":[{"title":"One"}]}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"collab","type":"collabAgentToolCall","tool":"spawnAgent","prompt":"read","agentsStates":{"t2":"running"}}}}
{"method":"turn/plan/updated","params":{"threadId":"t","turnId":"a","plan":[{"step":"Read","status":"completed"}],"explanation":"ready"}}
{"method":"item/plan/delta","params":{"threadId":"t","turnId":"a","itemId":"p","delta":"# "}}
{"method":"item/plan/delta","params":{"threadId":"t","turnId":"a","itemId":"p","delta":"Title"}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"p","type":"plan"}}}
{"method":"item/plan/delta","params":{"threadId":"t","turnId":"a","itemId":"p","delta":"late"}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"a","itemId":"empty","delta":"first"}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"a","itemId":"empty","delta":" reply"}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"empty","type":"agentMessage","text":""}}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"a","itemId":"empty","delta":"late"}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"a","itemId":"missing","delta":"second reply"}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"missing","type":"agentMessage"}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"blank","type":"agentMessage","text":" "}}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"a","itemId":"blank","delta":"late"}}
{"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"a","tokenUsage":{"total":{"totalTokens":10000},"last":{"totalTokens":100,"inputTokens":80,"cachedInputTokens":20,"outputTokens":20,"reasoningOutputTokens":5},"modelContextWindow":8000}}}
{"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"other","tokenUsage":{"last":{"totalTokens":999}}}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}
"##;
    session(
        &JsonRpcRouter::default(),
        &job,
        &mut state,
        &mut Vec::new(),
        &frames[..],
    )
    .await?;
    // Read before terminal publication. The terminal sweep cannot hide a missing live update.
    let raw: Vec<String> = sink.kernel().read(|db| {
        let mut stmt = db.prepare(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
            WHERE thread_id='events' AND type!='user_message' ORDER BY ordinal",
        )?;
        Ok(stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    let items: Vec<Value> = raw
        .iter()
        .map(|v| serde_json::from_str(v))
        .collect::<Result<_, _>>()?;
    assert_eq!(items.len(), 12, "{items:?}");
    assert_eq!(items[0]["type"], "todo_list");
    assert_eq!(items[0]["steps"][0]["status"], "completed");
    assert_eq!(items[0]["explanation"], "ready");
    assert_eq!(items[1]["text"], "Why?\nNext");
    assert_eq!(items[1]["streaming"], false);
    assert_eq!(items[2]["text"], "final");
    assert_eq!(items[2]["streaming"], false);
    assert_eq!(items[3]["type"], "command_execution");
    assert_eq!(items[3]["status"], "failed");
    assert_eq!(items[3]["exitCode"], 9);
    assert_eq!(items[3]["input"], "echo hello");
    assert_eq!(items[3]["output"], "hello");
    assert_eq!(
        items[4]["changes"],
        json!([{"path":"b","oldPath":"a","operation":"update"}])
    );
    assert_eq!(items[4]["diffStr"], "+line");
    assert_eq!(items[5]["toolName"], "lookup");
    assert_eq!(items[5]["input"]["x"], 42);
    assert_eq!(items[5]["output"]["content"][0], "found");
    assert_eq!(items[6]["toolName"], "load");
    assert_eq!(items[6]["status"], "failed");
    assert_eq!(items[6]["output"][0]["text"], "not found");
    assert_eq!(items[7]["patterns"], json!(["query", "two"]));
    assert_eq!(items[7]["results"][0]["title"], "One");
    assert_eq!(items[8]["toolName"], "spawnAgent");
    assert_eq!(items[8]["input"]["prompt"], "read");
    assert_eq!(items[8]["output"]["t2"], "running");
    assert_eq!(items[9]["type"], "proposed_plan");
    assert_eq!(items[9]["markdown"], "# Title");
    assert_eq!(items[9]["streaming"], false);
    assert_eq!(items[10]["text"], "first reply");
    assert_eq!(items[10]["streaming"], false);
    assert_eq!(items[11]["text"], "second reply");
    assert_eq!(items[11]["streaming"], false);
    let usage: String = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT json_extract(payload_json,'$.contextUsage') FROM orchestration_v2_projection_provider_threads WHERE thread_id='events'",
        [], |row| row.get(0),
    )?))?;
    let usage: Value = serde_json::from_str(&usage)?;
    assert_eq!(usage["usedTokens"], 100);
    assert_eq!(usage["maxTokens"], 8000);
    assert_eq!(usage["inputTokens"], 80);
    assert_eq!(usage["cachedInputTokens"], 20);
    assert_eq!(usage["outputTokens"], 20);
    assert_eq!(usage["reasoningOutputTokens"], 5);
    let ledger:String=sink.kernel().read(|db|Ok(db.query_row(
        "SELECT json_extract(payload_json,'$.turnTokenUsage') FROM orchestration_v2_projection_provider_turns WHERE thread_id='events'",
        [],|row|row.get(0),
    )?))?;
    let ledger: Value = serde_json::from_str(&ledger)?;
    assert!(ledger["ttftMs"].is_u64());
    assert_eq!(ledger["hasSubagents"], true);
    assert_eq!(ledger["inputTokens"], 80);
    assert_eq!(ledger["outputTokens"], 20);
    assert_eq!(ledger["reasoningTokens"], 5);
    state.publish("completed", None).await?;
    Ok(())
}

#[tokio::test]
async fn codex_turn_options_follow_fresh_and_one_off_resumed_selections() -> TestResult {
    for thread in ["fresh", "one-off", "resume", "unset"] {
        let (dir, sink) = fixture()?;
        let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
        let mut commit = dispatch(&sink, thread, "codex")?;
        let selection = json!({"instanceId":"codex","model":"selected","options":[
            {"id":"cyberAccessProgram","value":"standard"},
            {"id":"serviceTier","value":"default"},
            {"id":"reasoningEffort","value":"high"}
        ]});
        if thread == "one-off" {
            let message = commit
                .events
                .iter_mut()
                .find(|row| row.event.event_type == "message.updated")
                .ok_or("missing message")?;
            message.event.payload["context"] = json!({
                "version": 1, "records": [], "oneOffModelSelection": selection
            });
        } else if thread != "unset" {
            let created = commit
                .events
                .iter_mut()
                .find(|row| row.event.event_type == "run.created")
                .ok_or("missing run")?;
            created.event.payload["modelSelection"] = selection;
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
            .ok_or("no claim")?;
        let job = service
            .jobs
            .lock()
            .remove(&row.effect_id)
            .ok_or("missing job")?;
        let mut job = Arc::into_inner(job).ok_or("shared job")?;
        let resume = thread == "resume";
        if resume {
            job.resume = Some("t".into());
        }
        let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
        let mut state = Turn::new(&sink, &ctx, &job);
        let frames = br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"id":3,"result":{"turn":{"id":"a"}}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}
"#;
        let mut sent = Vec::new();
        session(
            &JsonRpcRouter::default(),
            &job,
            &mut state,
            &mut sent,
            &frames[..],
        )
        .await?;
        let requests = std::str::from_utf8(&sent)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, _>>()?;
        let open = if resume {
            "thread/resume"
        } else {
            "thread/start"
        };
        let opened = requests
            .iter()
            .find(|r| r["method"] == open)
            .ok_or("missing thread request")?;
        let config = &opened["params"]["config"];
        assert_eq!(config["tools.update_plan.enabled"], true);
        assert_eq!(config["mcp_optional_startup_grace_ms"], 10_000);
        assert_eq!(config["features.concurrent_reasoning_summaries"], true);
        assert!(config.get("mcp_servers.coop-code-direct").is_none());
        assert!(super::support::thread_params(&job, None).1.is_empty());
        let turn = requests
            .iter()
            .find(|r| r["method"] == "turn/start")
            .ok_or("missing turn/start")?;
        let params = &turn["params"];
        if thread == "unset" {
            assert!(params.get("cyberAccessProgram").is_none());
        } else {
            assert_eq!(params["model"], "selected");
            assert_eq!(params["cyberAccessProgram"], "standard");
            assert_eq!(params["serviceTier"], "default");
            assert_eq!(params["effort"], "high");
        }
    }
    Ok(())
}

#[test]
fn codex_completed_items_at_capacity_keep_original_order_and_ignore_late_frames() -> TestResult {
    use super::messages::{MAX_ITEMS, MessageIndex};
    let mut messages = Vec::new();
    let mut index = MessageIndex::default();
    for n in 0..MAX_ITEMS {
        assert_eq!(index.delta(&mut messages, &n.to_string(), "x")?, Some(n));
    }
    for n in (0..MAX_ITEMS).rev() {
        let key = n.to_string();
        index.complete(&mut messages, &key, &key)?;
        index.complete(&mut messages, &key, "duplicate")?;
        assert_eq!(index.delta(&mut messages, &key, "late")?, None);
        assert_eq!(messages[n], (key.clone(), key));
    }
    assert!(index.complete(&mut messages, "extra", "new").is_err());
    assert!(index.delta(&mut messages, "extra", "new").is_err());
    assert_eq!(messages.len(), MAX_ITEMS);
    Ok(())
}

#[test]
fn codex_unstreamed_and_incremental_items_share_positions_and_stay_bounded() -> TestResult {
    use super::{MAX_OUTPUT, messages::MessageIndex};
    let mut messages = Vec::new();
    let mut index = MessageIndex::default();
    index.complete(&mut messages, "a", "only")?;
    assert_eq!(index.delta(&mut messages, "b", "x")?, Some(1));
    assert_eq!(index.delta(&mut messages, "b", "y")?, None);
    assert_eq!(messages[1].1, "xy");
    let oversized = "x".repeat(MAX_OUTPUT);
    assert!(index.delta(&mut messages, "new", &oversized).is_err());
    assert!(index.complete(&mut messages, "a-new", &oversized).is_err());
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].1, "xy");
    Ok(())
}

#[tokio::test]
async fn codex_interrupt_writes_correlated_request_and_bounds_a_stalled_pipe() -> TestResult {
    let mut sent = Vec::new();
    let rpc = JsonRpcRouter::default();
    interrupt(&rpc, &mut sent, "thread", "turn", Duration::from_secs(1)).await;
    let request: Value = serde_json::from_slice(&sent)?;
    assert_eq!(request["method"], "turn/interrupt");
    assert_eq!(
        request["params"],
        json!({"threadId":"thread","turnId":"turn"})
    );
    let (mut writer, _reader) = tokio::io::duplex(1);
    tokio::time::timeout(
        Duration::from_secs(1),
        interrupt(
            &rpc,
            &mut writer,
            "thread",
            "turn",
            Duration::from_millis(1),
        ),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn completed_large_frame_releases_the_partial_buffer() -> TestResult {
    let rpc = JsonRpcRouter::default();
    let payload = "x".repeat(super::MAX_RETAINED_FRAME + 1);
    let frames =
        format!("{{\"method\":\"large\",\"params\":\"{payload}\"}}\n{{\"method\":\"next\"}}\n");
    let mut output = tokio::io::BufReader::new(frames.as_bytes());
    let mut partial = Vec::new();
    for expected in ["large", "next"] {
        let frame = super::read_pending(&rpc, &mut output, &mut partial).await?;
        assert!(matches!(
            frame,
            super::InboundFrame::Notification { method, .. } if method == expected
        ));
        assert!(partial.is_empty());
        assert!(partial.capacity() <= super::MAX_RETAINED_FRAME);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn interrupt_retains_partial_utf8_frame_and_drains_only_matching_usage() -> TestResult {
    use tokio::io::{AsyncWriteExt, BufReader};

    let (mut writer, reader) = tokio::io::duplex(2048);
    let mut output = BufReader::new(reader);
    let mut partial = Vec::new();
    let rpc = JsonRpcRouter::default();
    let frame = r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"a","label":"测","tokenUsage":{"last":{"totalTokens":55},"modelContextWindow":8000}}}"#;
    let split = frame.find('测').ok_or("missing test label")? + 1;
    writer.write_all(&frame.as_bytes()[..split]).await?;
    assert!(
        tokio::time::timeout(
            Duration::from_millis(1),
            super::read_pending(&rpc, &mut output, &mut partial),
        )
        .await
        .is_err()
    );
    assert_eq!(partial, frame.as_bytes()[..split]);
    writer.write_all(&frame.as_bytes()[split..]).await?;
    writer.write_all(br#"
{"method":"thread/tokenUsage/updated","params":{"threadId":"other","turnId":"a","tokenUsage":{"last":{"totalTokens":500}}}}
{"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"other","tokenUsage":{"last":{"totalTokens":999}}}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"interrupted"}}}
{"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"a","tokenUsage":{"last":{"totalTokens":777}}}}
"#).await?;
    let mut progress = crate::provider_execution::compaction::Progress::default();
    tokio::time::timeout(
        crate::provider_execution::events::CANCEL_GRACE,
        super::updates::drain_usage(
            &rpc,
            &mut output,
            &mut partial,
            "t",
            "a",
            &mut progress,
            &mut super::usage::Meter::default(),
        ),
    )
    .await?;
    assert_eq!((progress.used, progress.limit), (Some(55), Some(8000)));
    Ok(())
}

#[tokio::test]
async fn interrupted_question_expires_its_request_card_and_dedicated_node() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "stop-question", "codex")?;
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
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &ctx, &job);
    let mut events = sink.subscribe_thread(&job.thread);
    let frames = br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"method":"item/started","params":{"threadId":"t","turnId":"a","item":{"id":"lookup-1","type":"mcpToolCall","tool":"lookup"}}}
{"method":"item/mcpToolCall/progress","params":{"threadId":"t","turnId":"a","itemId":"lookup-1","message":"loading"}}
{"id":3,"result":{"turn":{"id":"a"}}}
{"method":"item/toolCall/outputDelta","params":{"threadId":"t","turnId":"a","itemId":"lookup-1","delta":" notes"}}
{"id":77,"method":"item/tool/requestUserInput","params":{"threadId":"t","turnId":"a","questions":[{"id":"q","question":"Continue?"}]}}
"#;
    let cancel = async {
        loop {
            let event = events.recv().await?;
            if event.event.event_type == "runtime-request.updated" {
                assert_eq!(event.event.payload["status"], "pending");
                job.cancel.send_replace(true);
                return TestResult::Ok(());
            }
        }
    };
    let rpc = JsonRpcRouter::default();
    let mut sent = Vec::new();
    let run = session(&rpc, &job, &mut state, &mut sent, &frames[..]);
    let (result, cancelled) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(run, cancel) }).await?;
    cancelled?;
    assert_eq!(result, Err(super::ProviderExecError::Interrupted));
    assert!(state.pending_approval.is_some());
    state.publish("interrupted", None).await?;
    let output: String = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT json_extract(payload_json, '$.output')
               FROM orchestration_v2_projection_turn_items WHERE thread_id = ?1
                AND type='dynamic_tool' AND status='interrupted'
                AND json_extract(payload_json,'$.toolName')='lookup'",
            [&job.thread],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(output, "loading notes");
    let statuses: (String, String, String, String) = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT q.status, n.status, i.status, root.status
               FROM orchestration_v2_projection_runtime_requests q
               JOIN orchestration_v2_projection_nodes n ON n.node_id = q.node_id
               JOIN orchestration_v2_projection_nodes root ON root.node_id = n.parent_node_id
               JOIN orchestration_v2_projection_turn_items i ON i.node_id = n.node_id
              WHERE q.thread_id = ?1 AND q.resolved_at IS NOT NULL AND n.completed_at IS NOT NULL
                AND json_extract(i.payload_json, '$.completedAt') IS NOT NULL",
            [&job.thread],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?)
    })?;
    assert_eq!(
        statuses,
        (
            "expired".into(),
            "cancelled".into(),
            "cancelled".into(),
            "interrupted".into()
        )
    );
    Ok(())
}
