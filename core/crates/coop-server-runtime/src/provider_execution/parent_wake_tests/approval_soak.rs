//! Run with `cargo test -p coop-server-runtime --lib approval_sqlite_soak -- --nocapture`.
//! Each batch reopens SQLite and drives four real waiters against one writer.
use super::*;
use crate::provider_execution::tests::{Fixture, dispatch};
use coop_sqlite::{SqliteError, SqliteKernel};
use std::time::{Duration, Instant};
use tokio::sync::{Barrier, broadcast::error::TryRecvError};

const THREADS: [&str; 4] = ["alpha", "bravo", "charlie", "delta"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Answer,
    Dismiss,
    Race,
    Session,
    Form,
    Stop,
}

const ROUND: [Step; 5] = [
    Step::Answer,
    Step::Dismiss,
    Step::Race,
    Step::Session,
    Step::Form,
];

async fn ask(
    job: &Job,
    turn: &mut events::Turn<'_>,
    step: Step,
    token: &str,
) -> ExecResult<Option<Value>> {
    match step {
        Step::Session => {
            native::permission::ask_decision(job, turn, "codex", token, native::permission::SESSION)
                .await
                .map(|choice| choice.map(Value::String))
        }
        Step::Form => {
            native::elicitation::ask(
                job,
                turn,
                &json!({
                    "message":token,
                    "requestedSchema":{"type":"object","required":["count","flag"],
                        "properties":{"count":{"type":"integer"},"flag":{"type":"boolean"}}}
                }),
            )
            .await
        }
        _ => {
            let questions = json!([
                {"id":"choice","question":token,"allowCustomAnswer":false,"initialAnswer":"a",
                    "options":[{"label":"A","value":"a"},{"label":"B","value":"b"}]},
                {"id":"tags","question":"Tags","multiSelect":true,"initialAnswers":["x"]}
            ]);
            Ok(native::questions::ask(job, turn, &questions)
                .await?
                .map(|answer| answer.fields))
        }
    }
}

fn rollback_response(sink: &EventSink, reply: &CommandEnvelope, id: &str) -> TestResult {
    // Staging has already updated the request, session, node, item and event log here.
    sink.kernel().submit_write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER reject_response AFTER INSERT ON orchestration_v2_effect_outbox
             WHEN NEW.effect_type='runtime-request.respond' AND NEW.thread_id='alpha'
             BEGIN SELECT RAISE(ABORT, 'soak outbox fault'); END;",
        )?;
        Ok(())
    })?;
    // The waiting turn item can wake us before its run.updated sibling is published.
    // Subscribe between batches, then release the lane before submitting the fault.
    let mut rx = {
        let _published = sink.publish_lane().acquire_blocking();
        sink.subscribe_thread(&reply.thread_id)
    };
    let error = sink
        .decide_and_commit(reply.clone())
        .err()
        .ok_or("fault did not fire")?;
    assert!(error.to_string().contains("soak outbox fault"), "{error}");
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    let intact: bool = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_runtime_requests q
            JOIN orchestration_v2_projection_nodes n ON n.node_id=q.node_id
            JOIN orchestration_v2_projection_turn_items i ON i.node_id=q.node_id
            JOIN orchestration_v2_projection_provider_sessions s ON s.provider_session_id='live:'||q.runtime_request_id
            JOIN orchestration_v2_projection_runs r ON r.run_id=n.run_id
            WHERE q.runtime_request_id=?1 AND q.status='pending' AND q.resolved_at IS NULL
              AND n.status='waiting' AND i.status='waiting' AND s.status='running' AND r.status='waiting')
         AND NOT EXISTS(SELECT 1 FROM orchestration_events WHERE command_id=?2)
         AND NOT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?2)
         AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE command_id=?2)",
        (id,&reply.command_id), |r| r.get(0))?))?;
    assert!(intact, "partial commit for {id}");
    sink.kernel().submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER reject_response")?;
        Ok(())
    })?;
    Ok(())
}

async fn respond(
    sink: &EventSink,
    job: &Job,
    barrier: &Barrier,
    step: Step,
    token: &str,
    item: &Value,
) -> TestResult<Option<Value>> {
    let tid = &job.thread;
    let id = item["requestId"].as_str().ok_or("missing request")?;
    let command =
        |suffix: &str, kind: &str, fields| cmd(&format!("{token}-{suffix}"), tid, kind, fields);
    let reply = |suffix, fields| command(suffix, "runtime-request.respond", fields);
    let dismiss = || {
        command(
            "dismiss",
            "thread.user-input.dismiss",
            json!({"requestId":id}),
        )
    };
    let answers = json!({"choice":"b","tags":[token,"y"]});
    let answer = || reply("answer", json!({"requestId":id,"answers":answers}));
    let submit = |command| {
        let sink = sink.clone();
        tokio::task::spawn_blocking(move || sink.decide_and_commit(command))
    };
    // No answer can be written until all four native requests have committed.
    barrier.wait().await;
    let (winner, expected) = match step {
        Step::Stop => {
            // Keep the provider future suspended across both commits. One response
            // is already durable when Stop arrives, the other three are still pending.
            if tid == "delta" {
                let early = reply("before-stop", json!({"requestId":id,"answers":answers}))?;
                assert!(sink.decide_and_commit(early)?.committed);
            }
            let stop = command("stop", "thread.stop", json!({"runId":job.run["id"]}))?;
            assert!(sink.decide_and_commit(stop.clone())?.committed);
            assert!(!sink.decide_and_commit(stop)?.committed);
            for late in [answer()?, dismiss()?] {
                assert!(matches!(
                    sink.decide_and_commit(late),
                    Err(SqliteError::WriteRejected { reason }) if reason == "request no longer pending"
                ));
            }
            return Ok(None);
        }
        Step::Session => {
            assert_eq!(
                item["options"],
                json!([
                    {"decision":"cancel","label":"Cancel"},
                    {"decision":"decline","label":"Decline"},
                    {"decision":"acceptForSession","label":"Always allow this session"},
                    {"decision":"accept","label":"Allow once"}
                ])
            );
            let invalid = reply("invalid", json!({"requestId":id,"decision":"acceptAlways"}))?;
            assert!(sink.decide_and_commit(invalid).is_err());
            (
                reply(
                    "session",
                    json!({"requestId":id,"decision":"acceptForSession"}),
                )?,
                Some(json!("acceptForSession")),
            )
        }
        Step::Form => (
            reply(
                "form",
                json!({"requestId":id,"answers":{"count":"42","flag":"false"}}),
            )?,
            Some(json!({"count":42,"flag":false})),
        ),
        Step::Answer => {
            let q = &item["questions"];
            assert_eq!(q[0]["options"][1]["value"], "b");
            assert_eq!(q[0]["allowCustomAnswer"], false);
            assert_eq!(q[0]["initialAnswer"], "a");
            assert_eq!(q[1]["initialAnswers"], json!(["x"]));
            let invalid = reply(
                "invalid",
                json!({"requestId":id,"answers":{"choice":"B","tags":[token]}}),
            )?;
            assert!(sink.decide_and_commit(invalid).is_err());
            (answer()?, Some(answers))
        }
        Step::Dismiss => {
            let cancel = dismiss()?;
            if tid == "alpha" {
                rollback_response(sink, &cancel, id)?;
            }
            (cancel, None)
        }
        Step::Race => {
            let (a, b) = tokio::try_join!(submit(answer()?), submit(dismiss()?))?;
            let (winner, expected, loser) = match (a, b) {
                (Ok(a), Err(e)) if a.committed => (answer()?, Some(answers), e),
                (Err(e), Ok(b)) if b.committed => (dismiss()?, None, e),
                results => {
                    return Err(format!("expected one winner for {id}, got {results:?}").into());
                }
            };
            assert!(matches!(
                loser,
                SqliteError::WriteRejected { reason } if reason == "request no longer pending"
            ));
            (winner, expected)
        }
    };
    if step != Step::Race {
        assert!(submit(winner.clone()).await??.committed);
    }
    let replay = sink.decide_and_commit(winner)?;
    assert!(!replay.committed && replay.events.is_empty());
    Ok(expected)
}

async fn lane(
    sink: &EventSink,
    barrier: &Barrier,
    (job, ctx): (Arc<Job>, EffectExecutionContext),
    rounds: usize,
) -> TestResult {
    let mut turn = events::Turn::new(sink, &ctx, &job);
    turn.turn_id = Some(format!("turn-{}", job.thread));
    turn.publish("running", None).await?;
    for (index, step) in ROUND
        .into_iter()
        .cycle()
        .take(rounds * ROUND.len())
        .chain([Step::Stop])
        .enumerate()
    {
        let token = format!("{}-{index}-{step:?}", job.thread);
        let mut rx = sink.subscribe_thread(&job.thread);
        let provider = async {
            let result = ask(&job, &mut turn, step, &token).await;
            if step == Step::Stop {
                assert_eq!(result, Err(ProviderExecError::Interrupted), "{token}");
                return TestResult::Ok(None);
            }
            TestResult::Ok(result?)
        };
        let observer = async {
            loop {
                let event = rx.recv().await?;
                let item = &event.event.payload;
                if event.event.event_type == "turn-item.updated" && item["status"] == "waiting" {
                    return respond(sink, &job, barrier, step, &token, item).await;
                }
            }
        };
        let (actual, expected) = tokio::try_join!(provider, observer)?;
        assert_eq!(actual, expected, "{token}");
        assert_eq!(*job.cancel.borrow(), step == Step::Stop, "{token}");
        assert_eq!(job.cancel.receiver_count(), 0, "{token}");
        if step != Step::Stop {
            assert!(turn.pending_approval.is_none(), "{token}");
        }
    }
    Ok(())
}

fn audit(sink: &EventSink, rounds: usize) -> TestResult {
    let threads = THREADS.len();
    let regular = threads * rounds * ROUND.len();
    let total = regular + threads;
    let live = regular - threads * rounds;
    sink.kernel().read(|db| {
        let check = |expected: usize, sql: &str| -> rusqlite::Result<()> {
            let actual = db.query_row(sql, [], |r| r.get::<_, usize>(0))?;
            assert_eq!(actual, expected, "{sql}");
            Ok(())
        };
        check(total, "SELECT count(*) FROM orchestration_v2_projection_runtime_requests")?;
        check(total, "SELECT count(*) FROM orchestration_v2_projection_nodes WHERE runtime_request_id IS NOT NULL")?;
        check(total, "SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE type IN ('user_input_request','approval_request')")?;
        check(0, "SELECT count(*) FROM orchestration_v2_projection_provider_sessions WHERE provider_session_id LIKE 'live:%'")?;
        check(threads, "SELECT count(*) FROM orchestration_v2_projection_runs WHERE status='interrupted'")?;
        check(threads, "SELECT count(*) FROM orchestration_v2_effect_outbox WHERE effect_type='provider-turn.start' AND status='cancelled' AND lease_owner IS NULL")?;
        check(threads - 1, "SELECT count(*) FROM orchestration_v2_projection_runtime_requests WHERE status='expired'")?;
        check(live + 1, "SELECT count(*) FROM orchestration_v2_effect_outbox WHERE effect_type='runtime-request.respond'")?;
        check(1, "SELECT count(*) FROM orchestration_v2_effect_outbox
             WHERE thread_id='delta' AND effect_type='runtime-request.respond' AND status='cancelled'
               AND command_id LIKE '%-before-stop' AND attempt_count=0 AND completed_at IS NOT NULL")?;
        check(total, "SELECT count(DISTINCT q.runtime_request_id)
             FROM orchestration_v2_projection_runtime_requests q
             JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
             JOIN orchestration_v2_projection_turn_items i ON i.thread_id=q.thread_id AND i.node_id=q.node_id
             WHERE q.runtime_request_id=n.runtime_request_id AND q.runtime_request_id=json_extract(i.payload_json,'$.requestId')
               AND q.resolved_at IS NOT NULL AND q.status=json_extract(q.payload_json,'$.status')
               AND n.status=i.status AND n.status=CASE
                 WHEN q.status='expired' THEN 'cancelled'
                 WHEN q.status='resolved' AND json_extract(q.payload_json,'$.decision')='cancel' THEN 'cancelled'
                 WHEN q.status='resolved' THEN 'completed' END")?;
        check(live, "SELECT count(DISTINCT q.runtime_request_id)
             FROM orchestration_v2_effect_outbox o
             JOIN orchestration_v2_projection_runtime_requests q
               ON q.thread_id=o.thread_id AND q.runtime_request_id=json_extract(o.payload_json,'$.requestId')
             JOIN orchestration_command_receipts c ON c.command_id=o.command_id AND c.aggregate_id=o.thread_id
             WHERE o.effect_type='runtime-request.respond' AND o.status='succeeded'
               AND o.attempt_count=1 AND o.completed_at IS NOT NULL AND q.status='resolved'
               AND json_extract(o.payload_json,'$.providerSessionId')='live:'||q.runtime_request_id
               AND json_extract(o.payload_json,'$.decision') IS json_extract(q.payload_json,'$.decision')
               AND json_extract(o.payload_json,'$.answers') IS json_extract(q.payload_json,'$.answers')
               AND CASE c.command_type
                 WHEN 'thread.user-input.dismiss' THEN json_extract(o.payload_json,'$.decision')='cancel'
                   AND json_type(o.payload_json,'$.answers') IS NULL
                 WHEN 'runtime-request.respond' THEN json_type(o.payload_json,'$.answers')='object' END")?;
        check(total, "SELECT count(*) FROM (
                SELECT stream_id,json_extract(payload_json,'$.id') FROM orchestration_events
                WHERE event_type='runtime-request.updated' GROUP BY 1,2
                HAVING count(*)=2 AND sum(json_extract(payload_json,'$.status')='pending')=1
                  AND sum(json_extract(payload_json,'$.status') IN ('resolved','expired'))=1)")?;
        check(2 * total, "SELECT count(*) FROM orchestration_events WHERE event_type='runtime-request.updated'")?;
        let integrity: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        assert_eq!(integrity, "ok");
        Ok(())
    })?;
    Ok(())
}

async fn batch(rounds: usize) -> TestResult {
    let path = std::env::temp_dir()
        .join(format!("approval-soak-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&path)?;
    let dir = Fixture(path);
    let sink = EventSink::new(Arc::new(SqliteKernel::open(
        &dir.0.join("isolated.sqlite"),
    )?));
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    for tid in THREADS {
        exec.submit(&dispatch(&sink, tid, "codex")?, &dir.0)?;
    }
    // Claim every row before publishing the first turn, so all lanes share one claim snapshot time.
    let barrier = Barrier::new(THREADS.len());
    let start = || -> TestResult<_> { Ok(Box::pin(lane(&sink, &barrier, claim(&exec)?, rounds))) };
    let (a, b, c, d) = (start()?, start()?, start()?, start()?);
    let result = tokio::time::timeout(Duration::from_secs(30 + 5 * rounds as u64), async {
        tokio::try_join!(a, b, c, d)
    })
    .await;
    // Claims are driven manually, so the usual worker completion callback cannot remove these jobs.
    exec.jobs.lock().clear();
    exec.shutdown().await;
    result??;
    audit(&sink, rounds)?;
    sink.kernel().shutdown()?;
    drop(exec);
    drop(sink);
    let root = dir.0.clone();
    drop(dir);
    assert!(
        !root.try_exists()?,
        "fixture still open: {}",
        root.display()
    );
    Ok(())
}

fn setting(key: &str, default: usize) -> TestResult<usize> {
    let Some(value) = std::env::var_os(key) else {
        return Ok(default);
    };
    let value = value.to_str().ok_or("invalid setting")?.parse()?;
    if !(1..=1000).contains(&value) {
        return Err(format!("{key} must be 1..=1000").into());
    }
    Ok(value)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approval_sqlite_soak() -> TestResult {
    let batches = setting("COOP_APPROVAL_BATCHES", 2)?;
    let rounds = setting("COOP_APPROVAL_ROUNDS", 3)?;
    let start = Instant::now();
    for index in 1..=batches {
        batch(rounds)
            .await
            .map_err(|e| format!("approval batch {index}: {e}"))?;
        println!(
            "approval-soak batch={index}/{batches} requests={} elapsed_ms={}",
            index * THREADS.len() * (rounds * ROUND.len() + 1),
            start.elapsed().as_millis()
        );
    }
    Ok(())
}
