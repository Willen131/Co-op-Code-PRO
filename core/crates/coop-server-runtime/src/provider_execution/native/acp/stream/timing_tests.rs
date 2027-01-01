use super::*;
use crate::provider_execution::tests::TestResult;

#[tokio::test]
async fn first_tool_output_without_status_excludes_execution_for_snapshots_and_deltas() -> TestResult
{
    for output in [
        json!({"rawOutput":{"result":"ok"}}),
        json!({"content":[{"type":"content","content":{"type":"text","text":"ok"}}]}),
        json!({"outputDelta":"ok"}),
    ] {
        let (_dir, sink, effect, job) = tests::stream_job("grok")?;
        let mut state = Turn::new(&sink, &effect, &job);
        running(&job, &mut state, "s".into()).await?;
        let at = Instant::now();
        state.set_timing_now(at);
        state.mark_prompt_dispatched();
        let mut stream = Stream::default();
        let mut snapshot = output;
        snapshot["sessionUpdate"] = json!("tool_call_update");
        snapshot["toolCallId"] = json!("a");
        let pending =
            json!({"sessionUpdate":"tool_call","toolCallId":"a","title":"read","status":"pending"});
        let done =
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"});
        for (ms, update) in [(300, pending), (20_300, snapshot), (22_300, done)] {
            state.set_timing_now(at + Duration::from_millis(ms));
            stream.tool(&mut state, &update).await?;
        }
        state.set_timing_now(at + Duration::from_millis(22_500));
        state.stream_frame();
        let usage = state.timing_usage(60);
        assert_eq!(usage["ttftMs"], 300);
        assert_eq!(usage["outputDurationMs"], 500);
    }
    Ok(())
}

#[tokio::test]
async fn compact_usage_snapshots_only_commit_once_and_never_replace_main_costs() -> TestResult {
    let driver = "acpRegistry";
    let (_dir, sink, effect, job) = tests::stream_job(driver)?;
    let mut state = Turn::new(&sink, &effect, &job);
    running(&job, &mut state, "s".into()).await?;
    let mut ctx = Prompt {
        state: &mut state,
        job: &job,
        driver,
        generation: acp::AcpProtocolGeneration::V2,
        prompt_steer: false,
    };
    let mut stream = Stream::default();
    let main = json!({"sessionUpdate":"usage_update","used":700,"inputTokens":20,"outputTokens":4});
    stream.handle(&mut ctx, &main).await?;
    for id in ["c1", "c2"] {
        let start =
            json!({"sessionUpdate":"compaction_update","status":"started","compactionId":id});
        stream.handle(&mut ctx, &start).await?;
        let update =
            json!({"sessionUpdate":"usage_update","usage":{"inputTokens":650,"outputTokens":42}});
        for _ in 0..2 {
            stream.handle(&mut ctx, &update).await?;
            let usage = ctx.state.compaction.turn_usage();
            assert_eq!(usage["inputTokens"], 20);
            assert_eq!(usage["outputTokens"], 4);
        }
        let mut done = json!({"sessionUpdate":"compaction_update","status":"completed","compactionId":id,"tokensAfter":48});
        if id == "c1" {
            done["usage"] = json!({"inputTokens":650,"outputTokens":45});
        }
        stream.handle(&mut ctx, &done).await?;
        stream.handle(&mut ctx, &done).await?;
    }
    let usage = ctx.state.compaction.turn_usage();
    assert_eq!(usage["inputTokens"], 20);
    assert_eq!(usage["outputTokens"], 4);
    assert_eq!(
        usage["compactionUsage"],
        json!({"inputTokens":1300,"outputTokens":87})
    );
    let reply = json!({"usage":{"inputTokens":28,"outputTokens":12}});
    assert!(stream.record_reply(&mut ctx.state.compaction, &reply));
    let usage = ctx.state.compaction.turn_usage();
    assert_eq!(usage["inputTokens"], 28);
    assert_eq!(usage["outputTokens"], 12);
    assert_eq!(ctx.state.compaction.used, Some(48));
    Ok(())
}

#[tokio::test]
async fn live_acp_counts_arguments_and_thoughts_but_excludes_overlapping_tools_and_waits()
-> TestResult {
    for driver in ["grok", "fx", "antigravity", "kiro", "acpRegistry"] {
        let (_dir, sink, effect, job) = tests::stream_job(driver)?;
        let mut state = Turn::new(&sink, &effect, &job);
        let start = Instant::now();
        state.set_timing_now(start);
        running(&job, &mut state, "s".into()).await?;
        let dispatch = start + Duration::from_secs(3);
        state.set_timing_now(dispatch);
        state.mark_prompt_dispatched();
        let mut ctx = Prompt {
            state: &mut state,
            job: &job,
            driver,
            generation: acp::AcpProtocolGeneration::V2,
            prompt_steer: false,
        };
        let mut stream = Stream::default();
        let chunk =
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"}});
        let running = json!({"sessionUpdate":"state_update","state":"running"});
        let compact =
            json!({"sessionUpdate":"compaction_update","status":"completed","compactionId":"c"});
        for (ms, update) in [
            (
                10,
                json!({"method":"_session/retrying","params":{"sessionId":"other"}}),
            ),
            (
                150,
                json!({"sessionUpdate":"tool_call","toolCallId":"a","status":"pending","title":"read"}),
            ),
            (
                250,
                json!({"sessionUpdate":"tool_call_update","toolCallId":"a","rawInput":{"path":"a"}}),
            ),
            (
                280,
                json!({"sessionUpdate":"tool_call_update","toolCallId":"a","rawInput":{"path":"a"}}),
            ),
            (
                300,
                json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"in_progress"}),
            ),
            (
                400,
                json!({"sessionUpdate":"tool_call","toolCallId":"b","status":"in_progress","title":"read"}),
            ),
            (
                500,
                json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"}),
            ),
            (
                600,
                json!({"sessionUpdate":"tool_call_update","toolCallId":"b","status":"failed"}),
            ),
            (
                700,
                json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"why"}}),
            ),
            (
                800,
                json!({"method":"_session/retrying","params":{"attempt":2,"delayMs":400}}),
            ),
            (1200, running.clone()),
            (1300, chunk.clone()),
            (
                1500,
                json!({"sessionUpdate":"state_update","state":"waiting_for_input"}),
            ),
            (1900, running),
            (2000, chunk.clone()),
            (
                2200,
                json!({"sessionUpdate":"compaction_update","status":"started","compactionId":"c"}),
            ),
            (
                2300,
                json!({"sessionUpdate":"compaction_update","status":"completed","compactionId":"stale"}),
            ),
            (2500, compact.clone()),
            (2600, compact),
            (2700, chunk),
            (3000, json!({"sessionUpdate":"state_update","state":"idle"})),
        ] {
            ctx.state
                .set_timing_now(dispatch + Duration::from_millis(ms));
            if update["method"] == "_session/retrying" {
                stream.retrying(&mut ctx, &update);
            } else {
                stream.handle(&mut ctx, &update).await?;
            }
            if matches!(ms, 250 | 280) {
                assert_eq!(
                    ctx.state.timing_usage(60)["outputDurationMs"],
                    250,
                    "{driver}"
                );
            }
        }
        let usage = ctx.state.timing_usage(60);
        assert_eq!(usage["ttftMs"], 150, "{driver}");
        // 0..300, 600..700, 1200..1300, 1900..2000 and 2500..2700.
        assert_eq!(usage["outputDurationMs"], 800, "{driver}");
    }
    Ok(())
}

#[tokio::test]
async fn pending_tool_without_execution_start_excludes_the_gap_until_its_first_result() -> TestResult
{
    let driver = "acpRegistry";
    let (_dir, sink, effect, job) = tests::stream_job(driver)?;
    let mut state = Turn::new(&sink, &effect, &job);
    running(&job, &mut state, "s".into()).await?;
    let at = Instant::now();
    state.set_timing_now(at);
    state.mark_prompt_dispatched();
    let mut stream = Stream::default();
    let pending = json!({"sessionUpdate":"tool_call","toolCallId":"edit","status":"pending",
        "title":"edit","rawInput":{"path":"notes.txt"}});
    let result = json!({"sessionUpdate":"tool_call_update","toolCallId":"edit",
        "status":"completed","rawOutput":"approved"});
    for (ms, update) in [(300, &pending), (100_300, &result), (100_400, &result)] {
        state.set_timing_now(at + Duration::from_millis(ms));
        stream.tool(&mut state, update).await?;
    }
    state.set_timing_now(at + Duration::from_millis(100_500));
    state.stream_frame();
    let usage = state.timing_usage(60);
    assert_eq!(usage["ttftMs"], 300);
    assert_eq!(usage["outputDurationMs"], 500);
    Ok(())
}

#[tokio::test]
async fn acp_complete_message_only_observes_first_output() -> TestResult {
    let driver = "acpRegistry";
    let (_dir, sink, effect, job) = tests::stream_job(driver)?;
    let mut state = Turn::new(&sink, &effect, &job);
    running(&job, &mut state, "s".into()).await?;
    let at = Instant::now();
    state.set_timing_now(at);
    state.mark_prompt_dispatched();
    state.set_timing_now(at + Duration::from_millis(450));
    let mut ctx = Prompt {
        state: &mut state,
        job: &job,
        driver,
        generation: acp::AcpProtocolGeneration::V1,
        prompt_steer: false,
    };
    let msg = json!({"sessionUpdate":"agent_message","content":[{"type":"text","text":"done"}]});
    Stream::default().handle(&mut ctx, &msg).await?;
    let usage = ctx.state.timing_usage(60);
    assert_eq!(usage["ttftMs"], 450);
    assert!(usage.get("outputDurationMs").is_none());
    Ok(())
}

#[test]
fn terminal_drain_excludes_marked_replays_even_for_the_current_session() {
    let frame = json!({"method":"session/update","params":{"sessionId":"s","update":{
        "sessionUpdate":"state_update","state":"idle"
    }}});
    assert!(usage::own_update(&frame, "s").is_some());
    for path in ["", "/params", "/params/update"] {
        let mut replay = frame.clone();
        if let Some(scope) = replay.pointer_mut(path) {
            scope["_meta"] = json!({"isReplay":true});
        }
        assert!(usage::own_update(&replay, "s").is_none());
    }
}
