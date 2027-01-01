use super::*;

#[tokio::test]
async fn failed_streaming_projection_rolls_back_both_events_and_allows_immediate_retry()
-> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::configured(
        sink.clone(),
        None,
        Some(PathBuf::new()),
        Default::default(),
        None,
        Default::default(),
    )?;
    let commit = |kind: &str, fields: Value| {
        sink.decide_and_commit(CommandEnvelope {
            command_id: format!("stream:{kind}"),
            thread_id: "stream".into(),
            command: OrchestrationCommand {
                command_type: kind.into(),
                fields: fields.as_object().cloned().unwrap_or_default(),
            },
            occurred_at: "2026-12-01T01:02:03.000Z".into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })
    };
    commit(
        "thread.create",
        json!({"projectId":"project","title":"stream",
        "providerInstanceId":"claudeAgent","runtimeMode":"approval-required","interactionMode":"default"}),
    )?;
    let start = commit(
        "message.dispatch",
        json!({"messageId":"m","text":"synthetic prompt",
        "modelSelection":{"instanceId":"claudeAgent","model":"test"},
        "dispatchMode":{"type":"start_immediately"}}),
    )?;
    service.submit(&start, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("no start")?;
    let job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut turn = events::Turn::new(&sink, &ctx, &job);
    turn.publish("running", None).await?;
    turn.messages.push(("native".into(), "delta".into()));
    sink.kernel().submit_write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER reject_stream BEFORE INSERT ON orchestration_v2_projection_turn_items
            WHEN NEW.type='assistant_message' BEGIN SELECT RAISE(ABORT, 'private failure'); END;",
        )?;
        Ok(())
    })?;
    let mut last_flush = None;
    let failure = turn
        .partial_if_due(0, &mut last_flush)
        .await
        .err()
        .ok_or("accepted failed write")?;
    assert_eq!(
        failure.as_reason(),
        Some("cannot persist streaming message")
    );
    assert!(last_flush.is_none());
    let messages: i64 = sink.kernel().submit_write(|tx| {
        let count = tx.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_messages WHERE role='assistant'",
            [],
            |row| row.get(0),
        )?;
        tx.execute_batch("DROP TRIGGER reject_stream")?;
        Ok(count)
    })?;
    assert_eq!(messages, 0);
    turn.partial_if_due(0, &mut last_flush).await?;
    assert!(last_flush.is_some());
    let committed: i64 = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT count(*) FROM orchestration_v2_projection_messages m
         JOIN orchestration_v2_projection_turn_items t ON m.message_id=json_extract(t.payload_json,'$.messageId')
         WHERE m.streaming=1 AND m.search_text='delta' AND json_extract(t.payload_json,'$.text')=m.search_text
         AND json_extract(t.payload_json,'$.nativeItemId')='native'",
        [], |row| row.get(0),
    )?))?;
    assert_eq!(committed, 1);
    Ok(())
}

#[tokio::test]
async fn codex_failure_class_comes_from_the_matching_terminal_error() -> TestResult {
    for (info, class) in [
        (json!("usageLimitExceeded"), "usage_limit"),
        (
            json!({"usageLimitExceeded":{"resetAt":"2030-01-02T03:04:05Z","retryable":false}}),
            "usage_limit",
        ),
        (
            json!({"httpConnectionFailed":{"httpStatusCode":401}}),
            "permission_error",
        ),
        (
            json!({"responseTooManyFailedAttempts":{"httpStatusCode":403}}),
            "permission_error",
        ),
        (
            json!({"responseTooManyFailedAttempts":{"httpStatusCode":429}}),
            "usage_limit",
        ),
        (
            json!({"responseTooManyFailedAttempts":{"httpStatusCode":500}}),
            "provider_error",
        ),
        (
            json!({"responseStreamDisconnected":{"httpStatusCode":null}}),
            "transport_error",
        ),
    ] {
        let (dir, sink) = fixture()?;
        let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
        service.submit(&dispatch(&sink, "limit", "codex")?, &dir.0)?;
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
        let mut turn = events::Turn::new(&sink, &ctx, &job);
        let mut frames = String::from(
            r#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"id":3,"result":{"turn":{"id":"a"}}}
"#,
        );
        frames.push_str(&json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"failed","error":{"message":"private diagnostic","codexErrorInfo":info}}}}).to_string());
        frames.push('\n');
        let reason = codex::session(
            &JsonRpcRouter::default(),
            &job,
            &mut turn,
            &mut Vec::new(),
            frames.as_bytes(),
        )
        .await
        .err()
        .ok_or("accepted failure")?;
        turn.publish("failed", reason.as_reason()).await?;
        let failures: (String,String) = sink.kernel().read(|db|Ok(db.query_row(
            "SELECT json_extract(r.payload_json,'$.failure'), json_extract(i.payload_json,'$.failure') FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_turn_items i USING(run_id) WHERE i.type='error'",
            [],|r|Ok((r.get(0)?,r.get(1)?)))?))?;
        assert_eq!(failures.0, failures.1);
        assert!(!failures.0.contains("private diagnostic"));
        let failure = serde_json::from_str::<Value>(&failures.0)?;
        assert_eq!(failure["class"], class);
        if class == "permission_error" {
            assert_eq!(failure["retryable"], false);
        }
        if info["usageLimitExceeded"].is_object() {
            assert_eq!(failure["resetAt"], "2030-01-02T03:04:05Z");
            assert_eq!(failure["retryable"], false);
        }
    }
    Ok(())
}

#[tokio::test]
async fn terminal_event_closes_streaming_activities_and_keeps_equal_length_corrections()
-> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "activity", "codex")?;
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
        .ok_or("no start")?;
    let job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    let mut job = Arc::into_inner(job).ok_or("shared job")?;
    job.driver = "opencode".into();
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut turn = events::Turn::new(&sink, &ctx, &job);
    turn.publish("running", None).await?;
    turn.append_reasoning("thought:1", "think", None).await?;
    turn.append_reasoning("thought:1", "ing", None).await?;
    turn.messages.push(("native".into(), "abc".into()));
    turn.partial(0).await?;
    turn.messages[0].1 = "xyz".into();
    turn.partial(0).await?;
    let text: String = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT search_text FROM orchestration_v2_projection_messages WHERE role='assistant'",
            [],
            |row| row.get(0),
        )?)
    })?;
    assert_eq!(text, "xyz");
    turn.upsert_tool_item(
        "search:1",
        events::ToolSpec::dynamic(events::ToolStatus::Completed, Some("search"), None, None),
    )
    .await?;
    let finished: (String, String, bool) = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT status, json_extract(payload_json,'$.text'), json_extract(payload_json,'$.streaming')
         FROM orchestration_v2_projection_turn_items WHERE type='reasoning'",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?))?;
    assert_eq!(finished, ("completed".into(), "thinking".into(), false));
    let positions = || {
        sink.kernel().read(|db| Ok(db.query_row(
        "SELECT max(ordinal) FILTER (WHERE type='reasoning' AND json_extract(payload_json,'$.text')='thinking'), max(ordinal) FILTER (WHERE type='assistant_message'), max(ordinal) FILTER (WHERE type='dynamic_tool') FROM orchestration_v2_projection_turn_items",
        [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?))
    };
    let before = positions()?;
    assert!(before.0 < before.1 && before.1 < before.2, "{before:?}");
    turn.append_reasoning("thought:2", "unfinished", None)
        .await?;
    turn.publish("failed", Some("transport closed")).await?;
    assert_eq!(positions()?, before);
    let closed: bool = sink.kernel().read(|db|Ok(db.query_row("SELECT status='failed' AND json_extract(payload_json,'$.streaming')=0 FROM orchestration_v2_projection_turn_items WHERE type='reasoning' AND json_extract(payload_json,'$.text')='unfinished'",[], |row|row.get(0))?))?;
    assert!(closed);
    Ok(())
}

#[tokio::test]
async fn scoped_claim_and_correlated_terminal_events() -> TestResult {
    let (dir, sink) = fixture()?;
    let historical = dispatch(&sink, "old", "codex")?;
    // The pool is never started. Drive a single durable claim with byte slices only.
    let router = Arc::new(coop_mcp::McpServerRouter::new(
        coop_mcp::McpSessionRegistry::new("test", "http://127.0.0.1/mcp"),
    ));
    for name in [
        "task_plan",
        "coop_expand_ref",
        "coop_web_fetch",
        "send_to_user",
        "coop_smart_exec",
    ] {
        router.register_tool(Arc::new(PlanTool(sink.kernel().clone(), name)));
    }
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?.with_mcp(&router);
    let other = dispatch(&sink, "other", "claudeAgent")?;
    let fresh = dispatch(&sink, "fresh", "codex")?;
    sink.kernel().submit_write(|db| {
        db.execute(
            "UPDATE orchestration_v2_projection_threads SET interaction_mode='plan' WHERE thread_id='fresh'",
            [],
        )?;
        Ok(())
    })?;
    assert!(service.submit(&historical, &dir.0).is_err());
    assert!(service.submit(&other, &dir.0).is_err());
    let store = service.pool.store();
    let options = || ClaimPlanOptions {
        now_ms: 1_800_000_000_000,
        ..Default::default()
    };
    assert_eq!(
        store.claim_next_with_wake("worker", options())?,
        (None, None)
    );
    service.submit(&fresh, &dir.0)?;
    let row = store.claim_next("worker", options())?.ok_or("no claim")?;
    assert_eq!(row.thread_id, "fresh");
    let job = service
        .jobs
        .lock()
        .get(&row.effect_id)
        .cloned()
        .ok_or("job missing")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = events::Turn::new(&sink, &ctx, &job);
    for invalid in [
        b"{\"id\":1,\"result\":{}}\n".as_slice(),
        b"{\"id\":1,\"error\":{\"code\":-1,\"message\":\"rejected\"}}\n",
        b"{\"id\":99,\"method\":\"item/commandExecution/requestApproval\",\"params\":{}}\n",
    ] {
        let mut sent = Vec::new();
        assert!(
            codex::session(
                &JsonRpcRouter::default(),
                &job,
                &mut state,
                &mut sent,
                invalid
            )
            .await
            .is_err()
        );
        assert!(!std::str::from_utf8(&sent)?.contains("accept"));
        assert_eq!(router.sessions().record_count(), 0);
    }
    let frames=br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"foreign","item":{"id":"foreign","type":"agentMessage","text":"ignore"}}}
{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"a","itemId":"i","delta":"ans"}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"i","type":"agentMessage","text":"answer"}}}
{"method":"turn/completed","params":{"threadId":"other","turn":{"id":"a","status":"failed"}}}
{"id":3,"result":{"turn":{"id":"a"}}}
{"id":42,"method":"item/tool/call","params":{"threadId":"t","turnId":"a","tool":"task_plan","arguments":{}}}
{"id":43,"method":"item/tool/call","params":{"threadId":"t","turnId":"a","tool":"coop_thread_interrupt","arguments":{}}}
{"id":44,"method":"item/tool/call","params":{"threadId":"t","turnId":"a","tool":"coop_web_fetch","arguments":{}}}
{"id":45,"method":"item/tool/call","params":{"threadId":"t","turnId":"a","tool":"coop_smart_exec","arguments":{}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"c1","type":"contextCompaction","summary":"first"}}}
{"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"a","tokenUsage":{"last":{"totalTokens":1800}}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"c1","type":"contextCompaction","summary":"first"}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"id":"c2","type":"contextCompaction","summary":"second"}}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}
"#;
    let mut sent = Vec::new();
    codex::session(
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
    assert_eq!(requests[2]["params"]["sandbox"], "read-only");
    let instructions = requests[2]["params"]["developerInstructions"]
        .as_str()
        .ok_or("missing Codex developer instructions")?;
    assert!(instructions.contains("read-only") && instructions.contains("task_plan"));
    assert_eq!(
        requests[2]["params"]["config"]["tools.update_plan.enabled"],
        true
    );
    let mut names = requests[2]["params"]["dynamicTools"]
        .as_array()
        .ok_or("missing tools")?
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        [
            "coop_expand_ref",
            "coop_web_fetch",
            "send_to_user",
            "task_plan"
        ]
    );
    assert_eq!(requests[6]["result"]["success"], true);
    assert_eq!(requests[7]["result"]["success"], false);
    assert_eq!(
        requests[4]["result"]["contentItems"][0]["text"],
        r#"{"caller":"fresh"}"#
    );
    assert_eq!(requests[5]["result"]["success"], false);
    assert_eq!(router.sessions().record_count(), 0);
    assert_eq!(requests[3]["params"]["sandboxPolicy"]["type"], "readOnly");
    assert_eq!(requests[3]["params"]["effort"], "high");
    assert_eq!(requests[3]["params"]["input"][0]["text"], "synthetic only");
    let partial =
        sink.kernel().read(|db| {
            Ok(db.query_row(
        "SELECT json_extract(payload_json,'$.text') FROM orchestration_events
         WHERE stream_id='fresh' AND event_type='message.updated'
         AND json_extract(payload_json,'$.streaming')=1 AND json_extract(payload_json,'$.createdBy')='agent'
         AND json_extract(payload_json,'$.creationSource')='provider' ORDER BY sequence LIMIT 1",[],|r|r.get::<_,String>(0))?)
        })?;
    assert_eq!(partial, "ans");
    let first_position: i64 = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT json_extract(payload_json,'$.ordinal') FROM orchestration_events
         WHERE stream_id='fresh' AND event_type='turn-item.updated'
         AND json_extract(payload_json,'$.type')='assistant_message'
         ORDER BY sequence LIMIT 1",
            [],
            |r| r.get(0),
        )?)
    })?;
    let completed: String = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT search_text FROM orchestration_v2_projection_messages
         WHERE thread_id='fresh' AND role='assistant' AND streaming=0",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(completed, "answer");
    state.publish("completed", None).await?;
    let order: i64 = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id='fresh' AND type='assistant_message'",
        [], |r| r.get(0))?))?;
    assert_eq!(order, first_position);
    let summaries:String=sink.kernel().read(|db|Ok(db.query_row("SELECT group_concat(json_extract(payload_json,'$.summary') ORDER BY ordinal) FROM orchestration_v2_projection_turn_items WHERE type='compaction' AND status='completed' AND json_extract(payload_json,'$.trigger')='auto'",[],|r|r.get(0))?))?;
    assert_eq!(summaries, "first,second");
    assert_eq!(state.compaction.before, Some(1800));
    let mut acp = events::Turn::new(&sink, &ctx, &job);
    let mut update = json!({"compactionId":"acp-1","status":"completed"});
    acp.compact_update("acpRegistry", &update, true).await?;
    acp.compaction.used = Some(64000);
    update["summary"] = json!([{"type":"text","text":"Final summary"}]);
    acp.compact_update("acpRegistry", &update, true).await?;
    assert_eq!(acp.compaction.summary, "Final summary");
    assert_eq!(acp.compaction.used, Some(64000));
    let messages=sink.kernel().read(|db|Ok(db.query_row("SELECT group_concat(search_text) FROM orchestration_v2_projection_messages WHERE role='assistant'",[],|r|r.get::<_,String>(0))?))?;
    assert_eq!(messages, "answer");
    let turn=sink.kernel().read(|db|Ok(db.query_row(
        "SELECT json_extract(v.payload_json,'$.nativeTurnRef.nativeId') FROM orchestration_v2_projection_provider_turns v
         JOIN orchestration_v2_projection_run_attempts a ON a.provider_turn_id=v.provider_turn_id AND a.attempt_id=v.run_attempt_id
         WHERE v.thread_id='fresh' AND v.status='completed' AND v.completed_at IS NOT NULL",[],|r|r.get::<_,String>(0))?))?;
    assert_eq!(turn, "a");
    assert_eq!(
        store
            .list_rows()?
            .iter()
            .filter(|r| r.status == OutboxStatus::Pending && r.attempt_count == 0)
            .count(),
        2
    );
    let next = sink.decide_and_commit(CommandEnvelope {
        command_id: "next".into(),
        thread_id: "fresh".into(),
        command: OrchestrationCommand {
            command_type: "message.dispatch".into(),
            fields: json!({"messageId":"followup","text":"continue","attachments":[],
                "modelSelection":{"instanceId":"codex","model":"test-model"},
                "dispatchMode":{"type":"start_immediately"}})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        },
        occurred_at: "2026-12-01T02:00:00.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })?;
    let other_root = dir.0.join("other");
    std::fs::create_dir(&other_root)?;
    let wrong_root_lookup = session::previous_session(
        &sink,
        "fresh",
        Some("provider-thread:message.dispatch-fresh"),
        &other_root,
        "codex",
        "codex",
    )?;
    assert!(wrong_root_lookup.session_id.is_none() && wrong_root_lookup.wrong_root);
    service.submit(&next, &dir.0)?;
    store.succeed(&ctx.effect.effect_id, "worker", 1_800_000_000_100)?;
    assert_eq!(
        store
            .claim_next("worker", options())?
            .ok_or("missing followup")?
            .thread_id,
        "fresh"
    );
    assert!(
        service
            .jobs
            .lock()
            .values()
            .any(|j| j.run["id"] == "run:next" && j.resume.as_deref() == Some("t"))
    );
    Ok(())
}

#[tokio::test]
async fn queue_steer_waits_for_matching_codex_receipt_and_reuses_the_active_turn() -> TestResult {
    let (dir, sink) = fixture()?;
    let program = programs::Program {
        driver: "codex",
        path: PathBuf::new(),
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
        programs::Programs::from([("work".into(), program)]),
    )?;
    let commit = dispatch(&sink, "queue", "work")?;
    assert!(
        commit
            .events
            .iter()
            .any(|row| row.event.event_type == "provider-thread.updated"
                && row.event.payload["driver"] == "codex"
                && row.event.payload["providerInstanceId"] == "work")
    );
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
        .ok_or("no start")?;
    let job = service
        .jobs
        .lock()
        .get(&row.effect_id)
        .cloned()
        .ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let send = |id: &str, ty: &str, fields: Value| {
        sink.decide_and_commit(CommandEnvelope {
            command_id: id.into(),
            thread_id: "queue".into(),
            command: OrchestrationCommand {
                command_type: ty.into(),
                fields: fields.as_object().cloned().unwrap_or_default(),
            },
            occurred_at: "2026-12-01T01:03:00Z".into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })
    };
    let stale = send(
        "stale-steer",
        "message.dispatch",
        json!({"messageId":"stale","text":"redirect","attachments":[],"dispatchMode":{"type":"steer_active","targetRunId":"wrong"}}),
    );
    assert!(stale.is_err());
    let queued = send(
        "queued",
        "message.dispatch",
        json!({
            "messageId":"steer-input","text":"redirect","attachments":[],
            "modelSelection":{"instanceId":"work","model":"test-model"},
            "dispatchMode":{"type":"steer_active","targetRunId":"run:message.dispatch-queue"}
        }),
    )?;
    let target = "run:message.dispatch-queue";
    assert!(
        queued
            .events
            .iter()
            .any(|e| e.event.event_type == "run.created"
                && e.event.payload["steerWhenReadyRunId"] == target)
    );
    let promote = || {
        send(
            "steer",
            "queued-message.promote-to-steer",
            json!({
                "queuedRunId":"run:queued","targetRunId":target
            }),
        )
    };
    let deferred = promote()?;
    assert!(deferred.committed);
    assert_eq!(deferred.events.len(), 1);
    assert_eq!(deferred.events[0].event.payload["status"], "queued");
    assert_eq!(
        deferred.events[0].event.payload["steerWhenReadyRunId"],
        target
    );
    assert!(!promote()?.committed);
    assert!(service.can_steer("queue", target));
    let writer = sink.clone();
    let active = job.clone();
    let observed = sink.clone().with_async_observer(Arc::new(move |commit| {
        if !commit
            .events
            .iter()
            .any(|e| e.event.event_type == "run.updated" && e.event.payload["status"] == "running")
        {
            return;
        }
        let ready = writer.decide_and_commit(CommandEnvelope {
            command_id: "ready".into(),
            thread_id: "queue".into(),
            command: OrchestrationCommand {
                command_type: "queued-message.promote-to-steer".into(),
                fields: json!({"queuedRunId":"run:queued","targetRunId":target,"whenReady":true})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            },
            occurred_at: "2026-12-01T01:03:01Z".into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        });
        assert!(ready.is_ok_and(|receipt| receipt.committed));
        active.steering.wake();
    }));
    let mut state = events::Turn::new(&observed, &ctx, &job);
    let frames = br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"id":3,"result":{"turn":{"id":"a"}}}
{"id":4,"result":{"turnId":"a"}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}
"#;
    let mut sent = Vec::new();
    codex::session(
        &JsonRpcRouter::default(),
        &job,
        &mut state,
        &mut sent,
        &frames[..],
    )
    .await?;
    let req: Value = serde_json::from_str(
        std::str::from_utf8(&sent)?
            .lines()
            .last()
            .ok_or("missing steer")?,
    )?;
    assert_eq!(req["method"], "turn/steer");
    assert_eq!(req["params"]["expectedTurnId"], "a");
    assert_eq!(req["params"]["input"][0]["text"], "redirect");
    let rows = store.list_rows()?;
    let steer = rows
        .iter()
        .find(|r| r.effect_type == OutboxEffectType::ProviderTurnSteer)
        .ok_or("no steer effect")?;
    assert_eq!(steer.attempt_count, 1);
    assert_eq!(steer.status, OutboxStatus::Succeeded);
    for id in ["queued-1", "queued-2"] {
        send(
            id,
            "message.dispatch",
            json!({
                "messageId":id,"text":"next","attachments":[],
                "modelSelection":{"instanceId":"work","model":"test-model"},
                "dispatchMode":{"type":"queue_after_active"}
            }),
        )?;
    }
    state.publish("completed", None).await?;
    let released = send(
        "resume",
        "queued-run.start",
        json!({"runId":"run:queued-2"}),
    )?;
    service.submit(&released, &dir.0)?;
    let pending = service
        .jobs
        .lock()
        .get("eff:resume:0")
        .cloned()
        .ok_or("missing queued turn")?;
    assert_eq!(pending.resume.as_deref(), Some("t"));
    assert_eq!(pending.run["id"], "run:queued-2");
    assert_eq!(pending.text, "next");
    store.succeed(&ctx.effect.effect_id, "worker", 1_800_000_000_100)?;
    let claimed = store
        .claim_next(
            "next-worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_100,
                ..Default::default()
            },
        )?
        .ok_or("no queued start")?;
    assert_eq!(claimed.payload["runId"], "run:queued-2");
    Ok(())
}
