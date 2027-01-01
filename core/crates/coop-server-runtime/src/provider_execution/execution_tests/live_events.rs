use super::*;
use compaction::TokenBreakdown;
use events::{PlanStep, ToolKind, ToolSpec, ToolStatus, Turn};

fn rows(sink: &EventSink, sql: &'static str) -> TestResult<Vec<Value>> {
    let raw = sink.kernel().read(|db| {
        let mut stmt = db.prepare(sql)?;
        Ok(stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    raw.iter().map(|s| Ok(serde_json::from_str(s)?)).collect()
}

fn timeline(sink: &EventSink) -> TestResult<Vec<Value>> {
    rows(sink, "SELECT payload_json FROM orchestration_v2_projection_turn_items
                WHERE type IN ('assistant_message','reasoning','command_execution','dynamic_tool','todo_list')
                ORDER BY ordinal")
}

#[tokio::test]
async fn segments_tools_and_plans_keep_their_identity_before_and_after_completion() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.submit(&dispatch(&sink, "segments", "codex")?, &dir.0)?;
    let (job, ctx) = claim(&exec)?;
    let mut turn = Turn::new(&sink, &ctx, &job);
    turn.turn_id = Some("native".into());
    turn.publish("running", None).await?;
    turn.messages.push(("first".into(), "A".into()));
    turn.partial(0).await?;
    turn.messages[0].1.push_str(" 完整");
    turn.append_reasoning("thought", "think", None).await?;
    turn.append_reasoning("thought", "ing", None).await?;
    let command = |status, exit_code| ToolSpec {
        status,
        kind: ToolKind::Command {
            input: (status == ToolStatus::Running).then(|| "echo test".into()),
            output: None,
            exit_code,
        },
    };
    turn.upsert_tool_item("cmd", command(ToolStatus::Running, None))
        .await?;
    turn.upsert_tool_item(
        "reader",
        ToolSpec::dynamic(
            ToolStatus::Running,
            Some("read_file"),
            Some(&json!({"path":"a"})),
            None,
        ),
    )
    .await?;
    turn.append_item_output("cmd", "Hello ").await?;
    turn.append_item_output("reader", "separate").await?;
    turn.append_item_output("cmd", "world").await?;
    turn.append_item_output("missing", "orphan").await?;
    turn.upsert_tool_item("cmd", command(ToolStatus::Completed, Some(0)))
        .await?;
    turn.upsert_tool_item("cmd", command(ToolStatus::Completed, Some(0)))
        .await?;
    turn.upsert_tool_item(
        "reader",
        ToolSpec::dynamic(ToolStatus::Completed, None, None, None),
    )
    .await?;
    turn.messages.push(("second".into(), "B".into()));
    turn.partial(1).await?;
    let live = timeline(&sink)?;
    assert_eq!(live.len(), 5, "{live:?}");
    assert_eq!(live[0]["text"], "A 完整");
    assert_eq!(live[0]["streaming"], false);
    assert!(live[0]["completedAt"].is_string());
    assert_eq!(live[1]["text"], "thinking");
    assert_eq!(live[1]["status"], "completed");
    assert_eq!(live[2]["output"], "Hello world");
    assert_eq!(live[3]["toolName"], "read_file");
    assert_eq!(live[3]["input"]["path"], "a");
    assert_eq!(live[3]["output"], "separate");
    assert_eq!(live[4]["streaming"], true);
    let messages = rows(
        &sink,
        "SELECT payload_json FROM orchestration_v2_projection_messages
                               WHERE role='assistant' ORDER BY streaming",
    )?;
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["text"], "A 完整");
    assert_eq!(messages[0]["streaming"], false);
    assert_eq!(messages[1]["streaming"], true);
    turn.complete_message(1).await?;
    for (step, expected) in [("in_progress", "active"), ("completed", "completed")] {
        turn.upsert_todo_plan("work", vec![PlanStep::new("Check", step)], None, None)
            .await?;
        let plans = rows(
            &sink,
            "SELECT payload_json FROM orchestration_v2_projection_plans
                                WHERE kind='todo_list'",
        )?;
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0]["status"], expected);
        assert_eq!(timeline(&sink)?.len(), 6);
    }
    let before = timeline(&sink)?;
    turn.publish("completed", None).await?;
    let after = timeline(&sink)?;
    assert_eq!(after.len(), 6);
    for (prior, final_item) in before.iter().zip(after.iter()) {
        assert_eq!(prior["ordinal"], final_item["ordinal"]);
        assert_eq!(prior["id"], final_item["id"]);
        assert_ne!(final_item["streaming"], true);
        assert_ne!(final_item["status"], "running");
    }
    Ok(())
}

#[tokio::test]
async fn interrupted_sparse_counters_remain_turn_only() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.submit(&dispatch(&sink, "sparse", "codex")?, &dir.0)?;
    let (job, ctx) = claim(&exec)?;
    let mut turn = Turn::new(&sink, &ctx, &job);
    turn.turn_id = Some("sparse-turn".into());
    turn.publish("running", None).await?;
    sink.decide_and_commit(cmd(
        "sparse-stop",
        "sparse",
        "run.interrupt",
        json!({"runId":job.run["id"]}),
    )?)?;
    turn.compaction.record_usage(
        None,
        None,
        TokenBreakdown::parse(&json!({"output":7,"reasoning":2})),
    );
    turn.compaction.record_cost(Some(0.01), Some(890));
    turn.publish("interrupted", None).await?;
    let saved = rows(
        &sink,
        "SELECT payload_json FROM orchestration_v2_projection_provider_turns",
    )?;
    assert_eq!(saved[0]["status"], "interrupted");
    assert_eq!(
        saved[0]["turnTokenUsage"],
        json!({"usageScope":"main_agent","usageStatus":"partial","outputTokens":7,
        "reasoningTokens":2,"totalCostUsd":0.01,"durationMs":890,"hasSubagents":false})
    );
    assert!(saved[0].get("tokenUsage").is_none());
    let thread = rows(
        &sink,
        "SELECT payload_json FROM orchestration_v2_projection_provider_threads",
    )?;
    assert!(thread[0]["contextUsage"].is_null());
    Ok(())
}

#[tokio::test]
async fn live_usage_is_coalesced_and_preserved_across_failure() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.submit(&dispatch(&sink, "usage", "codex")?, &dir.0)?;
    let (job, ctx) = claim(&exec)?;
    let mut turn = Turn::new(&sink, &ctx, &job);
    turn.turn_id = Some("real-turn".into());
    turn.publish("running", None).await?;
    let breakdown = TokenBreakdown {
        input_tokens: Some(70),
        cached_input_tokens: Some(20),
        cache_creation_tokens: None,
        output_tokens: Some(30),
        reasoning_output_tokens: Some(5),
    };
    turn.compaction
        .record_usage(Some(100), Some(4096), breakdown);
    turn.publish_usage(false).await?;
    let read_turn = || {
        rows(
            &sink,
            "SELECT payload_json FROM orchestration_v2_projection_provider_turns",
        )
    };
    let read_thread = || {
        rows(
            &sink,
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads",
        )
    };
    let running = read_turn()?;
    assert_eq!(running.len(), 1);
    assert_eq!(running[0]["status"], "running");
    assert_eq!(running[0]["tokenUsage"]["cachedInputTokens"], 20);
    assert_eq!(read_thread()?[0]["contextUsage"]["usedTokens"], 100);
    let revision_count = || {
        sink.kernel().read(|db| {
            Ok(db.query_row(
        "SELECT count(*) FROM orchestration_events WHERE event_type='provider-turn.updated'",
        [], |row| row.get::<_, i64>(0))?)
        })
    };
    let first = revision_count()?;
    assert!(first > 0);
    for _ in 0..16 {
        turn.publish_usage(true).await?;
    }
    assert_eq!(revision_count()?, first);
    turn.compaction
        .record_usage(Some(150), Some(0), TokenBreakdown::default());
    turn.compaction
        .record_usage(None, None, TokenBreakdown::default());
    turn.publish("failed", Some("connection closed")).await?;
    let terminal = read_turn()?;
    assert_eq!(terminal[0]["status"], "failed");
    assert_eq!(terminal[0]["tokenUsage"]["reasoningOutputTokens"], 5);
    let usage = &read_thread()?[0]["contextUsage"];
    assert_eq!(usage["usedTokens"], 150);
    assert_eq!(usage["maxTokens"], 4096);
    Ok(())
}
