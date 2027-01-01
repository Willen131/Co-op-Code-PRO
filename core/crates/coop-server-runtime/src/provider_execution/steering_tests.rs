use super::tests::{Fixture, TestResult, dispatch, fixture};
use super::*;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope, OutboxStatus};
use serde_json::json;

const TARGET: &str = "run:message.dispatch-live";

fn send(sink: &EventSink, id: &str, kind: &str, fields: Value) -> TestResult<CommitCommandResult> {
    Ok(sink.decide_and_commit(CommandEnvelope {
        command_id: id.into(),
        thread_id: "live".into(),
        command: OrchestrationCommand {
            command_type: kind.into(),
            fields: serde_json::from_value(fields)?,
        },
        occurred_at: "2026-12-01T01:03:00Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })?)
}

fn promote(sink: &EventSink, id: &str) -> TestResult<CommitCommandResult> {
    send(
        sink,
        &format!("promote-{id}"),
        "queued-message.promote-to-steer",
        json!({"queuedRunId":format!("run:{id}"),"targetRunId":TARGET}),
    )
}

struct Live {
    job: Arc<Job>,
    ctx: EffectExecutionContext,
    service: ProviderExecution,
    dir: Fixture,
}

impl Live {
    async fn start(
        driver: &'static str,
        instance: &str,
        sink: EventSink,
        dir: Fixture,
    ) -> TestResult<Self> {
        let program = programs::Program {
            driver,
            path: PathBuf::new(),
            args: vec![],
            auth_method: None,
            environment: vec![],
        };
        let root = dir.0.clone();
        let service = ProviderExecution::configured(
            sink.clone(),
            None,
            None,
            Default::default(),
            None,
            programs::Programs::from([(instance.into(), program)]),
        )?
        .with_steering_attachments(move |files| {
            files
                .iter()
                .map(|file| {
                    let path = match file["id"].as_str() {
                        Some("photo") => root.join("image.png"),
                        Some("doc") => root.join("notes.txt"),
                        _ => return Err("unknown attachment"),
                    };
                    path.is_file().then_some(path).ok_or("missing file")
                })
                .collect()
        });
        let mut commit = dispatch(&sink, "live", instance)?;
        for row in &mut commit.events {
            if row.event.event_type == "run.created" {
                row.event.payload["modelSelection"]["options"] = json!([]);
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
            .ok_or("no start")?;
        let job = service.jobs.for_execution(&row.effect_id).ok_or("no job")?;
        assert_eq!(job.driver, driver);
        let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
        events::Turn::new(&sink, &ctx, &job)
            .publish("running", None)
            .await?;
        Ok(Self {
            job,
            ctx,
            service,
            dir,
        })
    }

    fn queue(&self, id: &str, text: &str, files: Value) -> TestResult<Value> {
        let records = files
            .as_array()
            .ok_or("files")?
            .iter()
            .map(|file| json!({"kind":file["type"],"attachmentId":file["id"]}))
            .collect::<Vec<_>>();
        let fields = json!({"messageId":id,"text":text,"attachments":files,
            "context":{"version":1,"records":records},
            "dispatchMode":{"type":"queue_after_active"}});
        send(&self.service.sink, id, "message.dispatch", fields.clone())?;
        Ok(fields)
    }

    fn assert_queued_once(&self, id: &str, fields: &Value) -> TestResult {
        let run = format!("run:{id}");
        let (count, msg, item): (i64, String, String) = self.service.sink.kernel().read(|db| {
            Ok(db.query_row(
                "SELECT count(*),m.payload_json,i.payload_json
                 FROM orchestration_v2_projection_runs r
                 JOIN orchestration_v2_projection_messages m ON m.run_id=r.run_id
                 JOIN orchestration_v2_projection_turn_items i ON i.run_id=r.run_id
                 WHERE r.run_id=?1 AND r.status='queued' AND m.message_id=?2
                   AND i.type='user_message' AND json_extract(i.payload_json,'$.messageId')=?2
                   AND json_extract(r.payload_json,'$.steerWhenReadyRunId') IS NULL",
                (&run, id),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })?;
        assert_eq!(count, 1);
        for raw in [msg, item] {
            let record: Value = serde_json::from_str(&raw)?;
            for key in ["text", "attachments", "context"] {
                assert_eq!(record[key], fields[key]);
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn attachment_ids_reach_codex_and_claude_and_missing_files_restore_the_original_queue()
-> TestResult {
    for (driver, instance) in [
        ("codex", "codex"),
        ("codex", "work-codex"),
        ("claudeAgent", "claudeAgent"),
        ("claudeAgent", "work-claude"),
    ] {
        let (dir, sink) = fixture()?;
        let live = Live::start(driver, instance, sink.clone(), dir).await?;
        let image = json!({"id":"photo","type":"image","name":"image.png","mimeType":"image/png","sizeBytes":3});
        let file = json!({"id":"doc","type":"file","name":"notes.txt","mimeType":"text/plain","sizeBytes":4});
        let photo = live.dir.0.join("image.png");
        let notes = live.dir.0.join("notes.txt");
        std::fs::write(&photo, b"abc")?;
        std::fs::write(&notes, b"note")?;
        let cases = [
            ("image", "look", json!([image])),
            ("file", "read", json!([file])),
            ("mixed", "both", json!([image, file])),
            ("only", "", json!([image])),
        ];
        for (id, text, files) in &cases {
            live.queue(id, text, files.clone())?;
            promote(&sink, id)?;
        }
        let job = &live.job;
        if driver == "codex" {
            let frames = br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"id":3,"result":{"turn":{"id":"a"}}}
{"id":4,"result":{"turnId":"a"}}
{"id":5,"result":{"turnId":"a"}}
{"id":6,"result":{"turnId":"a"}}
{"id":7,"result":{"turnId":"a"}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}
"#;
            let mut sent = Vec::new();
            let mut state = events::Turn::new(&sink, &live.ctx, job);
            job.steering.wake();
            codex::session(
                &coop_provider_codex::JsonRpcRouter::default(),
                job,
                &mut state,
                &mut sent,
                &frames[..],
            )
            .await?;
            let lines = std::str::from_utf8(&sent)?
                .lines()
                .map(serde_json::from_str::<Value>)
                .collect::<Result<Vec<_>, _>>()?;
            let requests = lines
                .iter()
                .filter(|v| v["method"] == "turn/steer")
                .collect::<Vec<_>>();
            assert_eq!(requests.len(), cases.len());
            for ((id, text, _), request) in cases.iter().zip(requests) {
                let input = &request["params"]["input"];
                let prompt = input[0]["text"].as_str().ok_or("no prompt")?;
                assert!(prompt.contains(*text));
                if *id != "file" {
                    assert_eq!(input[1], json!({"type":"localImage","path":photo}));
                }
                if matches!(*id, "file" | "mixed") {
                    assert!(prompt.contains(notes.to_str().ok_or("path")?));
                }
            }
        } else {
            for (id, text, _) in &cases {
                let claim = job.steering.claim()?.ok_or("no steer")?;
                let frame = coop_provider_claude::steer_user_frame_with_attachments(
                    &claim.prompt,
                    &claim.resolved_attachments,
                    None,
                )?;
                assert_eq!(frame["priority"], "next");
                let content = &frame["message"]["content"];
                if *id != "file" {
                    assert_eq!(content[0]["type"], "image");
                    assert_eq!(content[0]["source"]["data"], "YWJj");
                }
                let prompt = content
                    .as_str()
                    .or_else(|| content.as_array()?.last()?["text"].as_str())
                    .unwrap_or_default();
                assert!(prompt.contains(*text));
                if matches!(*id, "file" | "mixed") {
                    assert!(prompt.contains(notes.to_str().ok_or("path")?));
                }
                job.steering.ack(claim.effect_id, true)?;
            }
        }
        std::fs::remove_file(notes)?;
        let original = live.queue("missing", "preserve", json!([image, file]))?;
        promote(&sink, "missing")?;
        assert!(job.steering.claim()?.is_none());
        live.assert_queued_once("missing", &original)?;
        job.steering.finish()?;
        live.assert_queued_once("missing", &original)?;
        let rows = live.service.pool.store().list_rows()?;
        let states = rows
            .iter()
            .filter(|r| r.effect_type == OutboxEffectType::ProviderTurnSteer)
            .map(|r| r.status)
            .collect::<Vec<_>>();
        assert_eq!(
            states
                .iter()
                .filter(|s| **s == OutboxStatus::Succeeded)
                .count(),
            4
        );
        assert_eq!(
            states
                .iter()
                .filter(|s| **s == OutboxStatus::Failed)
                .count(),
            1
        );
    }
    Ok(())
}

#[tokio::test]
async fn pi_and_muse_keep_user_input_queued_while_budget_hints_remain_live() -> TestResult {
    for (driver, instance) in [
        ("pi", "pi"),
        ("pi", "work-pi"),
        ("muse", "muse"),
        ("muse", "work-muse"),
    ] {
        let (dir, sink) = fixture()?;
        let live = Live::start(driver, instance, sink.clone(), dir).await?;
        for id in ["direct", "shortcut"] {
            let mut fields = json!({"messageId":id,"text":"keep","attachments":[],
                "dispatchMode":{"type":"steer_active","targetRunId":TARGET}});
            if id == "shortcut" {
                fields["dispatchMode"] = json!({"type":"queue_after_active"});
                fields["deliveryIntent"] = json!("steer");
            }
            send(&sink, id, "message.dispatch", fields.clone())?;
            assert!(promote(&sink, id).is_err());
            live.assert_queued_once(id, &fields)?;
        }
        assert!(!live.service.can_steer("live", TARGET));
        assert!(
            live.job
                .steering
                .budget_hint("hint".into(), "wrap up".into())
        );
        assert_eq!(
            live.job.steering.take_hint().ok_or("no hint")?.prompt,
            "wrap up"
        );
        let rows = live.service.pool.store().list_rows()?;
        assert!(
            rows.iter()
                .any(|r| r.effect_type == OutboxEffectType::ProviderTurnStart
                    && r.status == OutboxStatus::Running)
        );
        assert!(
            !rows
                .iter()
                .any(|r| r.effect_type == OutboxEffectType::ProviderTurnSteer)
        );
    }
    Ok(())
}

#[tokio::test]
async fn promotion_between_finish_and_terminal_publication_preserves_each_input_once() -> TestResult
{
    for retry in [false, true] {
        let (dir, sink) = fixture()?;
        let writer = sink.clone();
        let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = observed.clone();
        let worker = sink.clone().with_async_observer(Arc::new(move |commit| {
            if !commit.events.iter().any(|e| {
                e.event.event_type == "run.updated"
                    && e.event.payload["steerFollowUpOfRunId"] == TARGET
                    && e.event.payload["status"] == "queued"
            }) {
                return;
            }
            // Hold the worker synchronously after the finish tx has committed.
            // The competing writer must still see a running target.
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    let status = writer.kernel().read(|db| {
                        Ok(db.query_row(
                            "SELECT status FROM orchestration_v2_projection_runs WHERE run_id=?1",
                            [TARGET],
                            |r| r.get::<_, String>(0),
                        )?)
                    });
                    assert!(status.is_ok_and(|s| s == "running"));
                    assert!(promote(&writer, "late").is_err());
                    seen.store(true, std::sync::atomic::Ordering::Release);
                });
                barrier.wait();
            });
        }));
        let live = Live::start("codex", "codex", worker.clone(), dir).await?;
        for id in ["claimed", "pending", "late"] {
            live.queue(id, id, json!([]))?;
            if id != "late" {
                promote(&sink, id)?;
            }
        }
        let job = &live.job;
        let claimed = job.steering.claim()?.ok_or("no live steer")?;
        assert_eq!(claimed.prompt, "claimed");
        let recovered = retry.then(|| job.for_recovery("retry".into()));
        let active = recovered.as_ref().unwrap_or(job);
        let mut turn = events::Turn::new(&worker, &live.ctx, active);
        let result = recovery::publish_outcome(active, &mut turn, Ok(())).await?;
        assert!(matches!(result, EffectOutcome::Succeeded));
        assert!(observed.load(std::sync::atomic::Ordering::Acquire));
        job.steering.finish()?;
        assert!(job.steering.ack(claimed.effect_id, true).is_err());
        let rows = live.service.pool.store().list_rows()?;
        let steer = rows
            .iter()
            .filter(|r| r.effect_type == OutboxEffectType::ProviderTurnSteer)
            .collect::<Vec<_>>();
        assert_eq!(steer.len(), 2);
        assert!(
            steer
                .iter()
                .all(|r| r.status == OutboxStatus::Failed && r.lease_owner.is_none())
        );
        for id in ["claimed", "pending", "late"] {
            live.assert_queued_once(
                id,
                &json!({"text":id,"attachments":[],"context":{"version":1,"records":[]}}),
            )?;
        }
        let resume = || {
            send(
                &sink,
                "next",
                "queue.resume",
                json!({"afterCompletedRunId":TARGET}),
            )
        };
        let first = resume()?;
        let starts = first
            .events
            .iter()
            .filter(|e| {
                e.event.event_type == "run.updated" && e.event.payload["status"] == "starting"
            })
            .collect::<Vec<_>>();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].event.payload["userMessageId"], "claimed");
        assert!(!resume()?.committed);
        let counts = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT count(*),sum(status='queued') FROM orchestration_v2_projection_runs WHERE thread_id='live'",
            [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?))?;
        assert_eq!(counts, (4, 2));
    }
    Ok(())
}

#[tokio::test]
async fn restoration_and_refusal_roll_back_together_then_replay_once() -> TestResult {
    let (dir, sink) = fixture()?;
    let live = Live::start("codex", "work", sink.clone(), dir).await?;
    let original = live.queue("retry", "hello", json!([]))?;
    promote(&sink, "retry")?;
    let steering = &live.job.steering;
    let claimed = steering.claim()?.ok_or("no live steer")?;
    sink.kernel().submit_write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_restore BEFORE UPDATE ON orchestration_v2_projection_runs
          WHEN NEW.run_id='run:retry' AND NEW.status='queued'
          BEGIN SELECT RAISE(ABORT, 'test restore failed'); END;",
        )?;
        Ok(())
    })?;
    assert!(steering.ack(claimed.effect_id.clone(), false).is_err());
    assert!(
        live.service
            .pool
            .store()
            .list_rows()?
            .iter()
            .any(|r| r.effect_id == claimed.effect_id && r.status == OutboxStatus::Running)
    );
    sink.kernel().submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER fail_restore")?;
        Ok(())
    })?;
    steering.ack(claimed.effect_id.clone(), false)?;
    steering.ack(claimed.effect_id, false)?;
    steering.finish()?;
    live.assert_queued_once("retry", &original)?;
    let restored = sink.kernel().read(|db|Ok(db.query_row(
        "SELECT count(*) FROM orchestration_events WHERE event_type='run.updated'
         AND json_extract(payload_json,'$.id')='run:retry' AND json_extract(payload_json,'$.status')='queued'",
        [], |r|r.get::<_,i64>(0))?))?;
    assert_eq!(restored, 1);
    Ok(())
}

#[tokio::test]
async fn interruption_and_boot_restore_only_unclaimed_steers() -> TestResult {
    use crate::event_sink::BootRecoveryMode;
    for mode in ["interrupt", "hold", "stop", "indexed", "deferred", "sweep"] {
        let (dir, sink) = fixture()?;
        let live = Live::start("codex", "work", sink.clone(), dir).await?;
        live.queue("claimed", "already claimed", json!([]))?;
        let file = json!({"id":"doc","type":"file","name":"notes.txt","mimeType":"text/plain","sizeBytes":4});
        std::fs::write(live.dir.0.join("notes.txt"), b"note")?;
        let original = live.queue("pending", "read", json!([file]))?;
        promote(&sink, "claimed")?;
        promote(&sink, "pending")?;
        let steering = &live.job.steering;
        let claimed = steering.claim()?.ok_or("missing claimed steer")?;
        assert_eq!(claimed.prompt, "already claimed");
        let kernel = sink.kernel();
        let hold = matches!(mode, "hold" | "stop");
        if matches!(mode, "indexed" | "deferred" | "sweep") {
            if mode != "indexed" {
                kernel.submit_write(move |tx| {
                    tx.execute_batch("DROP INDEX idx_v2_recovery_runs")?;
                    if mode == "sweep" {
                        tx.execute_batch(
                            "DROP INDEX IF EXISTS idx_outbox_active_cover;
                             DROP INDEX IF EXISTS orchestration_v2_effect_outbox_claim_idx;",
                        )?;
                    }
                    Ok(())
                })?;
            }
            let boot = EventSink::prepare_boot_recovery(kernel)?;
            assert_eq!(
                boot.mode() == BootRecoveryMode::DeferredWatermark,
                mode != "indexed"
            );
            boot.run_deferred_sweep_now()?;
            assert_eq!(EventSink::recover_orphaned_runs(kernel)?, 0);
        } else {
            let (kind, fields) = if mode == "stop" {
                ("thread.stop", json!({}))
            } else {
                ("run.interrupt", json!({"runId":TARGET,"holdQueue":hold}))
            };
            let result = send(&sink, mode, kind, fields.clone())?;
            assert!(result.cancelled_effect_ids.contains(&claimed.effect_id));
            assert!(!send(&sink, mode, kind, fields)?.committed);
        }
        live.assert_queued_once("pending", &original)?;
        assert!(steering.ack(claimed.effect_id.clone(), true).is_err());
        steering.finish()?;
        live.assert_queued_once("pending", &original)?;
        kernel.read(|db| {
            let (position, held): (i64, bool) = db.query_row(
                "SELECT json_extract(payload_json,'$.queuePosition'),
                        coalesce(json_extract(payload_json,'$.queueHeld'),0)
                 FROM orchestration_v2_projection_runs WHERE run_id='run:pending'",
                [], |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!((position, held), (2, hold), "{mode}");
            let uncertain: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox o
                 JOIN orchestration_v2_projection_messages m ON m.message_id='claimed' AND m.run_id=?2
                 JOIN orchestration_v2_projection_runs r ON r.run_id=m.run_id AND r.status='interrupted'
                 WHERE o.effect_id=?1 AND o.status='cancelled' AND o.lease_owner IS NULL
                   AND o.last_error='Steering delivery unconfirmed after claim')",
                (&claimed.effect_id, TARGET), |r| r.get(0),
            )?;
            assert!(uncertain, "{mode}");
            let restored: i64 = db.query_row(
                "SELECT count(*) FROM orchestration_events WHERE event_type='run.updated'
                 AND json_extract(payload_json,'$.id') IN ('run:pending','run:claimed')
                 AND json_extract(payload_json,'$.status')='queued'",
                [], |r| r.get(0),
            )?;
            assert_eq!(restored, 1, "{mode}");
            Ok(())
        })?;
    }
    Ok(())
}

#[tokio::test]
async fn failed_interrupt_restoration_leaves_the_original_steer_claimable() -> TestResult {
    let (dir, sink) = fixture()?;
    let live = Live::start("codex", "work", sink.clone(), dir).await?;
    live.queue("retry", "still deliverable", json!([]))?;
    promote(&sink, "retry")?;
    sink.kernel().submit_write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_restore BEFORE UPDATE ON orchestration_v2_projection_runs
             WHEN NEW.run_id='run:retry' AND NEW.status='queued'
             BEGIN SELECT RAISE(ABORT, 'test restore failed'); END;",
        )?;
        Ok(())
    })?;
    let interrupt = || send(&sink, "stop", "run.interrupt", json!({"runId":TARGET}));
    assert!(interrupt().is_err());
    let steering = &live.job.steering;
    let claimed = steering.claim()?.ok_or("lost steer after rollback")?;
    assert_eq!(claimed.prompt, "still deliverable");
    steering.ack(claimed.effect_id.clone(), true)?;
    assert!(interrupt()?.committed);
    assert!(
        live.service
            .pool
            .store()
            .list_rows()?
            .iter()
            .any(|r| r.effect_id == claimed.effect_id && r.status == OutboxStatus::Succeeded)
    );
    Ok(())
}
