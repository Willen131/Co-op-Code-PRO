use super::*;

fn advance(timing: &mut Timing, ms: u64) {
    timing.clock = Some(timing.now() + Duration::from_millis(ms));
}

fn usage(timing: &Timing, tokens: u64) -> Value {
    let mut reading = json!({"outputTokens": tokens});
    timing.write(&mut reading, true);
    reading
}

fn dispatched() -> Timing {
    let mut timing = Timing {
        clock: Some(Instant::now()),
        ..Timing::default()
    };
    timing.dispatch();
    timing
}

#[test]
fn a_hundred_and_twenty_requests_keep_exact_model_time() {
    let mut timing = dispatched();
    for step in 0..120 {
        let tool = format!("command-{step}");
        advance(&mut timing, 650); // Hidden reasoning before the next tool call.
        if step % 2 == 0 {
            timing.tool_input_frame();
            advance(&mut timing, 200);
            timing.tool_input_frame();
            advance(&mut timing, 150);
        } else {
            advance(&mut timing, 350); // One non-streaming tool call.
        }
        timing.tool_started(&tool);
        advance(&mut timing, 200_000);
        timing.tool_started(&tool);
        if step % 3 == 0 {
            timing.tool_input_frame(); // A parallel call must not release the first.
            timing.tool_started("parallel");
            advance(&mut timing, 60_000);
            timing.pause(Pause::Tool(&tool), false);
            timing.pause(Pause::Tool(&tool), false);
            advance(&mut timing, 110_000);
            timing.pause(Pause::Tool("parallel"), false);
        } else {
            timing.pause(Pause::Tool(&tool), false);
        }
        advance(&mut timing, 100);
        timing.pause(Pause::Tool(&tool), false); // Late duplicate after resumption.
        advance(&mut timing, 150);
        timing.action();
        timing.end();
    }
    advance(&mut timing, 250_000); // Final usage and process shutdown.
    timing.end();
    let reading = usage(&timing, 4_500);
    assert_eq!(reading["ttftMs"], 650);
    assert_eq!(reading["outputDurationMs"], 150_000);
    let rate = reading["outputTokens"]
        .as_u64()
        .zip(reading["outputDurationMs"].as_u64())
        .and_then(|(tokens, ms)| (tokens * 1000).checked_div(ms));
    assert_eq!(rate, Some(30));
}

#[test]
fn dispatch_excludes_startup_and_rejected_transport_and_ignores_replay() {
    let mut timing = Timing::default();
    timing.observe();
    timing.action();
    timing.tool_started("history");
    assert!(!timing.observed());
    timing.dispatch();
    advance(&mut timing, 50_000);
    timing.dispatch();
    advance(&mut timing, 12_000);
    timing.action();
    timing.end();
    advance(&mut timing, 7_000);
    timing.action();
    advance(&mut timing, 1_000);
    timing.observe();
    timing.dispatch();
    let reading = usage(&timing, 950);
    assert_eq!(reading["ttftMs"], 12_000);
    assert_eq!(reading["outputDurationMs"], 19_000);
}

#[test]
fn overlapping_approvals_compaction_and_backoff_resume_once() {
    let mut timing = dispatched();
    advance(&mut timing, 500);
    timing.action();
    timing.pause(Pause::Approval("a"), true);
    timing.pause(Pause::Approval("a"), true);
    timing.pause(Pause::Approval("b"), true);
    advance(&mut timing, 200_000);
    timing.pause(Pause::Approval("a"), false);
    timing.pause(Pause::Approval("a"), false);
    advance(&mut timing, 200_000);
    timing.pause(Pause::Compaction, true);
    timing.pause(Pause::Approval("b"), false);
    advance(&mut timing, 200_000);
    timing.pause(Pause::Compaction, false);
    advance(&mut timing, 750);
    timing.action();
    timing.pause(Pause::Retry, true);
    advance(&mut timing, 200_000);
    timing.pause(Pause::Retry, false);
    advance(&mut timing, 750);
    timing.action();
    assert_eq!(
        usage(&timing, 40),
        json!({"ttftMs":500,"outputTokens":40,"outputDurationMs":2_000})
    );
}

#[test]
fn missing_tool_and_retry_finishes_resume_on_real_output_without_counting_the_gap() {
    let mut timing = dispatched();
    advance(&mut timing, 350);
    timing.tool_started("missing-result");
    advance(&mut timing, 180_000);
    timing.action();
    advance(&mut timing, 450);
    timing.action();
    timing.pause(Pause::Tool("missing-result"), false);
    timing.pause(Pause::Retry, true);
    advance(&mut timing, 180_000);
    timing.action();
    advance(&mut timing, 200);
    timing.action();
    assert_eq!(
        usage(&timing, 20),
        json!({"ttftMs":350,"outputTokens":20,"outputDurationMs":1_000})
    );
}

#[test]
fn parallel_results_still_bound_generation_after_several_interleaved_frames() {
    let mut timing = dispatched();
    advance(&mut timing, 300);
    timing.tool_started("a");
    advance(&mut timing, 100);
    timing.tool_started("b");
    advance(&mut timing, 100);
    timing.action();
    advance(&mut timing, 50);
    timing.action();
    advance(&mut timing, 19_450);
    timing.pause(Pause::Tool("a"), false);
    advance(&mut timing, 10_000);
    timing.pause(Pause::Tool("b"), false);
    advance(&mut timing, 500);
    timing.action();
    assert_eq!(
        usage(&timing, 34),
        json!({"ttftMs":300,"outputTokens":34,"outputDurationMs":850})
    );
}

#[test]
fn interleaved_output_cannot_release_other_tools_or_count_a_missing_compaction_start() {
    let mut timing = dispatched();
    advance(&mut timing, 500);
    timing.tool_started("a");
    timing.tool_started("b");
    advance(&mut timing, 500);
    timing.action();
    advance(&mut timing, 10_000);
    timing.pause(Pause::Tool("a"), false);
    timing.action();
    advance(&mut timing, 10_000);
    timing.tool_progress("b");
    timing.action();
    advance(&mut timing, 10_000);
    timing.pause(Pause::Tool("b"), false);
    advance(&mut timing, 250);
    timing.action();
    advance(&mut timing, 100_000);
    timing.pause(Pause::Compaction, false);
    advance(&mut timing, 100);
    timing.pause(Pause::Compaction, false);
    advance(&mut timing, 150);
    timing.action();
    assert_eq!(
        usage(&timing, 20),
        json!({"ttftMs":500,"outputTokens":20,"outputDurationMs":1_000})
    );
}

#[test]
fn silence_invalidates_the_rate_without_losing_elapsed_ttft_or_token_counts() {
    let mut timing = dispatched();
    advance(&mut timing, 700);
    timing.action();
    let mut live = json!({"outputTokens":20});
    timing.write(&mut live, false);
    assert_eq!(live, json!({"outputTokens":20,"ttftMs":700}));
    advance(&mut timing, 90_001);
    timing.action();
    advance(&mut timing, 500);
    timing.action();
    assert_eq!(usage(&timing, 40), json!({"outputTokens":40,"ttftMs":700}));
}

#[test]
fn full_envelopes_and_sparse_or_implausible_samples_cannot_supply_a_rate() {
    let mut timing = dispatched();
    advance(&mut timing, 450);
    timing.observe();
    advance(&mut timing, 500);
    timing.observe();
    assert_eq!(usage(&timing, 40), json!({"outputTokens":40,"ttftMs":450}));
    let mut timing = dispatched();
    advance(&mut timing, 249);
    timing.action();
    assert!(usage(&timing, 3).get("outputDurationMs").is_none());
    advance(&mut timing, 1);
    timing.action();
    let mut sparse =
        json!({"otherUsage":{"outputTokens":20},"compactionUsage":{"outputTokens":20}});
    timing.write(&mut sparse, true);
    assert!(sparse.get("outputDurationMs").is_none());
    assert!(usage(&timing, 2).get("outputDurationMs").is_none());
    assert!(usage(&timing, 125).get("outputDurationMs").is_none());
    assert_eq!(usage(&timing, 3)["outputDurationMs"], 250);
    assert_eq!(usage(&timing, 124)["outputDurationMs"], 250);
}

#[tokio::test]
async fn tool_slots_and_sparse_terminal_snapshots_share_the_main_model_clock()
-> crate::provider_execution::tests::TestResult {
    use crate::provider_execution::{
        ProviderExecution,
        compaction::TokenBreakdown,
        events::{ToolSpec, ToolStatus},
        tests::{dispatch, review_fixture},
    };
    use coop_orchestrator::ClaimPlanOptions;
    let (dir, sink) = review_fixture()?;
    let service = ProviderExecution::new(sink.clone(), std::path::PathBuf::new())?;
    service.submit(&dispatch(&sink, "timing", "codex")?, &dir.0)?;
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
    let ctx = crate::EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut turn = Turn::new(&sink, &ctx, &job);
    turn.turn_id = Some("native".into());
    turn.publish("running", None).await?;
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let call = |status| ToolSpec::dynamic(status, Some("read"), None, None);
    turn.set_timing_now(start);
    turn.mark_prompt_dispatched();
    turn.set_timing_now(at(100));
    turn.upsert_child_tool("parent", "a", call(ToolStatus::Running))
        .await?;
    turn.set_timing_now(at(180));
    turn.upsert_child_tool("parent", "a", call(ToolStatus::Completed))
        .await?;
    assert!(!turn.timing.observed());
    turn.set_timing_now(at(500));
    turn.upsert_generating_tool("a", call(ToolStatus::Running))
        .await?;
    turn.set_timing_now(at(800));
    turn.tool_input_frame("a");
    turn.set_timing_now(at(5_000));
    turn.upsert_tool_item("a", call(ToolStatus::Completed))
        .await?;
    turn.set_timing_now(at(5_200));
    turn.stream_frame();
    turn.set_timing_now(at(5_500));
    turn.upsert_tool_item("b", call(ToolStatus::Running))
        .await?;
    turn.set_timing_now(at(7_500));
    turn.upsert_generating_tool("c", call(ToolStatus::Running))
        .await?;
    turn.set_timing_now(at(7_850));
    turn.tool_input_frame("c");
    turn.set_timing_now(at(7_900));
    turn.upsert_tool_item("c", call(ToolStatus::Running))
        .await?;
    turn.set_timing_now(at(9_000));
    turn.upsert_tool_item("b", call(ToolStatus::Failed)).await?;
    turn.set_timing_now(at(12_000));
    turn.upsert_tool_item("c", call(ToolStatus::Completed))
        .await?;
    turn.set_timing_now(at(12_250));
    turn.stream_frame();
    turn.set_timing_now(at(20_000));
    turn.upsert_generating_tool("b", call(ToolStatus::Running))
        .await?;
    turn.tool_input_frame("c");
    turn.end_output();
    let sparse = turn.provider_turn("id".into(), "completed", "now");
    assert_eq!(sparse["turnTokenUsage"]["ttftMs"], 500);
    assert!(sparse["turnTokenUsage"].get("outputDurationMs").is_none());
    turn.compaction
        .record_usage(Some(1_000), None, TokenBreakdown::default());
    turn.compaction.record_turn_usage(TokenBreakdown {
        output_tokens: Some(57),
        ..Default::default()
    });
    turn.compaction.ledger.other = Some(TokenBreakdown {
        input_tokens: Some(120),
        cached_input_tokens: Some(40),
        cache_creation_tokens: Some(10),
        output_tokens: Some(8),
        ..Default::default()
    });
    let live = turn.provider_turn("id".into(), "running", "now");
    let terminal = turn.provider_turn("id".into(), "completed", "now");
    for snapshot in [&live, &terminal] {
        assert_eq!(snapshot["turnTokenUsage"]["hasSubagents"], true);
        assert_eq!(
            snapshot["turnTokenUsage"]["otherUsage"],
            json!({"inputTokens":120,"cachedInputTokens":40,"cacheCreationTokens":10,"outputTokens":8})
        );
    }
    for field in ["tokenUsage", "turnTokenUsage"] {
        assert_eq!(live[field]["outputTokens"], 57);
        assert_eq!(live[field]["ttftMs"], 500);
        assert!(live[field].get("outputDurationMs").is_none());
        // 0..800 + 5000..5500 + 7500..7850 + 12000..12250.
        assert_eq!(terminal[field]["outputDurationMs"], 1_900);
    }
    for (key, generating) in [("d", false), ("e", true)] {
        turn.timing = Timing::default();
        turn.set_timing_now(start);
        turn.mark_prompt_dispatched();
        turn.set_timing_now(at(500));
        turn.stream_frame();
        turn.set_timing_now(at(30_500));
        if generating {
            turn.upsert_generating_tool(key, call(ToolStatus::Completed))
                .await?;
        } else {
            turn.upsert_tool_item(key, call(ToolStatus::Completed))
                .await?;
        }
        turn.set_timing_now(at(31_000));
        turn.stream_frame();
        assert_eq!(
            turn.timing_usage(30),
            json!({"outputTokens":30,"ttftMs":500,"outputDurationMs":1_000})
        );
    }
    Ok(())
}
