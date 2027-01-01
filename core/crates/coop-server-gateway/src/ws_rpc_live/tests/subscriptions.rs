//! Exercise real subscriptions on a single-threaded runtime with the SQLite reader guard active.
use super::super::*;
use super::{TempDir, TestResult, make_ev};
use coop_server_runtime::{CommitCommandInput, event_sink::PUBSUB_CHANNEL_CAPACITY};
use tokio::runtime::{Builder, Runtime};
use tokio::time::{Duration, timeout};

mod incremental;

const THREAD: &str = "orchestration.subscribeThread";
const SHELL: &str = "orchestration.subscribeShell";

struct Fixture {
    rt: Runtime,
    live: LiveWsRpcDispatcher,
    _home: TempDir,
    log_id: String,
}

impl Fixture {
    fn new() -> TestResult<Self> {
        let home = TempDir::new()?;
        let db = Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?);
        let rt = Builder::new_current_thread().enable_all().build()?;
        let live = {
            let _enter = rt.enter();
            LiveWsRpcDispatcher::new(
                LiveWsRpcConfig {
                    environment_id: "live-test".into(),
                    home_dir: home.0.clone(),
                    cwd: home.0.display().to_string(),
                    server_mode: ServerMode::Desktop,
                    bind_host: "127.0.0.1".into(),
                    cookie_name: "live-test".into(),
                },
                db,
                PtySessionPool::default(),
            )
        };
        let fixture = Self {
            rt,
            log_id: live.sqlite.read(|db| Ok(coop_sqlite::event_log_id(db)?))?,
            live,
            _home: home,
        };
        fixture.create("thr-1")?;
        Ok(fixture)
    }

    fn create(&self, id: &str) -> TestResult<u64> {
        let receipt = self.live.shell.dispatch_command(&json!({
            "type":"thread.create","commandId":format!("create-{id}"),
            "projectId":"p","threadId":id,"title":id
        }))?;
        receipt["sequence"]
            .as_u64()
            .ok_or_else(|| "missing create sequence".into())
    }

    fn dispatch(&self, method: &str, payload: Value) -> Result<WsRpcOutcome, GatewayError> {
        let session = AuthenticatedSession {
            session_id: "live".into(),
            subject: "desktop-local".into(),
            scopes: vec!["admin".into()],
            method: "bearer-access-token".into(),
            jkt: None,
            is_mobile_access: false,
            is_mcp_client: false,
            expires_at: unix_now_secs() + 3600,
            renewable: false,
        };
        // SqliteKernel rejects nested reads on a thread. An inline read anywhere
        // on this runtime (including on reconnect) will therefore fail the test.
        self.live
            .sqlite
            .read(|_| {
                Ok(self
                    .rt
                    .block_on(self.live.dispatch(method, payload, &session)))
            })
            .map_err(|e| GatewayError::Internal {
                reason: e.to_string(),
            })?
    }

    fn stream(
        &self,
        method: &str,
        payload: Value,
    ) -> TestResult<(Vec<Value>, mpsc::Receiver<Value>)> {
        let WsRpcOutcome::LiveStream {
            initial_chunks,
            rx,
            is_terminal: false,
        } = self.dispatch(method, payload)?
        else {
            return Err("expected live stream".into());
        };
        Ok((initial_chunks, rx))
    }

    fn recv(&self, rx: &mut mpsc::Receiver<Value>) -> TestResult<Value> {
        // Keep the same guard while driving lag recovery and the forwarder.
        self.live
            .sqlite
            .read(|_| {
                Ok(self
                    .rt
                    .block_on(async { timeout(Duration::from_secs(5), rx.recv()).await }))
            })??
            .ok_or_else(|| "stream closed".into())
    }

    fn publish(
        &self,
        cmd: &str,
        mut events: Vec<coop_contracts::OrchestrationDomainEvent>,
    ) -> TestResult<u64> {
        for (i, event) in events.iter_mut().enumerate() {
            event.base.id = format!("{cmd}-{i}");
        }
        let input = CommitCommandInput {
            command_id: cmd.into(),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: "thr-1".into(),
            occurred_at: "2026-12-01T00:00:00Z".into(),
            actor_kind: "provider".into(),
            events,
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        };
        // Drive only this future. The live receivers remain parked until recv().
        let result = self
            .rt
            .handle()
            .block_on(self.live.shell.event_sink().commit_command(input))?;
        Ok(u64::try_from(result.result_sequence.as_i64())?)
    }

    fn resume(&self, after: u64) -> Value {
        json!({"threadId":"thr-1","requestCompletionMarker":true,"afterSequence":after,"eventLogId":self.log_id})
    }
    fn marker(&self, sequence: u64) -> Value {
        json!({"kind":"synchronized","eventLogId":self.log_id,"sequence":sequence})
    }
}

#[test]
fn child_meter_and_skill_writes_refresh_a_live_parent_and_a_resumed_parent() -> TestResult {
    let f = Fixture::new()?;
    f.create("child")?;
    f.live.sqlite.submit_write(|tx| {
        let n = tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET payload_json=json_set(payload_json, '$.lineage', json(?1)) WHERE thread_id='child'",
            [json!({"parentThreadId":"thr-1","rootThreadId":"thr-1","relationshipToParent":"subagent"}).to_string()],
        )?;
        assert_eq!(n, 1);
        Ok(())
    })?;
    let before = f.live.shell.current_sequence();
    let (_, mut rx) = f.stream(THREAD, f.resume(before))?;
    let mut turn = make_ev("provider-turn.updated", json!({
        "id":"child-turn","providerThreadId":"child-pt","nodeId":"child-node",
        "ordinal":1,"status":"running","turnTokenUsage":{"inputTokens":8,"outputTokens":5}
    }));
    turn.base.thread_id = "child".into();
    let mut read = make_ev("turn-item.updated", json!({
        "id":"read","type":"dynamic_tool","toolName":"Read","status":"completed",
        "providerTurnId":"child-turn","input":{"file_path":"/skills/review/SKILL.md"}
    }));
    read.base.thread_id = "child".into();
    let after = f.publish("child-meter", vec![turn.clone(), read])?;
    let snapshot = f.recv(&mut rx)?;
    assert_eq!(snapshot["kind"], "snapshot");
    let totals = &snapshot["projection"]["telemetry"];
    assert_eq!(totals["subagentOutputTokens"], 5);
    assert_eq!(totals["skillUsages"][0]["name"], "review");
    assert_eq!(totals["skillUsages"][0]["usageCount"], 1);
    assert_eq!(f.recv(&mut rx)?, f.marker(after));
    let (replayed, _) = f.stream(THREAD, f.resume(before))?;
    assert_eq!(replayed[0]["projection"]["telemetry"], *totals);
    turn.payload["status"] = json!("rolled_back");
    let rolled = f.publish("child-rollback", vec![turn])?;
    let refreshed = f.recv(&mut rx)?;
    assert_eq!(refreshed["projection"]["telemetry"]["subagentOutputTokens"], 0);
    assert_eq!(refreshed["projection"]["telemetry"]["skillUsages"], json!([]));
    assert_eq!(f.recv(&mut rx)?, f.marker(rolled));
    Ok(())
}

#[test]
fn unchanged_thread_resumes_across_background_commits_and_receives_next_event() -> TestResult {
    let f = Fixture::new()?;
    let own = f.live.shell.current_sequence();
    let snapshot_cursor = f.create("other")?;
    let global = f.create("background")?;
    assert!(own < snapshot_cursor && snapshot_cursor < global);
    for cursor in [own, snapshot_cursor, global] {
        let (initial, _) = f.stream(THREAD, f.resume(cursor))?;
        assert_eq!(initial, [f.marker(global)]);
    }
    let (initial, mut rx) = f.stream(THREAD, f.resume(own))?;
    assert_eq!(initial, [f.marker(global)]);
    let update = f.live.shell.dispatch_command(&json!({
        "type":"thread.metadata.update","commandId":"rename","threadId":"thr-1","title":"changed"
    }))?;
    let frame = f.recv(&mut rx)?;
    assert_eq!(frame["kind"], "event");
    assert_eq!(frame["sequence"], update["sequence"]);
    assert_eq!(frame["event"]["payload"]["title"], "changed");
    let (replayed, _) = f.stream(THREAD, f.resume(own))?;
    assert_eq!(replayed[0], frame);
    assert_eq!(
        replayed[1],
        f.marker(update["sequence"].as_u64().ok_or("missing sequence")?)
    );
    for request in [
        json!({"threadId":"thr-1","requestCompletionMarker":true,"afterSequence":own}),
        f.resume(u64::MAX),
        json!({"threadId":"thr-1","afterSequence":update["sequence"]}),
    ] {
        let (initial, _) = f.stream(THREAD, request)?;
        assert_eq!(initial[0]["kind"], "snapshot");
        assert_eq!(initial[0]["projection"]["thread"]["title"], "changed");
        assert_eq!(initial[1]["kind"], "synchronized");
    }
    let (shell, _) = f.stream(SHELL, json!({}))?;
    let seq = &shell[0]["snapshot"]["snapshotSequence"];
    assert_eq!(seq, &update["sequence"]);
    let (markers, _) = f.stream(
        SHELL,
        f.resume(seq.as_u64().ok_or("missing shell sequence")?),
    )?;
    assert_eq!(
        markers,
        [f.marker(seq.as_u64().ok_or("missing shell sequence")?)]
    );
    Ok(())
}

#[test]
fn thread_patch_events_retain_full_state_at_their_own_sequence() -> TestResult {
    let f = Fixture::new()?;
    let (_, mut rx) = f.stream(THREAD, f.resume(f.live.shell.current_sequence()))?;
    f.publish(
        "change-modes",
        vec![
            make_ev(
                "thread.interaction-mode-updated",
                json!({"interactionMode":"plan"}),
            ),
            make_ev("thread.metadata-updated", json!({"title":"next"})),
        ],
    )?;
    let first = f.recv(&mut rx)?;
    let second = f.recv(&mut rx)?;
    for frame in [&first, &second] {
        let thread = &frame["event"]["payload"];
        assert_eq!(thread["id"], "thr-1");
        assert_eq!(thread["projectId"], "p");
        assert_eq!(thread["createdBy"], "user");
        assert_eq!(thread["interactionMode"], "plan");
    }
    assert_eq!(first["event"]["payload"]["title"], "thr-1");
    assert_eq!(second["event"]["payload"]["title"], "next");
    Ok(())
}

#[test]
fn racing_commit_is_covered_by_the_snapshot_or_forwarded_exactly_once() -> TestResult {
    let f = Fixture::new()?;
    let shell = &f.live.shell;
    for round in 0..8 {
        let cursor = shell.current_sequence();
        let start = std::sync::Barrier::new(2);
        let title = format!("overlap-{round}");
        let ((initial, mut rx), committed) = std::thread::scope(|scope| -> TestResult<_> {
            let writer = scope.spawn(|| {
                start.wait();
                shell.dispatch_command(&json!({
                    "type":"thread.metadata.update","commandId":title,
                    "threadId":"thr-1","title":title
                }))
            });
            start.wait();
            let stream = f.stream(THREAD, f.resume(cursor))?;
            Ok((stream, writer.join().map_err(|_| "writer panicked")??))
        })?;
        if initial[0]["kind"] == "snapshot" {
            assert_eq!(initial[0]["snapshotSequence"], committed["sequence"]);
            assert_eq!(initial[0]["projection"]["thread"]["title"], title);
            assert_eq!(initial[1]["kind"], "synchronized");
        } else if initial[0]["kind"] == "event" {
            assert_eq!(initial[0]["sequence"], committed["sequence"]);
            assert_eq!(initial[0]["event"]["payload"]["title"], title);
            assert_eq!(
                initial[1],
                f.marker(committed["sequence"].as_u64().ok_or("missing sequence")?)
            );
        } else {
            assert_eq!(initial, [f.marker(cursor)]);
            let event = f.recv(&mut rx)?;
            assert_eq!(event["sequence"], committed["sequence"]);
            assert_eq!(event["event"]["payload"]["title"], title);
        }
        let next = shell.dispatch_command(&json!({
            "type":"thread.metadata.update","commandId":format!("next-{round}"),
            "threadId":"thr-1","title":"next"
        }))?;
        assert_eq!(f.recv(&mut rx)?["sequence"], next["sequence"]);
    }
    Ok(())
}

#[test]
fn equal_global_cursor_cannot_hide_deleted_or_missing_threads() -> TestResult {
    let f = Fixture::new()?;
    let deleted = f.live.shell.dispatch_command(&json!({
        "type":"thread.delete","commandId":"delete","threadId":"thr-1"
    }))?;
    for id in ["thr-1", "never-created"] {
        let mut request = f.resume(deleted["sequence"].as_u64().ok_or("missing sequence")?);
        request["threadId"] = json!(id);
        assert!(matches!(
            f.dispatch(THREAD, request),
            Err(GatewayError::NotFound { .. })
        ));
    }
    Ok(())
}

#[test]
fn thread_probe_uses_indexed_streams_and_obeys_log_pruning() -> TestResult {
    let f = Fixture::new()?;
    let plan = f.live.sqlite.read(|db| {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {}", resume::THREAD_SEQUENCE))?;
        let mut rows = stmt
            .query_map(("thr-1", 0, 129), |r| r.get::<_, String>(3))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut legacy = db.prepare(&format!("EXPLAIN QUERY PLAN {}", resume::THREAD_LEGACY))?;
        rows.extend(
            legacy
                .query_map(["thr-1"], |r| r.get::<_, String>(3))?
                .collect::<Result<Vec<_>, _>>()?,
        );
        Ok(rows)
    })?;
    for name in [
        "idx_orchestration_events_agent_stream_sequence",
        "orchestration_v2_events_thread_sequence_idx",
    ] {
        assert!(
            plan.iter()
                .any(|row| row.contains("SEARCH") && row.contains(name)),
            "{plan:?}"
        );
    }
    let old = f.live.shell.current_sequence();
    let pruned = f.create("other")?;
    f.live.sqlite.submit_write(move |tx| {
        tx.execute(
            "DELETE FROM orchestration_events WHERE sequence<=?1",
            [pruned],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO orchestration_v2_projection_metadata
                   VALUES ('event-log-deleted-through',1,?1,'2026-12-01T00:00:00Z')",
            [pruned],
        )?;
        Ok(())
    })?;
    let (initial, _) = f.stream(THREAD, f.resume(old))?;
    assert_eq!(initial[0]["kind"], "snapshot");
    assert_eq!(initial[0]["snapshotSequence"], pruned);
    Ok(())
}

fn check_window(snapshot: &Value, deferred: bool) -> TestResult {
    assert_eq!(snapshot["kind"], "snapshot");
    assert_eq!(snapshot["idTable"], true);
    assert_eq!(snapshot["turnItemsOmitLocalVisible"], true);
    let visible = snapshot["projection"]["visibleTurnItems"]
        .as_array()
        .ok_or("no window")?;
    let work = &visible[0]["item"]["deferredWork"];
    if deferred {
        assert_eq!(work["itemCount"], 151);
        assert!(work["cursor"].as_str().is_some_and(|s| !s.is_empty()));
    } else {
        assert!(work.is_null());
        assert_eq!(snapshot["hasMoreHistory"], true);
    }
    Ok(())
}

#[test]
fn lag_refresh_retries_a_missing_projection_and_delivers_the_new_snapshot() -> TestResult {
    let f = Fixture::new()?;
    let (tx, mut rx) = mpsc::channel(1);
    let (failed, mut attempts) = mpsc::unbounded_channel();
    let shell = Arc::clone(&f.live.shell);
    let options = ThreadOptions::from_payload(&json!({}));
    let (snapshot, sequence) = f.rt.block_on(async {
        let refresh = forward::refresh_snapshot(&tx, move || {
            let result = thread_snapshot(&shell, "late", &options);
            if result.is_err() {
                let _ = failed.send(());
            }
            result
        });
        let restore = async {
            attempts
                .recv()
                .await
                .ok_or("expected a failed snapshot read")?;
            f.create("late")
        };
        timeout(Duration::from_secs(5), async {
            tokio::join!(refresh, restore)
        })
        .await
    })?;
    let snapshot = snapshot.ok_or("recovery exhausted")?;
    assert_eq!(snapshot["snapshotSequence"], sequence?);
    assert_eq!(snapshot["projection"]["thread"]["title"], "late");
    assert_eq!(snapshot["eventLogId"], f.log_id);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    Ok(())
}

#[test]
fn lag_refresh_reports_permanent_failure_after_thread_deletion() -> TestResult {
    let f = Fixture::new()?;
    let (_, mut rx) = f.stream(THREAD, json!({"threadId":"thr-1"}))?;
    let visit = make_ev(
        "thread.visited",
        json!({"visitedAt":"2026-12-01T00:00:00Z"}),
    );
    f.publish("overflow", vec![visit; PUBSUB_CHANNEL_CAPACITY + 1])?;
    f.live.shell.dispatch_command(&json!({
        "type":"thread.delete","commandId":"delete","threadId":"thr-1"
    }))?;
    assert_eq!(f.recv(&mut rx)?, crate::ws_rpc::RESYNC_FAILED);
    assert!(
        f.rt.block_on(async { timeout(Duration::from_secs(2), rx.recv()).await })?
            .is_none()
    );
    Ok(())
}

#[test]
fn lag_refresh_keeps_snapshot_and_live_body_capabilities_per_subscriber() -> TestResult {
    let f = Fixture::new()?;
    f.live.sqlite.submit_write(|tx| {
        tx.execute_batch(
            r#"
            INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('run-1','thr-1',1,'codex','completed','2026-12-01T00:00:00Z',
                '{"id":"run-1","threadId":"thr-1","status":"completed","ordinal":1}');
            WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<151)
            INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
            SELECT 'i'||n,'thr-1','run-1',n,'reasoning','completed','2026-12-01T00:00:00Z',
                json_object('id','i'||n,'threadId','thr-1','runId','run-1','ordinal',n,
                            'type','reasoning','status','completed') FROM ids;
        "#,
        )?;
        Ok(())
    })?;
    let mut streams = Vec::new();
    for (dedupe, deferred) in [(None, true), (Some(false), false), (Some(true), true)] {
        let mut request = json!({"threadId":"thr-1","acceptBoundedSnapshot":true,
            "acceptCompactIds":true,"acceptCompactTurnItems":true,"acceptDeferredWork":deferred});
        if let Some(enabled) = dedupe {
            request["acceptDedupedBodies"] = json!(enabled);
        }
        let (initial, rx) = f.stream(THREAD, request)?;
        check_window(&initial[0], deferred)?;
        assert_eq!(initial[1]["kind"], "synchronized");
        streams.push((rx, dedupe == Some(true), deferred));
    }
    for phase in ["before", "after"] {
        if phase == "after" {
            let visit = make_ev(
                "thread.visited",
                json!({"visitedAt":"2026-12-01T00:00:00Z"}),
            );
            let seq = f.publish("overflow", vec![visit; PUBSUB_CHANNEL_CAPACITY + 1])?;
            for (rx, _, deferred) in &mut streams {
                let snapshot = f.recv(rx)?;
                assert_eq!(snapshot["snapshotSequence"], seq);
                check_window(&snapshot, *deferred)?;
                assert_eq!(f.recv(rx)?, f.marker(seq));
            }
        }
        let message = make_ev(
            "message.updated",
            json!({
                "id":"msg","threadId":"thr-1","role":"assistant","text":phase,"streaming":false
            }),
        );
        let item = make_ev(
            "turn-item.updated",
            json!({
                "id":"answer","threadId":"thr-1","ordinal":152,"messageId":"msg",
                "type":"assistant_message","status":"completed","text":phase
            }),
        );
        let seq = f.publish(phase, vec![message, item])?;
        for (rx, dedupe, _) in &mut streams {
            assert_eq!(f.recv(rx)?["event"]["payload"]["text"], phase);
            let frame = f.recv(rx)?;
            assert_eq!(frame["sequence"], seq);
            let payload = &frame["event"]["payload"];
            assert_eq!(payload["text"], if *dedupe { "" } else { phase });
            assert_eq!(
                payload.get("textOmitted").cloned(),
                dedupe.then_some(json!(true))
            );
        }
    }
    Ok(())
}
