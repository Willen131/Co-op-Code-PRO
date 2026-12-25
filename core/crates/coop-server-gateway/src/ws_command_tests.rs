use super::*;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> TestResult<Self> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("shell-{}", random_hex(12)));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn open(&self) -> TestResult<ShellStore> {
        let kernel = SqliteKernel::open(&self.0.join("test.sqlite"))?;
        let store = ShellStore::new(Arc::new(kernel), self.0.clone());
        store.allow_unattached_runs();
        Ok(store)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn create() -> Value {
    json!({"type":"thread.create","commandId":"create","projectId":"p","threadId":"t","title":"Test"})
}

fn message() -> Value {
    json!({"type":"message.dispatch","commandId":"send","threadId":"t","messageId":"m",
           "text":"hello","attachments":[],"dispatchMode":{"type":"start_immediately"}})
}

#[test]
fn compact_stop_holds_queue_and_settles_a_claim_without_a_handle() -> TestResult {
    let fixture = Fixture::new()?;
    let store = queued_pair(&fixture)?;
    store.sqlite.submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_runs SET status='running',
            payload_json=json_set(payload_json,'$.status','running') WHERE run_id='run:send';
            UPDATE orchestration_v2_effect_outbox SET status='running',attempt_count=1,lease_owner='gone'
            WHERE effect_type='provider-turn.start';")?;
        Ok(())
    })?;
    let mut stop = json!({"type":"run.interrupt","threadId":"t","runId":"run:stale","commandId":"stop","holdQueue":true});
    assert!(store.dispatch_command(&stop).is_err());
    stop["runId"] = json!("run:send");
    let receipt = store.dispatch_command(&stop)?;
    assert_eq!(store.dispatch_command(&stop)?, receipt);
    let p = store.thread_projection("t")?;
    assert_eq!(p["runs"][0]["status"], "interrupted");
    assert_eq!(p["runs"][1]["queueHeld"], true);
    assert_eq!(store.sqlite.read(|db|Ok(db.query_row("SELECT count(*) FROM orchestration_v2_effect_outbox WHERE status='cancelled' AND lease_owner IS NULL",[],|r|r.get::<_,i64>(0))?))?,1);
    Ok(())
}

#[test]
fn compact_idle_message_keeps_its_trigger() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create())?;
    let mut msg = message();
    msg["idleCompaction"] = json!("onReturn");
    assert!(store.dispatch_command(&msg).is_err());
    msg["text"] = json!("/compact");
    store.dispatch_command(&msg)?;
    assert_eq!(
        store.thread_projection("t")?["messages"][0]["idleCompaction"],
        "onReturn"
    );
    assert_eq!(EventSink::recover_orphaned_runs(&store.sqlite)?, 1);
    assert_eq!(EventSink::recover_orphaned_runs(&store.sqlite)?, 0);
    let recovered = store.thread_projection("t")?;
    assert_eq!(recovered["runs"][0]["status"], "interrupted");
    assert_eq!(recovered["attempts"][0]["status"], "interrupted");
    assert_eq!(recovered["messages"][0]["text"], "/compact");
    Ok(())
}

fn queued_pair(fixture: &Fixture) -> TestResult<ShellStore> {
    let store = fixture.open()?;
    store.dispatch_command(&create())?;
    store.dispatch_command(&message())?;
    for id in ["a", "b"] {
        let mut next = message();
        next["commandId"] = json!(id);
        next["messageId"] = json!(id);
        next["dispatchMode"]["type"] = json!("queue_after_active");
        store.dispatch_command(&next)?;
    }
    Ok(store)
}

#[test]
fn queue_steer_waits_for_its_target_and_survives_a_cancelled_launch() -> TestResult {
    let fixture = Fixture::new()?;
    let store = queued_pair(&fixture)?;
    let promote = json!({"type":"queued-message.promote-to-steer","commandId":"steer",
                        "threadId":"t","queuedRunId":"run:a","targetRunId":"run:send"});
    assert!(store.dispatch_command(&promote).is_err());
    let cmd = command::decode(&promote, "2026-12-22T00:00:00Z")?;
    store.sink.decide_and_commit(cmd)?;
    store.promote_ready_steers("t", "run:send");
    assert_eq!(store.thread_projection("t")?["runs"][1]["status"], "queued");
    store.force_stop(&json!({"threadId":"t"}))?;
    store.promote_ready_steers("t", "run:send");
    let pending: i64 = store.sqlite.read(|db|Ok(db.query_row(
        "SELECT count(*) FROM orchestration_v2_effect_outbox WHERE effect_type='provider-turn.steer'",
        [],|row|row.get(0))?))?;
    assert_eq!(pending, 0);
    store.dispatch_command(&json!({"type":"queue.resume","commandId":"resume","threadId":"t"}))?;
    let projection = store.thread_projection("t")?;
    assert_eq!(projection["runs"][1]["status"], "starting");
    assert!(projection["runs"][1].get("steerWhenReadyRunId").is_none());
    Ok(())
}

#[test]
fn queue_completion_racing_manual_start_claims_only_one_run() -> TestResult {
    let fixture = Fixture::new()?;
    let store = Arc::new(queued_pair(&fixture)?);
    store.sqlite.submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_runs SET status='completed',
           completed_at='2026-12-22T00:00:00Z',payload_json=json_set(payload_json,'$.status','completed')
           WHERE run_id='run:send';
           UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.queueHeld',json('true'))
           WHERE status='queued';")?;
        Ok(())
    })?;
    store.start_after_completion("t", "run:send");
    assert_eq!(store.thread_projection("t")?["runs"][1]["status"], "queued");
    store.sqlite.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,
            '$.queueHeld',json('false')) WHERE status='queued'",
        )?;
        Ok(())
    })?;
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            let _guard = store.mutations.lock();
            store.start_after_completion("t", "run:send");
        });
        barrier.wait();
        let _=store.dispatch_command(&json!({"type":"queued-run.start","threadId":"t","commandId":"select-b","runId":"run:b"}));
    });
    store.start_after_completion("t", "run:send");
    let starts:i64=store.sqlite.read(|db|Ok(db.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_effect_outbox o
           JOIN orchestration_v2_projection_runs r ON r.run_id=json_extract(o.payload_json,'$.runId')
           WHERE o.effect_type='provider-turn.start' AND r.status='starting' AND r.run_id IN ('run:a','run:b')",
        [],|r|r.get(0))?))?;
    assert_eq!(starts, 1);
    Ok(())
}

#[test]
fn queue_preparation_failure_retry_and_release_are_durable() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.sqlite.submit_write(|tx| {
        tx.execute("INSERT INTO projection_projects (project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES ('p','project','project-root','[]','now','now')",[])?;
        Ok(())
    })?;
    store.dispatch_command(&create())?;
    let mut initial = message();
    initial["dispatchMode"] = json!({"type":"defer_start","workspaceStrategy":{"type":"root"}});
    store.dispatch_command(&initial)?;
    let op = |ty: &str| json!({"type":ty,"threadId":"t","runId":"run:send","commandId":ty});
    let mut progress = op("prepared-run.progress");
    progress["phase"] = json!("invalid");
    assert!(store.dispatch_command(&progress).is_err());
    progress["phase"] = json!("setup");
    store.dispatch_command(&progress)?;
    assert_eq!(
        store.thread_projection("t")?["turnItems"][1]["title"],
        "Starting setup script"
    );
    let mut fail = op("prepared-run.fail");
    fail["failure"] =
        json!({"class":"provider_error","code":null,"retryable":true,"message":"setup failed"});
    store.dispatch_command(&fail)?;
    assert!(store.dispatch_command(&op("prepared-run.release")).is_err());
    drop(store);
    let store = fixture.open()?;
    store.dispatch_command(&op("prepared-run.retry"))?;
    let preparing = store.thread_projection("t")?;
    assert_eq!(preparing["runs"][0]["status"], "preparing");
    assert_eq!(preparing["turnItems"][2]["status"], "cancelled");
    assert!(preparing["turnItems"][1].get("output").is_none());
    let release = op("prepared-run.release");
    let receipt = store.dispatch_command(&release)?;
    assert_eq!(store.dispatch_command(&release)?, receipt);
    assert_eq!(
        store.thread_projection("t")?["runs"][0]["status"],
        "starting"
    );
    let rows: i64 = store.sqlite.read(|db| Ok(db.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_effect_outbox o
          JOIN orchestration_v2_projection_checkpoint_scopes c ON c.run_id=json_extract(o.payload_json,'$.runId')
          JOIN orchestration_v2_projection_nodes n ON n.node_id=c.node_id AND c.scope_id=n.checkpoint_scope_id
          WHERE o.effect_type='provider-turn.start' AND json_extract(c.payload_json,'$.cwd')='project-root'",
        [], |r|r.get(0))?))?;
    assert_eq!(rows, 1);
    Ok(())
}

#[test]
fn queue_start_and_resume_commit_one_attempt_and_one_effect_per_selection() -> TestResult {
    let fixture = Fixture::new()?;
    let store = queued_pair(&fixture)?;
    let start =
        json!({"type":"queued-run.start","threadId":"t","commandId":"start-b","runId":"run:b"});
    assert!(store.dispatch_command(&start).is_err());
    store.dispatch_command(&json!({"type":"thread.stop","commandId":"stop","threadId":"t"}))?;
    let receipt = store.dispatch_command(&start)?;
    drop(store);
    let store = fixture.open()?;
    assert_eq!(store.dispatch_command(&start)?, receipt);
    let projection = store.thread_projection("t")?;
    assert_eq!(projection["runs"][1]["status"], "queued");
    assert_eq!(projection["runs"][2]["status"], "starting");
    let started = projection["messages"]
        .as_array()
        .and_then(|m| m.iter().find(|row| row["id"] == "b"))
        .ok_or("missing b")?;
    assert_eq!(started["nodeId"], projection["runs"][2]["rootNodeId"]);
    assert_eq!(projection["turnItems"][2]["inputIntent"], "turn_start");
    store.dispatch_command(&json!({"type":"thread.stop","commandId":"stop-b","threadId":"t"}))?;
    store.dispatch_command(&json!({"type":"queue.resume","commandId":"resume","threadId":"t"}))?;
    let claims: i64 = store.sqlite.read(|db| Ok(db.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_effect_outbox o
        JOIN orchestration_v2_projection_runs r ON json_extract(o.payload_json,'$.runId')=r.run_id
        JOIN orchestration_v2_projection_run_attempts a ON a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
        JOIN orchestration_v2_projection_messages m ON m.message_id=json_extract(o.payload_json,'$.messageId')
        WHERE o.command_id IN ('start-b','resume') AND r.provider_thread_id=a.provider_thread_id
        AND a.root_node_id=m.node_id AND m.run_id=r.run_id", [], |r| r.get(0))?))?;
    assert_eq!(claims, 2);
    assert_eq!(
        store.thread_projection("t")?["runs"][1]["status"],
        "starting"
    );
    Ok(())
}

#[test]
fn queued_edit_updates_both_records_or_neither() -> TestResult {
    let fixture = Fixture::new()?;
    let store = queued_pair(&fixture)?;
    let edit = json!({"type":"queued-run.edit","threadId":"t","commandId":"edit",
        "runId":"run:a","text":" revised ","attachments":[]});
    let before = store.thread_projection("t")?;
    let seq = store.current_sequence();
    let mut rx = store.subscribe_thread("t");
    store.sqlite.submit_write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_edit BEFORE UPDATE ON orchestration_v2_projection_turn_items
            BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
        )?;
        Ok(())
    })?;
    assert!(store.dispatch_command(&edit).is_err());
    assert_eq!(store.thread_projection("t")?, before);
    assert_eq!(store.current_sequence(), seq);
    assert!(rx.try_recv().is_err());
    store.sqlite.submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER fail_edit")?;
        Ok(())
    })?;
    let receipt = store.dispatch_command(&edit)?;
    assert_eq!(store.dispatch_command(&edit)?, receipt);
    for ty in ["message.updated", "turn-item.updated"] {
        let event = &rx.try_recv()?.event;
        assert_eq!(event.event_type, ty);
        assert_eq!(event.base.run_id.as_deref(), Some("run:a"));
    }
    assert!(rx.try_recv().is_err());
    drop(store);
    let store = fixture.open()?;
    let after = store.thread_projection("t")?;
    for key in ["messages", "turnItems"] {
        let row = after[key]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["runId"] == "run:a"))
            .ok_or("missing edited row")?;
        assert_eq!(row["text"], " revised ");
        assert_eq!(row["attachments"], json!([]));
    }
    assert_eq!(before["runs"], after["runs"]);
    let text = store.sqlite.read(|db| {
        Ok(db.query_row(
            "SELECT search_text FROM orchestration_v2_projection_messages WHERE message_id='a'",
            [],
            |r| r.get::<_, String>(0),
        )?)
    })?;
    assert_eq!(text, " revised ");
    store.dispatch_command(&json!({"type":"queued-run.cancel","runId":"run:a",
        "commandId":"cancel-a","threadId":"t"}))?;
    assert_eq!(store.dispatch_command(&edit)?, receipt);
    let mut stale = edit;
    stale["commandId"] = json!("stale");
    assert!(store.dispatch_command(&stale).is_err());
    Ok(())
}

#[test]
fn queued_reorder_keeps_ordinals_holds_and_effects() -> TestResult {
    let fixture = Fixture::new()?;
    let store = queued_pair(&fixture)?;
    store.sqlite.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,
            '$.queueHeld',json('true')) WHERE run_id='run:b'",
            [],
        )?;
        Ok(())
    })?;
    let move_b = json!({"type":"queued-run.reorder","threadId":"t","commandId":"move",
        "runId":"run:b","beforeRunId":"run:a"});
    let mut rx = store.subscribe_thread("t");
    let before = store.thread_projection("t")?;
    store.sqlite.submit_write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_move BEFORE UPDATE ON orchestration_v2_projection_runs
            WHEN NEW.run_id='run:a' BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
        )?;
        Ok(())
    })?;
    assert!(store.dispatch_command(&move_b).is_err());
    assert_eq!(before, store.thread_projection("t")?);
    assert!(rx.try_recv().is_err());
    store.sqlite.submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER fail_move")?;
        Ok(())
    })?;
    let receipt = store.dispatch_command(&move_b)?;
    assert_eq!(store.dispatch_command(&move_b)?, receipt);
    for id in ["run:b", "run:a"] {
        let event = &rx.try_recv()?.event;
        assert_eq!(event.event_type, "run.updated");
        assert_eq!(event.base.run_id.as_deref(), Some(id));
        assert_eq!(event.payload["id"], id);
    }
    assert!(rx.try_recv().is_err());
    let runs = &store.thread_projection("t")?["runs"];
    assert_eq!(runs[1]["queuePosition"], 2);
    assert_eq!(runs[2]["queuePosition"], 1);
    assert_eq!(runs[2]["ordinal"], 3);
    assert_eq!(runs[2]["queueHeld"], true);
    let mut noop = move_b.clone();
    noop["commandId"] = json!("no-change");
    assert!(store.dispatch_command(&noop).is_err());
    let mut end = move_b;
    end["beforeRunId"] = Value::Null;
    end["commandId"] = json!("end");
    store.dispatch_command(&end)?;
    assert_eq!(store.thread_projection("t")?["runs"][2]["queuePosition"], 2);
    let count = store.sqlite.read(|db| {
        Ok(db.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_effect_outbox WHERE command_id IN ('move','end')",
        [], |r| r.get::<_, i64>(0))?)
    })?;
    assert_eq!(count, 0);
    Ok(())
}

#[test]
fn invalid_queue_commands_do_not_commit_or_release_holds() -> TestResult {
    let fixture = Fixture::new()?;
    let store = queued_pair(&fixture)?;
    store.dispatch_command(&json!({"type":"thread.stop","commandId":"stop","threadId":"t"}))?;
    store.sqlite.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(
            payload_json,'$.queueHeld',json('true')) WHERE status='queued';
            UPDATE orchestration_v2_projection_messages SET payload_json=json_set(
            payload_json,'$.context.guest',json('{}')) WHERE message_id='a';
            UPDATE orchestration_v2_projection_messages SET payload_json=json_set(
            payload_json,'$.delegatedCompletion',json('{}')) WHERE message_id='b';",
        )?;
        Ok(())
    })?;
    let before = store.thread_projection("t")?;
    let seq = store.current_sequence();
    for mut op in [
        json!({"type":"queued-run.edit","runId":"run:a","text":"guest"}),
        json!({"type":"queued-run.edit","runId":"run:b","text":"automatic"}),
        json!({"type":"queued-run.edit","runId":"run:send","text":"stale"}),
        json!({"type":"queued-run.reorder","runId":"run:b","beforeRunId":"run:a"}),
        json!({"type":"queued-run.reorder","runId":"run:a","beforeRunId":"run:b"}),
        json!({"type":"queued-run.reorder","runId":"run:a","beforeRunId":"run:a"}),
        json!({"type":"queued-run.reorder","runId":"run:a","beforeRunId":"missing"}),
        json!({"type":"queued-run.reorder","runId":"run:a"}),
        json!({"type":"queued-run.start","runId":"run:a"}),
        json!({"type":"queue.resume"}),
    ] {
        op["commandId"] = json!("invalid");
        op["threadId"] = json!("t");
        assert!(store.dispatch_command(&op).is_err(), "{op}");
    }
    assert_eq!(store.current_sequence(), seq);
    assert_eq!(store.thread_projection("t")?, before);
    Ok(())
}

#[test]
fn queue_commands_enforce_read_only_and_preserve_message_metadata() -> TestResult {
    let fixture = Fixture::new()?;
    let store = queued_pair(&fixture)?;
    let edit = json!({"type":"queued-run.edit","runId":"run:a","commandId":"edit",
        "threadId":"t","text":"changed"});
    for (key, value) in [
        ("text", json!("   ")),
        ("text", json!(" /LoGoUt ")),
        ("text", json!("\u{feff} \u{feff}/logout")),
        ("context", json!({"guest":{}})),
        ("attachments", json!([{"id":"unowned"}])),
    ] {
        let mut invalid = edit.clone();
        invalid[key] = value;
        assert!(store.dispatch_command(&invalid).is_err());
    }
    store.dispatch_command(
        &json!({"type":"thread.tag.set","commandId":"lock","threadId":"t",
        "tag":"read-only","tagged":true}),
    )?;
    let seq = store.current_sequence();
    assert!(store.dispatch_command(&edit).is_err());
    assert!(
        store
            .dispatch_command(&json!({"type":"queued-run.reorder","runId":"run:a",
        "beforeRunId":null,"threadId":"t","commandId":"move"}))
            .is_err()
    );
    assert_eq!(store.current_sequence(), seq);
    Ok(())
}

#[path = "ws_command_activity_tests.rs"]
mod activity;

#[test]
fn force_stop_rejects_stale_run_and_cancels_only_the_live_start() -> TestResult {
    let fixture = Fixture::new()?;
    let shell = fixture.open()?;
    shell.dispatch_command(&create())?;
    shell.dispatch_command(&message())?;
    let current = shell.thread_projection("t")?["runs"][0]["id"].clone();
    let seq = shell.current_sequence();
    assert!(
        shell
            .force_stop(&json!({"threadId":"t","runId":"old"}))
            .is_err()
    );
    assert_eq!(seq, shell.current_sequence());
    let request = json!({"threadId":"t","runId":current});
    assert_eq!(shell.force_stop(&request)?["outcome"], "released");
    assert_eq!(
        shell.thread_projection("t")?["runs"][0]["status"],
        "interrupted"
    );
    assert!(shell.force_stop(&request).is_err());
    shell.sqlite.submit_write(|tx| {
        tx.execute_batch("INSERT INTO orchestration_v2_projection_provider_sessions(provider_session_id,thread_id,provider,status,updated_at,payload_json)
            VALUES ('s','t','codex','running','2026-01-01',json_object('id','s','status','running'));
            INSERT INTO orchestration_v2_projection_provider_threads(provider_thread_id,thread_id,provider,status,updated_at,payload_json,driver,provider_instance_id)
            VALUES ('pt','t','claudeAgent','active','2026-01-01',json_object('id','pt','status','active','appThreadId','t','providerSessionId','s','providerInstanceId','claudeAgent','driver','claudeAgent'),'claudeAgent','claudeAgent');
            INSERT INTO orchestration_v2_projection_subagents(subagent_id,thread_id,run_id,parent_node_id,provider,origin,status,updated_at,payload_json)
            SELECT 'wf','t',run_id,'n','claudeAgent','provider_native','running','2026-01-01',json_object('id','wf','threadId','t','runId',run_id,'parentNodeId','n','driver','claudeAgent','providerInstanceId','claudeAgent','origin','provider_native','status','running') FROM orchestration_v2_projection_runs WHERE thread_id='t';")?;
        Ok(())
    })?;
    assert_eq!(
        shell.force_stop(&json!({"threadId":"t"}))?["outcome"],
        "released"
    );
    let projection = shell.thread_projection("t")?;
    assert_eq!(projection["providerSessions"][0]["status"], "stopped");
    assert_eq!(projection["providerThreads"][0]["status"], "idle");
    assert_eq!(projection["subagents"][0]["status"], "cancelled");
    Ok(())
}

#[tokio::test]
async fn worker_updates_refresh_the_shell_once_per_commit() -> TestResult {
    use coop_server_runtime::CommitCommandInput;
    let fixture = Fixture::new()?;
    let store = Arc::new(fixture.open()?);
    store.dispatch_command(&create())?;
    let mut events = store.subscribe_thread("t");
    store.dispatch_command(&message())?;
    assert_eq!(events.try_recv()?.event.event_type,"provider-thread.updated");
    let mut run = events.try_recv()?.event.clone();
    assert_eq!(run.event_type, "run.created");
    run.base.id = "worker-started".into();
    run.event_type = "run.updated".into();
    run.payload["status"] = json!("running");
    let input = CommitCommandInput {
        command_id: "worker".into(),
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "t".into(),
        occurred_at: run.base.occurred_at.clone(),
        actor_kind: "provider".into(),
        events: vec![run],
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    };
    let mut updates = store.subscribe();
    let worker = store.worker_sink();
    let commit = worker.commit_command(input.clone()).await?;
    assert!(commit.committed);
    let update = updates.try_recv()?;
    assert_eq!(update["kind"], "thread.updated");
    assert_eq!(update["sequence"], commit.result_sequence.as_i64());
    assert_eq!(update["sequence"], store.current_sequence());
    assert!(!worker.commit_command(input).await?.committed);
    assert!(updates.try_recv().is_err());
    Ok(())
}

#[test]
fn dispatch_persists_and_replays_without_republishing() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create())?;
    let mut rx = store.subscribe();
    let mut thread_events = store.subscribe_thread("t");
    let result = store.dispatch_command(&message())?;
    let mut seen = Vec::new();
    while let Ok(event) = thread_events.try_recv() {
        seen.push(event.event.event_type.clone());
    }
    assert_eq!(
        seen,
        [
            "provider-thread.updated",
            "run.created",
            "run-attempt.created",
            "node.updated",
            "message.updated",
            "turn-item.updated"
        ]
    );
    let projection = store.thread_projection("t")?;
    assert_eq!(projection["messages"][0]["text"], "hello");
    assert_eq!(
        projection["runs"][0]["id"],
        projection["messages"][0]["runId"]
    );
    assert_eq!(projection["runs"][0]["ordinal"], 1);
    let update = rx.try_recv()?;
    assert_eq!(update["kind"], "thread.updated");
    assert_eq!(update["sequence"], result["sequence"]);
    drop(store);
    let reopened = fixture.open()?;
    let mut after = reopened.subscribe();
    assert_eq!(reopened.thread_projection("t")?, projection);
    assert_eq!(reopened.current_sequence(), result["sequence"]);
    assert_eq!(reopened.dispatch_command(&message())?, result);
    assert!(after.try_recv().is_err());
    let mut conflict = message();
    conflict["threadId"] = json!("other");
    assert!(reopened.dispatch_command(&conflict).is_err());
    assert!(
        reopened
            .dispatch_command(&json!({"type":"thread.pin","commandId":"send","threadId":"t"}))
            .is_err()
    );
    let counts = reopened.sqlite.read(|db| {
        Ok(db.query_row(
            "SELECT
        (SELECT COUNT(*) FROM orchestration_events WHERE command_id='send'),
        (SELECT COUNT(*) FROM orchestration_command_receipts WHERE command_id='send'),
        (SELECT COUNT(*) FROM orchestration_v2_effect_outbox WHERE command_id='send'
         AND effect_type='provider-turn.start' AND status='pending')",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )?)
    })?;
    assert_eq!(counts.0, 6);
    assert_eq!((counts.1, counts.2), (1, 1));
    Ok(())
}

#[test]
fn shell_watermark_and_thread_changes_survive_reopen() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.mutate_project(
        &json!({"type":"project.create","commandId":"project","projectId":"p",
        "title":"Projects","workspaceRoot":"."}),
    )?;
    store.sqlite.submit_write(|tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_metadata
            (projection_name,schema_version,last_sequence,updated_at)
            VALUES ('event-log-deleted-through',2,500,'2026-01-01T00:00:00Z')",
            [],
        )?;
        Ok(())
    })?;
    drop(store);
    let store = fixture.open()?;
    let project_seq = store.current_sequence();
    assert_eq!(project_seq, 500);
    let seq = store.dispatch_command(&create())?;
    assert!(seq["sequence"].as_u64().is_some_and(|v| v > project_seq));
    let mut rx = store.subscribe();
    for (kind, patch) in [
        (
            "thread.metadata.update",
            json!({"title":"Changed","branch":"main"}),
        ),
        ("thread.pin", json!({"orderKey":"a"})),
        ("thread.archive", json!({})),
    ] {
        let mut cmd = patch;
        cmd["type"] = json!(kind);
        cmd["threadId"] = json!("t");
        cmd["commandId"] = json!(kind);
        store.dispatch_command(&cmd)?;
        let event = rx.try_recv()?;
        assert_eq!(
            event["location"],
            if kind == "thread.archive" {
                "archive"
            } else {
                "active"
            }
        );
    }
    drop(store);
    let reopened = fixture.open()?;
    let thread = &reopened.thread_projection("t")?["thread"];
    assert_eq!(thread["title"], "Changed");
    assert_eq!(thread["branch"], "main");
    assert_eq!(thread["pinOrderKey"], "a");
    assert_eq!(thread["modelSelection"]["instanceId"], "codex");
    assert!(thread["archivedAt"].is_string());
    reopened.dispatch_command(
        &json!({"type":"thread.unarchive","threadId":"t","commandId":"restore"}),
    )?;
    assert!(reopened.thread_projection("t")?["thread"]["archivedAt"].is_null());
    let delete = json!({"type":"thread.delete","threadId":"t","commandId":"delete"});
    let mut deleted_events = reopened.subscribe_thread("t");
    let receipt = reopened.dispatch_command(&delete)?;
    assert_eq!(
        deleted_events.try_recv()?.event.event_type,
        "thread.deleted"
    );
    assert_eq!(reopened.dispatch_command(&delete)?, receipt);
    assert!(reopened.thread_projection("t").is_err());
    Ok(())
}

#[test]
fn launch_and_queue_preserve_turn_links_and_reject_duplicate_message_ids() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    let input = json!({"commandId":"launch","threadId":"t","projectId":"p","workspaceStrategy":{"type":"root"},
        "initialMessage":{"messageId":"m","text":"hello","attachments":[]}});
    let first = store.launch_thread(&input)?;
    assert_eq!(store.launch_thread(&input)?, first);
    let projection = &first["projection"];
    assert_eq!(projection["messages"][0]["id"], "m");
    assert_eq!(
        projection["runs"][0]["activeAttemptId"],
        projection["attempts"][0]["id"]
    );
    assert_eq!(
        projection["runs"][0]["rootNodeId"],
        projection["nodes"][0]["id"]
    );
    assert_eq!(projection["turnItems"][0]["messageId"], "m");
    let mut next = message();
    next["dispatchMode"]["type"] = json!("queue_after_active");
    assert!(store.dispatch_command(&next).is_err());
    next["messageId"] = json!("second");
    store.dispatch_command(&next)?;
    let queued = store.thread_projection("t")?;
    assert_eq!(queued["runs"][1]["status"], "queued");
    assert_eq!(queued["runs"][1]["ordinal"], 2);
    assert_eq!(queued["turnItems"][1]["inputIntent"], "queued_turn");
    store.dispatch_command(
        &json!({"type":"queued-run.cancel","commandId":"cancel","threadId":"t",
        "runId":queued["runs"][1]["id"]}),
    )?;
    store.dispatch_command(&json!({"type":"thread.stop","threadId":"t","commandId":"stop"}))?;
    let stopped = store.thread_projection("t")?;
    assert_eq!(stopped["runs"][0]["status"], "interrupted");
    assert_eq!(stopped["nodes"][0]["status"], "interrupted");
    assert_eq!(stopped["attempts"][0]["status"], "interrupted");
    assert_eq!(stopped["runs"][1]["status"], "cancelled");
    let pending = store.sqlite.read(|db| Ok(db.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_effect_outbox WHERE status='pending' AND thread_id='t'",
        [],|r|r.get::<_,i64>(0))?))?;
    assert_eq!(pending, 0);
    let unused =
        json!({"type":"thread.delete","threadId":"t","commandId":"unused","onlyIfUnused":true});
    assert!(store.dispatch_command(&unused).is_err());
    assert_eq!(store.thread_projection("t")?["messages"][0]["id"], "m");
    Ok(())
}

#[test]
fn public_command_catalogue_is_explicit_and_internal_commands_are_denied() -> TestResult {
    use coop_contracts::generated::{INTERNAL_COMMAND_TYPES, PUBLIC_COMMAND_TYPES};
    assert_eq!(PUBLIC_COMMAND_TYPES.len(), 59);
    for &ty in PUBLIC_COMMAND_TYPES.iter().chain(INTERNAL_COMMAND_TYPES) {
        let payload = json!({"type":ty,"threadId":"t","commandId":"id"});
        let result = command::decode(&payload, "2026-01-01T00:00:00Z");
        let unknown = matches!(&result,Err(GatewayError::BadRequest {reason}) if reason.contains("unknown orchestration command"));
        assert_eq!(unknown, INTERNAL_COMMAND_TYPES.contains(&ty), "{ty}");
    }
    Ok(())
}

#[test]
fn failed_outbox_and_unsupported_commands_do_not_advance_or_publish() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create())?;
    let seq = store.current_sequence();
    let mut rx = store.subscribe();
    store.sqlite.submit_write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_outbox BEFORE INSERT ON orchestration_v2_effect_outbox
        BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
        )?;
        Ok(())
    })?;
    assert!(store.dispatch_command(&message()).is_err());
    assert!(
        store
            .dispatch_command(&json!({"type":"bogus","threadId":"t","commandId":"bad"}))
            .is_err()
    );
    assert_eq!(store.current_sequence(), seq);
    assert!(rx.try_recv().is_err());
    assert_eq!(store.thread_projection("t")?["messages"], json!([]));
    assert_eq!(store.thread_projection("t")?["runs"], json!([]));
    store.sqlite.submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER fail_outbox")?;
        Ok(())
    })?;
    store.dispatch_command(&message())?;
    assert_eq!(store.thread_projection("t")?["messages"][0]["id"], "m");
    Ok(())
}

#[test]
fn guest_resolution_replays_and_only_releases_unshared_files() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create())?;
    store.sqlite.submit_write(|tx| {
        let share = json!({"id":"share","messages":[
            {"id":"dismiss","status":"pending","attachments":[{"id":"a"},{"id":"b"}]},
            {"id":"wait","status":"pending","attachments":[{"id":"b"}]}
        ]});
        tx.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.guestShare',json(?1)) WHERE thread_id='t'",[share.to_string()])?;
        Ok(())
    })?;
    let mut dismiss = json!({"type":"thread.guest-message.dismiss","threadId":"t","commandId":"dismiss","guestMessageId":"dismiss"});
    let first = store.dispatch_command(&dismiss)?;
    assert_eq!(store.dispatch_command(&dismiss)?, first);
    dismiss["commandId"] = json!("repeat");
    assert!(store.dispatch_command(&dismiss).is_err());
    let read = |store: &ShellStore| {
        store.sqlite.read(|db| {
        Ok(db.query_row("SELECT json_extract(payload_json,'$.guestShare.messages[0].status') FROM orchestration_v2_projection_threads WHERE thread_id='t'",[],|row|row.get::<_,Option<String>>(0))?)
    })
    };
    assert_eq!(read(&store)?.as_deref(), Some("dismissed"));
    let released:String=store.sqlite.read(|db|Ok(db.query_row("SELECT payload_json FROM orchestration_v2_effect_outbox WHERE effect_type='attachment.cleanup'",[],|row|row.get(0))?))?;
    assert_eq!(
        serde_json::from_str::<Value>(&released)?["attachmentIds"],
        json!(["a"])
    );
    store.dispatch_command(
        &json!({"type":"thread.guest-share.close","threadId":"t","commandId":"close"}),
    )?;
    drop(store);
    assert_eq!(read(&fixture.open()?)?, None);
    Ok(())
}

#[test]
fn notification_accepts_only_matching_generation_and_promotes_pending_tasks() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create())?;
    store.dispatch_command(&message())?;
    store.sqlite.submit_write(|tx|{
        let cohort=json!({"disposition":"open","nextGeneration":3,"delivery":{"generation":2,"messageId":"m","taskIds":["a"]}});
        tx.execute("UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.delegatedCompletion',json(?1)) WHERE thread_id='t'",[cohort.to_string()])?;
        tx.execute("UPDATE orchestration_v2_projection_messages SET payload_json=json_set(payload_json,'$.delegatedCompletion',json_object('parentRunId',(SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id='t'),'generation',1)) WHERE message_id='m'",[])?;
        for (id,status) in [("a","claimed"),("b","pending")] {
            let task=json!({"id":id,"threadId":"t","origin":"app_owned","status":"completed","driver":"codex","providerInstanceId":"codex",
                "parentNodeId":"parent","completionWake":"always","completionDelivery":{"state":status}});
            tx.execute("INSERT INTO orchestration_v2_projection_subagents
                (subagent_id,thread_id,run_id,parent_node_id,provider,origin,status,updated_at,payload_json,completion_delivery_state)
                SELECT ?1,'t',run_id,'parent','codex','app_owned','completed',requested_at,json_set(?2,'$.runId',run_id),?3
                FROM orchestration_v2_projection_runs WHERE thread_id='t'",(id,task.to_string(),status))?;
        }
        Ok(())
    })?;
    let mut notice = json!({"type":"notification.delivery.accept","threadId":"t","commandId":"stale","messageId":"m"});
    store.dispatch_command(&notice)?;
    let delivery = |store: &ShellStore| {
        store.sqlite.read(|db|Ok(db.query_row(
        "SELECT json_extract(payload_json,'$.delegatedCompletion.delivery.generation') FROM orchestration_v2_projection_runs WHERE thread_id='t'",[],|r|r.get::<_,i64>(0))?))
    };
    assert_eq!(delivery(&store)?, 2);
    store.sqlite.submit_write(|tx|{
        tx.execute("UPDATE orchestration_v2_projection_messages SET payload_json=json_set(payload_json,'$.delegatedCompletion.generation',2) WHERE message_id='m'",[])?;
        Ok(())
    })?;
    notice["commandId"] = json!("accepted");
    let receipt = store.dispatch_command(&notice)?;
    assert_eq!(store.dispatch_command(&notice)?, receipt);
    assert_eq!(delivery(&store)?, 3);
    let states=store.sqlite.read(|db|Ok(db.query_row("SELECT group_concat(completion_delivery_state,',' ORDER BY subagent_id) FROM orchestration_v2_projection_subagents WHERE thread_id='t'",[],|r|r.get::<_,String>(0))?))?;
    assert_eq!(states, "delivered,claimed");
    Ok(())
}
