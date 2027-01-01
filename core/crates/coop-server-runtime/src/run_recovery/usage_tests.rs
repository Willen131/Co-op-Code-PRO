use super::super::{CommitCommandInput, emit};
use super::*;

fn batch(id: &str) -> CommitCommandInput {
    CommitCommandInput {
        command_id: id.into(),
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "t".into(),
        occurred_at: "2026-12-25T10:00:01.000Z".into(),
        actor_kind: "provider".into(),
        events: Vec::new(),
        effects: Vec::new(),
        cancel_outbox: None,
        barrier_threads: Vec::new(),
    }
}

fn payload(commit: &CommitCommandResult, ty: &str) -> TestResult<Value> {
    let event = commit
        .events
        .iter()
        .find(|e| e.event.event_type == ty)
        .ok_or_else(|| format!("missing {ty}"))?;
    Ok(event.event.payload.clone())
}

fn usage(kernel: &SqliteKernel) -> TestResult<(Value, Value)> {
    let (turn, thread): (String, String) = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT t.payload_json, p.payload_json
             FROM orchestration_v2_projection_provider_turns t
             JOIN orchestration_v2_projection_provider_threads p
                 ON t.provider_thread_id=p.provider_thread_id AND t.thread_id=p.thread_id
             WHERE t.provider_turn_id='pt'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })?;
    Ok((serde_json::from_str(&turn)?, serde_json::from_str(&thread)?))
}

#[tokio::test]
async fn stop_closes_partial_messages_tools_and_plans_in_the_same_transaction() -> TestResult {
    let db = TempDb::new("interrupt-streams");
    let kernel = Arc::new(SqliteKernel::open(&db.path())?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(create_thread_cmd("create", "t"))?;
    let start = sink.decide_and_commit(dispatch_cmd("dispatch", "t", "m1"))?;
    let run = payload(&start, "run.created")?;
    let id = run["id"].as_str().ok_or("missing run id")?;
    let node = &run["rootNodeId"];
    let mut input = batch("stream");
    let steps = json!([{"id":"s","text":"Compute","status":"running"}]);
    emit(
        &mut input,
        "message.updated",
        id,
        json!({
            "id":"m2","threadId":"t","runId":id,"nodeId":node,
            "role":"assistant","streaming":true,"text":"partial"
        }),
    );
    emit(
        &mut input,
        "plan.updated",
        id,
        json!({
            "id":"todo","threadId":"t","runId":id,"nodeId":node,
            "kind":"todo_list","status":"active","steps":steps
        }),
    );
    emit(
        &mut input,
        "plan.updated",
        id,
        json!({
            "id":"proposal","threadId":"t","runId":id,"nodeId":node,
            "kind":"proposed_plan","status":"draft","markdown":"draft"
        }),
    );
    let items = [
        json!({"type":"assistant_message","streaming":true,"messageId":"m2","text":"partial"}),
        json!({"type":"reasoning","streaming":true,"text":"checking"}),
        json!({"type":"dynamic_tool","toolName":"check","input":{}}),
        json!({"type":"todo_list","planId":"todo","steps":steps}),
        json!({"type":"proposed_plan","planId":"proposal","streaming":true,"markdown":"draft"}),
    ];
    for (i, mut item) in items.into_iter().enumerate() {
        item["id"] = json!(format!("item-{i}"));
        item["threadId"] = json!("t");
        item["nodeId"] = node.clone();
        item["runId"] = json!(id);
        item["status"] = json!("running");
        item["ordinal"] = json!(i + 1);
        emit(&mut input, "turn-item.updated", id, item);
    }
    sink.commit_command(input).await?;
    let stop = sink.decide_and_commit(cmd(
        "stop",
        "t",
        "run.interrupt",
        json!({
            "runId":id, "addTags":["coop:relay-needed"],"reason":"forged-agent"
        }),
    ))?;
    assert!(payload(&stop, "thread.tags-updated").is_err());
    assert!(payload(&stop, "run.updated")?["reason"].is_null());
    assert_eq!(payload(&stop, "message.updated")?["streaming"], false);
    let (items, plans, steps): (i64, i64, String) = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT
                (SELECT count(*) FROM orchestration_v2_projection_turn_items
                 WHERE thread_id='t' AND status='interrupted' AND turn_item_id GLOB 'item-*'
                   AND coalesce(json_extract(payload_json,'$.streaming'),0)=0
                   AND json_extract(payload_json,'$.completedAt') IS NOT NULL),
                count(*),json_extract(max(CASE WHEN plan_id='todo' THEN payload_json END),'$.steps[0].status')
             FROM orchestration_v2_projection_plans WHERE thread_id='t'
             AND ((plan_id='todo' AND status='active') OR (plan_id='proposal' AND status='superseded'))",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        )?)
    })?;
    assert_eq!(items, 5);
    assert_eq!(plans, 2);
    assert_eq!(steps, "pending");
    Ok(())
}

#[tokio::test]
async fn budget_stop_merges_late_usage_without_reviving_the_run_or_clobbering_next_run()
-> TestResult {
    let db = TempDb::new("interrupted-usage");
    let kernel = Arc::new(SqliteKernel::open(&db.path())?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(create_thread_cmd("create", "t"))?;
    let tag = sink.decide_and_commit(cmd(
        "tag",
        "t",
        "thread.tag.set",
        json!({"tag":"keep","tagged":true}),
    ))?;
    assert_eq!(
        payload(&tag, "thread.tags-updated")?["tags"],
        json!(["keep"])
    );
    let start = sink.decide_and_commit(dispatch_cmd("dispatch", "t", "m1"))?;
    let run = payload(&start, "run.created")?;
    let id = run["id"].as_str().ok_or("missing run id")?;
    let mut attempt = payload(&start, "run-attempt.created")?;
    let mut thread = payload(&start, "provider-thread.updated")?;
    let mut running = batch("running");
    attempt["providerTurnId"] = json!("pt");
    attempt["status"] = json!("running");
    thread["status"] = json!("active");
    thread["contextUsage"] = json!({
        "usedTokens":10,"maxTokens":4096,"ttftMs":0,"outputDurationMs":37
    });
    let turn = json!({
        "id":"pt","providerThreadId":thread["id"], "runAttemptId":attempt["id"],
        "nodeId":run["rootNodeId"],"status":"running","ordinal":1,
        "startedAt":running.occurred_at, "tokenUsage":thread["contextUsage"]
    });
    emit(&mut running, "run-attempt.updated", id, attempt);
    emit(&mut running, "provider-thread.updated", id, thread.clone());
    emit(&mut running, "provider-turn.updated", id, turn.clone());
    sink.commit_command(running).await?;
    let stop = sink.decide_agent_cancellation(cmd(
        "budget",
        "t",
        "run.interrupt",
        json!({
            "runId":id,"reason":"tool-budget","holdQueue":true,
            "addTags":["coop:relay-needed","coop:tool-budget-wrap","coop:relay-needed","untrusted"]
        }),
    ))?;
    assert_eq!(payload(&stop, "run.updated")?["reason"], "tool-budget");
    assert_eq!(
        payload(&stop, "thread.tags-updated")?["tags"],
        json!(["keep", "coop:relay-needed", "coop:tool-budget-wrap"])
    );

    let tail = |command: &str, used: u64, attempt: &Value| {
        let mut input = batch(command);
        let mut turn = turn.clone();
        let mut thread = thread.clone();
        turn["runAttemptId"] = attempt.clone();
        turn["tokenUsage"] = json!({"usedTokens":used,"outputTokens":5,"maxTokens":0});
        thread["contextUsage"] = turn["tokenUsage"].clone();
        emit(&mut input, "provider-turn.updated", id, turn);
        emit(&mut input, "provider-thread.updated", id, thread);
        input
    };
    let owner = &run["activeAttemptId"];
    assert!(sink.commit_command(tail("late", 21, owner)).await.is_err());
    assert!(
        sink.merge_interrupted_usage(tail("wrong", 22, &json!("other")))
            .await
            .is_err()
    );
    sink.merge_interrupted_usage(tail("tail", 23, owner))
        .await?;
    let (turn, thread) = usage(&kernel)?;
    assert_eq!(turn["status"], "interrupted");
    assert_eq!(turn["tokenUsage"]["usedTokens"], 23);
    assert_eq!(turn["tokenUsage"]["outputTokens"], 5);
    assert_eq!(turn["tokenUsage"]["maxTokens"], 4096);
    assert_eq!(turn["tokenUsage"]["ttftMs"], 0);
    assert_eq!(turn["tokenUsage"]["outputDurationMs"], 37);
    assert_eq!(thread["status"], "idle");
    assert_eq!(thread["contextUsage"]["usedTokens"], 23);
    assert_eq!(thread["contextUsage"]["maxTokens"], 4096);
    assert!(thread["contextUsage"].get("ttftMs").is_none());
    assert!(thread["contextUsage"].get("outputDurationMs").is_none());

    let mut estimate = tail("estimate", 90, owner);
    for (index, field) in [(0, "tokenUsage"), (1, "contextUsage")] {
        estimate.events[index].payload[field] = json!({
            "estimated":true,"usedTokens":90,"outputTokens":70,"maxTokens":8192
        });
    }
    sink.merge_interrupted_usage(estimate).await?;
    let (measured, context) = usage(&kernel)?;
    for reading in [&measured["tokenUsage"], &context["contextUsage"]] {
        assert_eq!(reading["usedTokens"], 23);
        assert_eq!(reading["outputTokens"], 5);
        assert_eq!(reading["maxTokens"], 8192);
        assert!(reading.get("estimated").is_none());
    }
    let mut costs = tail("costs", 0, owner);
    costs.events.truncate(1);
    costs.events[0].payload["tokenUsage"] = Value::Null;
    costs.events[0].payload["turnTokenUsage"] = json!({
        "usageScope":"main_agent","usageStatus":"partial","hasSubagents":true,
        "otherUsage":{"inputTokens":10,"outputTokens":3}
    });
    sink.merge_interrupted_usage(costs).await?;
    let mut cap = tail("cap", 0, owner);
    cap.events[0].payload["tokenUsage"] = Value::Null;
    cap.events[1].payload["contextUsage"] = json!({"maxTokens":16384});
    sink.merge_interrupted_usage(cap).await?;
    let (costs, context) = usage(&kernel)?;
    assert_eq!(costs["turnTokenUsage"]["otherUsage"]["outputTokens"], 3);
    assert_eq!(costs["tokenUsage"]["usedTokens"], 23);
    assert_eq!(context["contextUsage"]["usedTokens"], 23);
    assert_eq!(context["contextUsage"]["maxTokens"], 16384);

    let mut compact = tail("compacted", 6, owner);
    compact.events[0].payload["tokenUsage"] = json!({"usedTokens":6,"estimated":true});
    compact.events[1].payload["contextUsage"] = Value::Null;
    compact.events[1].payload["compacted"] = json!(true);
    sink.merge_interrupted_usage(compact).await?;
    let (compacted, context) = usage(&kernel)?;
    assert_eq!(compacted["tokenUsage"]["usedTokens"], 6);
    assert_eq!(compacted["tokenUsage"]["estimated"], true);
    assert!(compacted["tokenUsage"].get("ttftMs").is_none());
    assert!(compacted["tokenUsage"].get("outputDurationMs").is_none());
    assert!(context["contextUsage"].is_null());
    assert_eq!(context["postCompactionPending"], true);
    assert!(context.get("compacted").is_none());

    sink.decide_and_commit(dispatch_cmd("next", "t", "m2"))?;
    let (_, before) = usage(&kernel)?;
    sink.merge_interrupted_usage(tail("tail-next", 24, owner))
        .await?;
    let (turn, after) = usage(&kernel)?;
    assert_eq!(turn["tokenUsage"]["usedTokens"], 24);
    assert_eq!(after, before);
    Ok(())
}
