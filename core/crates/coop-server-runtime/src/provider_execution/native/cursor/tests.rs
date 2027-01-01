use super::usage::counts;
use super::*;
use crate::provider_execution::{
    programs,
    tests::{TestResult, dispatch, fixture},
};
use coop_orchestrator::ClaimPlanOptions;

#[test]
fn cursor_question_tool_keeps_ids_and_publishes_only_once() -> TestResult {
    let mut reply = CursorReply::default();
    let mut frame = json!({"type":"tool_call","subtype":"started","call_id":"call",
        "tool_call":{"askQuestionToolCall":{"args":{"questions":[{"id":"q","prompt":"Pick",
        "allowMultiple":true,"options":[{"id":"x","label":"First"}]}]}}}});
    let raw = reply.questions(&frame)?.ok_or("missing question")?;
    assert_eq!(raw[0]["multiSelect"], true);
    assert_eq!(raw[0]["options"][0]["value"], "x");
    assert!(reply.questions(&frame)?.is_none());
    frame["subtype"] = json!("completed");
    assert!(CursorReply::default().questions(&frame)?.is_none());
    let direct = json!({"type":"user_input_request","questions":[{"question":"Next?"}]});
    assert_eq!(reply.questions(&direct)?, Some(direct["questions"].clone()));
    reply
        .question_ids
        .extend((1..1024).map(|n| format!("call-{n}")));
    frame["subtype"] = json!("started");
    assert!(reply.questions(&frame)?.is_none());
    frame["call_id"] = json!("overflow");
    assert!(reply.questions(&frame).is_err());
    Ok(())
}

#[tokio::test]
async fn question_queues_all_selected_ids_and_free_text_in_one_follow_up() -> TestResult {
    use coop_contracts::OrchestrationCommand;
    use coop_orchestrator::CommandEnvelope;

    let (dir, sink) = fixture()?;
    let program = Program {
        driver: "cursor",
        path: std::env::current_exe()?,
        args: vec![],
        auth_method: None,
        environment: vec![],
    };
    let service = crate::ProviderExecution::configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        [("cursor".into(), program)].into(),
    )?;
    let command = |id: &str, kind: &str, fields: Value| -> TestResult<_> {
        Ok(sink.decide_and_commit(CommandEnvelope {
            command_id: id.into(),
            thread_id: "ask".into(),
            command: OrchestrationCommand {
                command_type: kind.into(),
                fields: serde_json::from_value(fields)?,
            },
            occurred_at: "2026-12-01T02:03:04.000Z".into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })?)
    };
    command(
        "create",
        "thread.create",
        json!({
            "projectId":"project","title":"Pick","providerInstanceId":"cursor",
            "runtimeMode":"approval-required","interactionMode":"default"
        }),
    )?;
    let commit = command(
        "ask",
        "message.dispatch",
        json!({
            "messageId":"ask","text":"Pick","modelSelection":{"instanceId":"cursor","model":"default"},
            "dispatchMode":{"type":"start_immediately"}
        }),
    )?;
    service.submit(&commit, &dir.0)?;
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
        .ok_or("missing cursor job")?;
    let ctx = crate::EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut turn = Turn::new(&sink, &ctx, &job);
    running(&job, &mut turn, "cursor-ask".into()).await?;
    let frame = json!({"type":"tool_call","subtype":"started","call_id":"ask",
        "tool_call":{"askQuestionToolCall":{"args":{"questions":[{"id":"q","prompt":"Pick",
        "allowMultiple":true,"options":[{"id":"x","label":"First"},{"id":"y","label":"Second"}]}]}}}});
    let raw = CursorReply::default()
        .questions(&frame)?
        .ok_or("missing question")?;
    assert!(
        timeout(
            Duration::from_secs(5),
            questions::ask(&job, &mut turn, &raw)
        )
        .await??
        .is_none()
    );
    let request_id: String = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT runtime_request_id FROM orchestration_v2_projection_runtime_requests
         WHERE thread_id='ask' AND status='pending' AND json_extract(payload_json,'$.responseCapability.type')='message'",
        [], |r| r.get(0),
    )?))?;
    let answers = json!({"q":["y","x","custom"]});
    let response = json!({"requestId":request_id,"answers":answers});
    command("answer", "runtime-request.respond", response.clone())?;
    assert!(command("duplicate", "runtime-request.respond", response).is_err());
    let (text, history): (String, String) = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT json_extract(m.payload_json,'$.text'),json_extract(i.payload_json,'$.questionAnswer.answers')
         FROM orchestration_v2_projection_messages m JOIN orchestration_v2_projection_turn_items i ON i.thread_id=m.thread_id
         WHERE m.thread_id='ask' AND m.message_id='async-answer:'||?1 AND i.type='user_input_request'
           AND json_extract(i.payload_json,'$.requestId')=?1 AND i.status='completed'",
        [&request_id], |r| Ok((r.get(0)?, r.get(1)?)),
    )?))?;
    assert_eq!(text, "Pick\ny, x, custom");
    assert_eq!(serde_json::from_str::<Value>(&history)?, answers);
    Ok(())
}

#[test]
fn sparse_usage_prefers_context_total_and_avoids_double_counting_cache() {
    let usage = json!({"inputTokens":25,"outputTokens":5,"cachedInputTokens":10,"maxTokens":100});
    assert_eq!(
        counts(&usage),
        (Some(30), Some(100), TokenBreakdown::parse(&usage))
    );
    assert_eq!(
        counts(&json!({"usedTokens":34,"input_tokens":25})).0,
        Some(34)
    );
    assert_eq!(counts(&json!({"input":u64::MAX,"output":4})).0, None);
    assert_eq!(counts(&json!({"output":4})).0, None);
}

#[tokio::test]
async fn cli_segments_tools_and_usage_reach_the_same_run()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let (dir, sink) = fixture()?;
    let program = programs::Program {
        driver: "cursor",
        path: Default::default(),
        args: vec![],
        auth_method: None,
        environment: vec![],
    };
    let service = crate::ProviderExecution::configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        programs::Programs::from([("cursor".into(), program)]),
    )?;
    let mut commit = dispatch(&sink, "cursor-segments", "cursor")?;
    for row in &mut commit.events {
        if row.event.event_type == "run.created" {
            row.event.payload["modelSelection"] =
                json!({"instanceId":"cursor","model":"default","options":[]});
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
        .ok_or("no claim")?;
    let job = service.jobs.lock().remove(&row.effect_id).ok_or("no job")?;
    let mut restricted = job.for_recovery(String::new());
    restricted.access.mode = RuntimeMode::FullAccess;
    restricted.access.read_only = true;
    for (interaction, flag) in [
        (coop_primitives::InteractionMode::Plan, "--mode=plan"),
        (coop_primitives::InteractionMode::Default, "--mode=ask"),
    ] {
        restricted.access.interaction = interaction;
        let args = arguments(&restricted)?;
        assert!(args.iter().any(|arg| arg == flag));
        assert!(!args.iter().any(|arg| arg == "--force"));
    }
    let ctx = crate::EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut turn = Turn::new(&sink, &ctx, &job);
    let start = std::time::Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    turn.set_timing_now(start);
    turn.mark_prompt_dispatched();
    running(&job, &mut turn, "cursor-test".into()).await?;
    turn.set_timing_now(at(400));
    let mut reply = CursorReply::default();
    reply
        .assistant(&mut turn, &json!({"message":{"id":"first"}}), "before")
        .await?;
    reply
        .assistant(&mut turn, &json!({"message":{"id":"first"}}), "before")
        .await?;
    assert_eq!(turn.messages.len(), 1);
    assert_eq!(turn.active_message_index(), None);
    let closed: i64 = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT count(*) FROM orchestration_v2_projection_turn_items
         WHERE thread_id='cursor-segments' AND type='assistant_message' AND status='completed'
           AND json_extract(payload_json,'$.streaming')=0 AND json_extract(payload_json,'$.completedAt') IS NOT NULL",
        [], |row| row.get(0),
    )?))?;
    assert_eq!(closed, 1);
    assert_eq!(
        turn.timing_usage(50),
        json!({"outputTokens":50,"ttftMs":400})
    );
    turn.set_timing_now(at(600));
    reply
        .stream(
            &mut turn,
            &json!({"type":"content_block_start",
        "content_block":{"type":"tool_use","id":"t1","name":"shell"}}),
        )
        .await?;
    turn.set_timing_now(at(800));
    reply
        .stream(
            &mut turn,
            &json!({"type":"content_block_delta",
        "delta":{"type":"input_json_delta","partial_json":"{"}}),
        )
        .await?;
    assert_eq!(turn.timing_usage(50)["outputDurationMs"], 800);
    for (ms, frame) in [1200, 9000, 10100].into_iter().zip([
        json!({"type":"tool_call","subtype":"started","call_id":"t1","tool_call":{"shellToolCall":{"args":{"command":"pwd"}}}}),
        json!({"type":"tool_call","subtype":"completed","call_id":"t2","tool_call":{"updateTodosToolCall":{"args":{"todos":[{"content":"done","status":"completed"}]}}}}),
        json!({"type":"tool_call","subtype":"completed","call_id":"t1","tool_call":{"shellToolCall":{"result":{"success":{"stdout":"here"}}}}}),
    ]) {
        turn.set_timing_now(at(ms));
        reply
            .tool(&mut turn, CliTool::decode(&frame).ok_or("missing tool")?)
            .await?;
    }
    turn.set_timing_now(at(11000));
    reply
        .assistant(&mut turn, &json!({"message":{"id":"second"}}), "after")
        .await?;
    let mut meter = Meter::default();
    meter
        .usage(
            &mut turn,
            &json!({"message":{"tokenUsage":{"input":20,"output":3}}}),
        )
        .await?;
    assert_eq!(turn.compaction.used, Some(23));
    reply.finish(&mut turn, "beforeafter").await?;
    assert_eq!(turn.timing_usage(50)["outputDurationMs"], 1200);
    assert_eq!(turn.messages.len(), 2);
    let items = sink.kernel().read(|db| {
        let mut query = db.prepare("SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE thread_id='cursor-segments' ORDER BY ordinal")?;
        Ok(query.query_map([], |r| r.get::<_,String>(0))?.collect::<std::result::Result<Vec<_>,_>>()?)
    })?;
    let items = items
        .iter()
        .map(|s| serde_json::from_str::<Value>(s))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let tools: Vec<_> = items
        .iter()
        .filter(|i| i["type"] == "dynamic_tool")
        .collect();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["toolName"], "shell");
    assert_eq!(tools[0]["input"]["command"], "pwd");
    assert_eq!(tools[0]["output"]["success"]["stdout"], "here");
    assert!(
        items
            .iter()
            .any(|i| i["type"] == "todo_list" && i["steps"][0]["status"] == "completed")
    );
    let texts: Vec<_> = items
        .iter()
        .filter(|i| i["type"] == "assistant_message" && i["streaming"] == false)
        .map(|i| i["text"].as_str())
        .collect();
    assert_eq!(texts, [Some("before"), Some("after")]);
    reply
        .assistant(&mut turn, &json!({"type":"assistant"}), "still live")
        .await?;
    assert_eq!(turn.active_message_index(), Some(2));
    reply.finish(&mut turn, "still live").await?;
    assert_eq!(turn.active_message_index(), None);
    let settled: (String, bool, bool) = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT status,json_extract(payload_json,'$.streaming'),json_extract(payload_json,'$.completedAt') IS NOT NULL
         FROM orchestration_v2_projection_turn_items
         WHERE thread_id='cursor-segments' AND type='assistant_message' ORDER BY ordinal DESC LIMIT 1",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?))?;
    assert_eq!(settled, ("completed".to_owned(), false, true));
    reply
        .stream(
            &mut turn,
            &json!({"type":"message_start","message":{"id":"third"}}),
        )
        .await?;
    for ms in [11300, 11500] {
        turn.set_timing_now(at(ms));
        reply
            .stream(
                &mut turn,
                &json!({"type":"content_block_delta","delta":{"text":"same"}}),
            )
            .await?;
    }
    turn.set_timing_now(at(20000));
    reply
        .assistant(&mut turn, &json!({"message":{"id":"third"}}), "samesame")
        .await?;
    reply.finish(&mut turn, "samesame").await?;
    assert_eq!(turn.messages.len(), 4);
    assert_eq!(turn.messages[3].1, "samesame");
    assert_eq!(turn.active_message_index(), None);
    for part in ["new", "new", "newer"] {
        reply
            .assistant(&mut turn, &json!({"type":"assistant"}), part)
            .await?;
    }
    reply.finish(&mut turn, "newer").await?;
    // Echoes and anonymous replacements do not extend the last stream window.
    assert_eq!(turn.timing_usage(50)["outputDurationMs"], 1200 + 1400);
    assert_eq!(turn.messages.len(), 5);
    assert_eq!(turn.messages[4].1, "newer");
    let mut cli = CliSession::default();
    cli.decode(
        &json!({"type":"system","subtype":"init","session_id":"cursor-test"}),
        None,
    )?;
    let replay = json!({"type":"system","subtype":"init","session_id":"cursor-test","usage":{"inputTokens":1234}});
    assert_eq!(
        decode(&mut cli, &mut turn, &replay, None, &mut meter).await?,
        CliEvent::Other
    );
    assert_eq!(turn.compaction.used, Some(23));
    for (session, expected) in [("foreign", 23), ("cursor-test", 42)] {
        let frame = json!({
            "type":"result","subtype":"error","session_id":session,
            "usage":{"inputTokens":40,"outputTokens":2},"contextWindow":65536
        });
        assert!(
            decode(&mut cli, &mut turn, &frame, None, &mut meter)
                .await
                .is_err()
        );
        assert_eq!(turn.compaction.used, Some(expected));
    }
    assert_eq!(turn.compaction.limit, Some(65536));
    Ok(())
}

#[test]
fn anonymous_calls_pair_in_order_within_their_own_tool() {
    let mut reply = CursorReply::default();
    let mut call = |name, completed| {
        reply.call_id(&CliTool {
            id: None,
            name: Some(name),
            input: None,
            output: None,
            completed,
            failed: false,
        })
    };
    let first = call("shell", false);
    let second = call("shell", false);
    let read = call("read", false);
    assert_ne!(first, second);
    assert_eq!(call("read", true), read);
    assert_eq!(call("shell", true), first);
    assert_eq!(call("shell", true), second);
    assert!(reply.anonymous.is_empty());
}

#[test]
fn cursor_replays_revise_usage_without_charging_the_result_twice() -> TestResult {
    let mut meter = Meter::default();
    let mut progress = crate::provider_execution::compaction::Progress::default();
    let initial = json!({"input_tokens":10,"cache_read_input_tokens":20,"cache_creation_input_tokens":4,"output_tokens":1});
    let start = json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","usage":initial}}});
    meter.record(&mut progress, &start)?;
    assert_eq!(progress.used, Some(35));
    let delta =
        json!({"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":5}}});
    meter.record(&mut progress, &delta)?;
    meter.record(&mut progress, &delta)?;
    assert_eq!(progress.used, Some(39));
    let echo = json!({"type":"assistant","message":{"id":"m1","usage":{"input_tokens":10,"cache_read":20,"cache_creation":4,"output_tokens":5}}});
    meter.record(&mut progress, &echo)?;
    let first = progress.turn_usage();
    assert_eq!(first["inputTokens"], 34);
    assert_eq!(first["outputTokens"], 5);
    assert_eq!(first["cachedInputTokens"], 20);
    assert_eq!(first["cacheCreationTokens"], 4);
    let second = json!({"type":"assistant","message":{"id":"m2","usage":{"inputTokens":40,"cachedInputTokens":15,"outputTokens":2}}});
    meter.record(&mut progress, &second)?;
    meter.record(&mut progress, &echo)?;
    assert_eq!(progress.used, Some(42));
    assert_eq!(progress.turn_usage()["inputTokens"], 74);
    let result = json!({"type":"result","context_window_tokens":64000,"usage":{"inputTokens":74,"cachedInputTokens":35,"outputTokens":7}});
    meter.record(&mut progress, &result)?;
    meter.record(&mut progress, &result)?;
    assert_eq!(progress.used, Some(42));
    assert_eq!(progress.limit, Some(64000));
    let totals = progress.turn_usage();
    assert_eq!(totals["inputTokens"], 74);
    assert_eq!(totals["cachedInputTokens"], 35);
    assert_eq!(totals["outputTokens"], 7);
    Ok(())
}
