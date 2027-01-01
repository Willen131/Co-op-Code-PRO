use super::*;

fn question(
    db: &Connection,
    id: &str,
    run: Option<&str>,
    capability: &str,
) -> rusqlite::Result<()> {
    let node = if id.starts_with("direct-approval:") {
        format!("direct-node:{id}")
    } else {
        format!("node:{id}")
    };
    db.execute("INSERT INTO orchestration_v2_projection_nodes
        (thread_id,node_id,run_id,root_node_id,kind,status,runtime_request_id,payload_json)
        VALUES ('t',?3,?2,'root','user_input_request','waiting',?1,
            json_object('id',?3,'runId',?2,'kind','user_input_request','status','waiting','runtimeRequestId',?1))",(id,run,&node))?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_runtime_requests VALUES
        (?1,'t',?3,NULL,'user_input','pending','now',NULL,
        json_object('id',?1,'nodeId',?3,'createdAt','now','kind','user_input',
            'status','pending','responseCapability',json_object('type',?2)))",
        (id, capability, &node),
    )?;
    db.execute("INSERT INTO orchestration_v2_projection_turn_items
        (thread_id,turn_item_id,run_id,node_id,ordinal,type,status,updated_at,payload_json)
        SELECT 't','i:'||?1,?2,?3,ord,'user_input_request','waiting','now',
          json_object('id','i:'||?1,'runId',?2,'nodeId',?3,'threadId','t','ordinal',ord,
            'type','user_input_request','status','waiting','requestId',?1)
        FROM (SELECT coalesce(max(ordinal),0)+1 ord FROM orchestration_v2_projection_turn_items WHERE thread_id='t')",(id,run,&node))?;
    Ok(())
}

fn check(kernel: &SqliteKernel, id: &str, expired: bool) -> TestResult {
    let state=kernel.read(|db| Ok(db.query_row(
        "SELECT q.status,n.status,i.status,q.resolved_at IS NOT NULL AND q.resolved_at=n.completed_at
          AND q.resolved_at=json_extract(i.payload_json,'$.completedAt')
          AND q.resolved_at=json_extract(q.payload_json,'$.resolvedAt')
         FROM orchestration_v2_projection_runtime_requests q
         JOIN orchestration_v2_projection_nodes n ON n.node_id=q.node_id
         JOIN orchestration_v2_projection_turn_items i ON i.node_id=q.node_id
         WHERE q.runtime_request_id=?1",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,bool>(3)?)))?))?;
    let (request, card) = if expired {
        ("expired", "cancelled")
    } else {
        ("pending", "waiting")
    };
    assert_eq!(
        state,
        (request.into(), card.into(), card.into(), expired),
        "{id}"
    );
    Ok(())
}

#[test]
fn request_only_orphans_recover_on_boot_lazy_sweep_and_stop() -> TestResult {
    for mode in ["boot", "lazy", "sweep", "stop"] {
        let dir = TempDb::new(mode);
        let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(kernel.clone());
        sink.decide_and_commit(create_thread_cmd("create", "t"))?;
        kernel.submit_write(move |tx| {
            tx.execute_batch("INSERT INTO orchestration_v2_projection_runs VALUES
                ('old','t',1,'codex',NULL,'completed','then','now','{\"id\":\"old\",\"status\":\"completed\"}','codex')")?;
            question(tx,"live",Some("old"),"live")?;
            question(tx,"missing",Some("gone"),"local_approval")?;
            question(tx,"runless",None,"live")?;
            tx.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,
                '$.modelSelection.model','gemini-direct') WHERE thread_id='t'",[])?;
            question(tx,"direct-approval:external",None,"local_approval")?;
            question(tx,"later",Some("old"),"message")?;
            if matches!(mode,"lazy"|"sweep") {
                tx.execute_batch("DROP INDEX idx_v2_recovery_runs")?;
            }
            Ok(())
        })?;
        if mode == "boot" {
            kernel.read(|db| {
                for local in [true, false] {
                    let query = super::super::requests::orphan_threads(local).replace("?1", "'t'");
                    assert_zero_scan("orphan requests", &explain_plan(db, &query)?);
                }
                Ok(())
            })?;
        }
        if mode == "stop" {
            sink.decide_and_commit(cmd("stop", "t", "thread.stop", json!({})))?;
        } else {
            let boot = EventSink::prepare_boot_recovery(&kernel)?;
            if mode != "boot" {
                assert_eq!(boot.mode(), BootRecoveryMode::DeferredWatermark);
                check(&kernel, "live", false)?;
                if mode == "lazy" {
                    sink.ensure_threads_settled(&["t".to_owned()])?;
                    check(&kernel, "live", true)?;
                }
                boot.run_deferred_sweep_now()?;
            } else {
                assert_eq!(boot.mode(), BootRecoveryMode::SynchronousIndexed);
            }
        }
        check(&kernel, "live", true)?;
        check(&kernel, "missing", true)?;
        check(&kernel, "runless", true)?;
        check(&kernel, "direct-approval:external", false)?;
        check(&kernel, "later", false)?;
        kernel.shutdown()?;
    }
    Ok(())
}

#[test]
fn only_new_user_messages_supersede_historical_async_questions() -> TestResult {
    let dir = TempDb::new("async");
    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let sink = EventSink::new(kernel.clone());
    sink.decide_and_commit(create_thread_cmd("create", "t"))?;
    sink.decide_and_commit(dispatch_cmd("first", "t", "start"))?;
    kernel.submit_write(|tx| {
        question(tx, "history", Some("run:first"), "message")?;
        question(tx, "blocking", Some("run:first"), "live")?;
        Ok(())
    })?;
    sink.decide_and_commit(cmd(
        "end",
        "t",
        "provider.start-failed",
        json!({"runId":"run:first","failure":"unavailable"}),
    ))?;
    check(&kernel, "history", false)?;
    check(&kernel, "blocking", true)?;
    sink.decide_and_commit(dispatch_cmd("answer", "t", "async-answer:other"))?;
    kernel.submit_write(|tx| {
        question(tx, "current", Some("run:answer"), "message")?;
        Ok(())
    })?;
    for (id, author) in [("notice", "agent"), ("ordinary", "user")] {
        sink.decide_and_commit(cmd(
            id,
            "t",
            "message.dispatch",
            json!({
                "messageId":id,"text":"continue","createdBy":author,
                "modelSelection":{"instanceId":"codex","model":"gpt-5"},
                "dispatchMode":{"type":"queue_after_active"}
            }),
        ))?;
        check(&kernel, "history", author == "user")?;
        check(&kernel, "current", false)?;
    }
    kernel.shutdown()?;
    Ok(())
}

fn delegate(id: &str, parent: &str, run: &str, node: &str, wake: &str) -> CommandEnvelope {
    cmd(
        id,
        parent,
        "delegated_task.request",
        json!({
            "parentRunId":run,"parentNodeId":node,"task":"review","completionWake":wake,
            "modelSelection":{"instanceId":"codex","model":"gpt-5"},
            "runtimeMode":"approval-required","interactionMode":"default","approvalDelegation":"parent"
        }),
    )
}

#[test]
fn quiet_completion_publishes_lineage_and_results_without_reservations() -> TestResult {
    for (run, wake, model) in [
        ("run:first", "never", "gpt-5"),
        ("direct-run:abc", "always", "gpt-5"),
        ("run:first", "always", "gemini-direct"),
        ("run:first", "always", "gpt-5"),
    ] {
        let dir = TempDb::new("quiet");
        let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(kernel.clone());
        sink.decide_and_commit(create_thread_cmd("create", "t"))?;
        let mut start = dispatch_cmd("first", "t", "start");
        start.command.fields.insert("runId".into(), json!(run));
        sink.decide_and_commit(start)?;
        kernel.submit_write(move |tx|{
            tx.execute("UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.modelSelection.model',?1)
                WHERE thread_id='t'",[model])?;
            Ok(())
        })?;
        let quiet = wake == "never" || run.starts_with("direct-run:") || model == "gemini-direct";
        let launch = sink.decide_and_commit(delegate("child", "t", run, "node:first", wake))?;
        let task = &launch
            .events
            .iter()
            .find(|e| e.event.event_type == "subagent.updated")
            .ok_or("missing task")?
            .event
            .payload;
        if quiet {
            assert_eq!(task["approvalDelegation"], "user");
        }
        let child = task["childThreadId"].as_str().ok_or("missing child")?;
        kernel.submit_write(|tx| {
            tx.execute("INSERT INTO orchestration_v2_projection_runtime_requests
                VALUES ('question','thread:delegated-task:child','node:child',NULL,'user_input','pending','now',NULL,
                json_object('id','question','nodeId','node:child','createdAt','now','kind','user_input',
                'status','pending','responseCapability',json_object('type','live')))",[])?;
            Ok(())
        })?;
        if quiet {
            let attempted=sink.decide_and_commit(cmd("request-wake:question","t","message.dispatch",json!({
                "messageId":"request-wake:question","createdBy":"agent","creationSource":"server",
                "senderThreadId":child,"text":"check input","dispatchMode":{"type":"queue_after_active"}
            })));
            assert!(
                matches!(attempted,Err(coop_sqlite::SqliteError::WriteRejected{reason}) if reason=="child request no longer needs a parent wake")
            );
        }
        let end = sink.decide_and_commit(cmd(
            "fail",
            child,
            "provider.start-failed",
            json!({"runId":"run:child","failure":"failed to start"}),
        ))?;
        for kind in [
            "node.updated",
            "turn-item.updated",
            "subagent.updated",
            "thread.metadata-updated",
        ] {
            let event = &end
                .events
                .iter()
                .find(|e| e.stream_id == "t" && e.event.event_type == kind)
                .ok_or_else(|| format!("missing {kind}"))?
                .event;
            if kind != "thread.metadata-updated" {
                assert_eq!(event.payload["status"], "failed");
            }
            if kind == "subagent.updated" {
                let expected = if quiet { "disposed" } else { "claimed" };
                assert_eq!(
                    event.payload["completionDelivery"],
                    json!({"state":expected,"observedByRunId":null})
                );
            }
        }
        let delivery = kernel.read(|db| {
            Ok(db.query_row(
                "SELECT json_extract(payload_json,'$.delegatedCompletion.delivery.messageId')
            FROM orchestration_v2_projection_runs WHERE thread_id='t'",
                [],
                |r| r.get::<_, Option<String>>(0),
            )?)
        })?;
        assert_eq!(delivery.is_none(), quiet);
        if let Some(message) = delivery {
            sink.decide_and_commit(cmd(
                "silence",
                "t",
                "delegated_task.wake-policy",
                json!({
                    "taskId":task["id"],"completionWake":"never"
                }),
            ))?;
            assert!(sink.decide_and_commit(cmd("stale","t","message.dispatch",json!({
                "messageId":message,"reservedWake":true,"dispatchMode":{"type":"queue_after_active"}
            }))).is_err());
        }
        kernel.shutdown()?;
    }
    Ok(())
}

#[test]
fn stopping_a_subtree_cancels_queued_descendants_and_preserves_siblings() -> TestResult {
    for single in [true, false] {
        let dir = TempDb::new("subtree");
        let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(kernel.clone());
        sink.decide_and_commit(create_thread_cmd("create", "t"))?;
        sink.decide_and_commit(dispatch_cmd("first", "t", "start"))?;
        for id in ["child", "sibling"] {
            sink.decide_and_commit(delegate(id, "t", "run:first", "node:first", "always"))?;
        }
        let child = "thread:delegated-task:child";
        for id in ["grand", "preparing"] {
            let mut spawn = delegate(id, child, "run:child", "node:child", "always");
            if id == "preparing" {
                spawn
                    .command
                    .fields
                    .insert("workspaceStrategy".into(), json!({"type":"root"}));
            }
            sink.decide_and_commit(spawn)?;
        }
        let grand = "thread:delegated-task:grand";
        sink.decide_and_commit(cmd(
            "queued",
            grand,
            "message.dispatch",
            json!({
                "messageId":"queue","text":"later","dispatchMode":{"type":"queue_after_active"}
            }),
        ))?;
        kernel.submit_write(|tx|{
            for (id,status) in [("run:child","running"),("run:grand","waiting")]{
                tx.execute("UPDATE orchestration_v2_projection_runs SET status=?2,payload_json=json_set(payload_json,'$.status',?2)
                    WHERE run_id=?1",(id,status))?;
            }
            Ok(())
        })?;
        let stop = if single {
            cmd(
                "stop",
                "t",
                "subagent.stop",
                json!({"runId":"run:first","subagentId":"node:delegated-task:child"}),
            )
        } else {
            cmd(
                "stop",
                "t",
                "thread.stop",
                json!({"stopDelegatedTasks":true}),
            )
        };
        let result = sink.decide_and_commit(stop.clone())?;
        assert!(!sink.decide_and_commit(stop)?.committed);
        assert!(
            result
                .interrupted_runs
                .contains(&(grand.to_owned(), "run:grand".to_owned()))
        );
        assert_eq!(
            result.cancelled_effect_ids.len(),
            if single { 2 } else { 4 }
        );
        kernel.read(move |db|{
            for (id,status) in [("run:first",if single {"starting"}else{"interrupted"}),
                ("run:sibling",if single {"starting"}else{"interrupted"}),("run:child","interrupted"),
                ("run:preparing","interrupted"),("run:grand","interrupted"),("run:queued","cancelled")] {
                let current:String=db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE run_id=?1
                    AND json_extract(payload_json,'$.delegatedCompletion.delivery') IS NULL",[id],|r|r.get(0))?;
                assert_eq!(current,status,"{id}");
            }
            let remain:usize=db.query_row("SELECT count(*) FROM orchestration_v2_effect_outbox WHERE effect_type='provider-turn.start'
                AND status IN ('pending','running')",[],|r|r.get(0))?;
            assert_eq!(remain,if single {2}else{0});
            let disposed:usize=db.query_row("SELECT count(*) FROM orchestration_v2_projection_subagents
                WHERE completion_delivery_state='disposed' AND status IN ('cancelled','interrupted')",[],|r|r.get(0))?;
            assert_eq!(disposed,if single {3}else{4});
            Ok(())
        })?;
        kernel.shutdown()?;
    }
    Ok(())
}

#[tokio::test]
async fn terminal_provider_batch_cannot_leave_a_new_live_request_pending() -> TestResult {
    use coop_contracts::{EventBase, OrchestrationDomainEvent};
    let dir = TempDb::new("final-batch");
    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let sink = EventSink::new(kernel.clone());
    sink.decide_and_commit(create_thread_cmd("create", "t"))?;
    let start = sink.decide_and_commit(dispatch_cmd("first", "t", "start"))?;
    let mut run = start
        .events
        .iter()
        .find(|e| e.event.event_type == "run.created")
        .ok_or("missing run")?
        .event
        .payload
        .clone();
    kernel.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET status='running',
            payload_json=json_set(payload_json,'$.status','running') WHERE run_id='run:first'",
            [],
        )?;
        Ok(())
    })?;
    let now = "2026-12-25T10:01:00.000Z";
    run["status"] = json!("completed");
    run["completedAt"] = json!(now);
    let events=[
        ("node.updated",json!({"id":"node:last","runId":"run:first","threadId":"t","kind":"user_input_request",
            "rootNodeId":"node:first","runtimeRequestId":"last","status":"waiting"})),
        ("runtime-request.updated",json!({"id":"last","nodeId":"node:last","kind":"user_input",
            "responseCapability":{"type":"live","providerSessionId":"session"},"createdAt":now,"status":"pending"})),
        ("turn-item.updated",json!({"id":"item:last","nodeId":"node:last","threadId":"t","runId":"run:first",
            "requestId":"last","type":"user_input_request","ordinal":10,"status":"waiting"})),
        ("run.updated",run),
    ].into_iter().enumerate().map(|(index,(kind,payload))|OrchestrationDomainEvent {
        base:EventBase{id:format!("final:{index}"),thread_id:"t".into(),run_id:Some("run:first".into()),
            node_id:Some(if kind=="run.updated"{"node:first"}else{"node:last"}.into()),driver:Some("codex".into()),
            provider_instance_id:Some("codex".into()),raw_event_id:None,occurred_at:now.into()},
        event_type:kind.into(),payload,
    }).collect();
    let result = sink
        .commit_command(crate::CommitCommandInput {
            command_id: "final".into(),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: "t".into(),
            actor_kind: "provider".into(),
            occurred_at: now.into(),
            events,
            effects: vec![],
            barrier_threads: vec![],
            cancel_outbox: None,
        })
        .await?;
    assert!(
        result
            .events
            .iter()
            .any(|e| e.event.event_type == "runtime-request.updated"
                && e.event.payload["status"] == "expired")
    );
    check(&kernel, "last", true)?;
    kernel.shutdown()?;
    Ok(())
}
