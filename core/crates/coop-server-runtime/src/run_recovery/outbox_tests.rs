use super::*;
use crate::effect_outbox_store::OutboxStore;
use coop_orchestrator::{ClaimPlanOptions, OutboxDecision, OutboxEffectType::*, OutboxStatus};

#[test]
fn start_failure_retires_only_the_terminal_runs_undated_io_leases_atomically() -> TestResult {
    let dir = TempDb::new("outbox-failure");
    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let sink = EventSink::new(kernel.clone());
    sink.set_instance_drivers(HashMap::from([("codex".into(), "codex")]));
    sink.decide_and_commit(create_thread_cmd("c", "t"))?;
    let started = sink.decide_and_commit(dispatch_cmd("m", "t", "msg"))?;
    let run = started
        .events
        .iter()
        .find(|e| e.event.event_type == "run.created")
        .and_then(|e| e.event.payload["id"].as_str())
        .ok_or("no run")?
        .to_owned();
    let store = OutboxStore::new(kernel.clone());
    for (id, ty, thread) in [
        ("reply", RuntimeRequestRespond, "t"),
        ("steer", ProviderTurnSteer, "t"),
        ("other-run", ProviderTurnSteer, "t"),
        ("other-thread", RuntimeRequestRespond, "other"),
        ("timed", RuntimeRequestRespond, "t"),
    ] {
        store.enqueue(
            id,
            &OutboxDecision {
                thread_id: thread.into(),
                effect_id: id.into(),
                effect_type: ty,
                payload: json!({}),
            },
            10,
        )?;
    }
    let owner = run.clone();
    kernel.submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET status='running',attempt_count=1,
                lease_owner=CASE WHEN effect_id='other-run' THEN 'other' ELSE ?1 END,
                lease_expires_at=CASE WHEN effect_id='timed' THEN '9999999999999' END
             WHERE effect_type IN ('provider-turn.steer','runtime-request.respond')",
            [owner],
        )?;
        tx.execute_batch(
            "CREATE TRIGGER fail_reply BEFORE UPDATE ON orchestration_v2_effect_outbox
            WHEN NEW.effect_id='reply' AND NEW.status='cancelled'
            BEGIN SELECT RAISE(ABORT, 'simulated reply write error'); END;",
        )?;
        Ok(())
    })?;
    let fail = cmd(
        "fail",
        "t",
        "provider.start-failed",
        json!({"runId":run, "failure":"EOF"}),
    );
    assert!(sink.decide_and_commit(fail.clone()).is_err());
    let status: String = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id='t'",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_ne!(status, "failed");
    assert_eq!(
        store
            .list_rows()?
            .iter()
            .filter(|r| r.status == OutboxStatus::Running)
            .count(),
        5
    );
    kernel.submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER fail_reply")?;
        Ok(())
    })?;
    let terminal = sink.decide_and_commit(fail)?;
    assert!(
        terminal
            .events
            .iter()
            .any(|e| e.event.event_type == "run.updated" && e.event.payload["status"] == "failed")
    );
    for row in store.list_rows()? {
        match row.effect_id.as_str() {
            "steer" | "reply" => {
                assert!(terminal.cancelled_effect_ids.contains(&row.effect_id));
                assert_eq!(row.status, OutboxStatus::Cancelled);
                assert!(row.lease_owner.is_none() && row.settled_at_ms.is_some());
            }
            "other-run" | "other-thread" | "timed" => assert_eq!(row.status, OutboxStatus::Running),
            _ => {}
        }
    }
    kernel.shutdown()?;
    Ok(())
}

#[test]
fn boot_reclaims_future_leases_once_even_when_recovery_indexes_are_deferred() -> TestResult {
    for deferred in [false, true] {
        let dir = TempDb::new("outbox-recovery");
        let seed = Arc::new(SqliteKernel::open(&dir.path())?);
        let store = OutboxStore::new(seed.clone());
        let future = 8_000_000_000_000;
        for (id, ty) in [
            ("rollback", ProviderThreadRollback),
            ("capture", CheckpointCapture),
            ("pending", CheckpointCapture),
        ] {
            store.enqueue(
                id,
                &OutboxDecision {
                    thread_id: id.into(),
                    effect_id: id.into(),
                    effect_type: ty,
                    payload: json!({}),
                },
                future,
            )?;
            if id != "pending" {
                let claimed = store
                    .claim_next(
                        "lost",
                        ClaimPlanOptions {
                            now_ms: future,
                            ..Default::default()
                        },
                    )?
                    .ok_or("no seed claim")?;
                assert_eq!(claimed.effect_id, id);
            }
        }
        seed.shutdown()?;
        drop(store);
        drop(seed);
        let db = if deferred {
            let raw = Connection::open(dir.path())?;
            for index in RECOVERY_PARTIAL_INDEXES {
                raw.execute_batch(&format!("DROP INDEX IF EXISTS {index}"))?;
            }
            drop(raw);
            SqliteKernel::open_with_deferred_index_policy(
                &dir.path(),
                TakeoverOptions { large_db_bytes: 1 },
                DeferredIndexPolicy {
                    startup_delay: Duration::from_secs(30),
                    write_quiet_delay: Duration::from_secs(5),
                    on_step_start: None,
                },
            )?
        } else {
            SqliteKernel::open(&dir.path())?
        };
        let kernel = Arc::new(db);
        let boot = EventSink::prepare_boot_recovery(&kernel)?;
        assert_eq!(boot.mode() == BootRecoveryMode::DeferredWatermark, deferred);
        let store = OutboxStore::new(kernel.clone());
        let rows = store.list_rows()?;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].status, OutboxStatus::Cancelled);
        assert!(
            rows.iter()
                .all(|r| r.lease_owner.is_none() && r.lease_expires_at_ms.is_none())
        );
        for row in &rows[1..] {
            assert_eq!(row.status, OutboxStatus::Pending);
            assert!(row.available_at_ms < future);
        }
        let row = store
            .claim_next(
                "new",
                ClaimPlanOptions {
                    now_ms: rows[1].available_at_ms,
                    ..Default::default()
                },
            )?
            .ok_or("lost lease was not requeued")?;
        assert_eq!((row.effect_id.as_str(), row.attempt_count), ("capture", 2));
        if deferred {
            boot.run_deferred_sweep_now()?;
        }
        store.succeed_fenced("capture", "new", 2, rows[1].available_at_ms)?;
        kernel.shutdown()?;
    }
    Ok(())
}
