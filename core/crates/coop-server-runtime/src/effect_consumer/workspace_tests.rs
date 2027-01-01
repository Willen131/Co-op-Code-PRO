use super::*;
use std::sync::Barrier;

fn claim_lane(
    store: &OutboxStore,
    kind: OutboxEffectType,
    now_ms: i64,
) -> Result<Option<OutboxRow>, RuntimeError> {
    let lane = Some((kind.lane(), Arc::new(tokio::sync::Semaphore::new(1))));
    let opts = ClaimPlanOptions {
        now_ms,
        ..Default::default()
    };
    Ok(store.claim_in_lane(kind.as_str(), opts, lane)?.0)
}

#[test]
fn concurrent_claims_serialize_file_restore_and_capture_in_rowid_order() -> TestResult {
    for (first, second) in [
        (CheckpointCapture, ProviderThreadRollback),
        (ProviderThreadRollback, CheckpointCapture),
    ] {
        let (_home, store) = fixture()?;
        enqueue(&store, "primary", ProviderTurnStart, 0)?;
        assert!(claim_lane(&store, ProviderTurnStart, 0)?.is_some());
        // Neither due time nor effect ID order agrees with rowid.
        enqueue(&store, "z", first, 20)?;
        enqueue(&store, "a", second, 0)?;
        let tail = if second == CheckpointCapture {
            TerminalCleanup
        } else {
            ProviderTurnInterrupt
        };
        enqueue(&store, "tail", tail, 0)?;
        assert!(!store.has_claimable_now(Default::default())?);
        assert_eq!(
            store.claim_next_with_wake("w", Default::default())?,
            (None, Some(20))
        );
        let barrier = Barrier::new(2);
        let (winner, blocked) = std::thread::scope(|s| {
            let claim = |kind| {
                barrier.wait();
                claim_lane(&store, kind, 20)
            };
            let w = s.spawn(move || claim(first));
            let b = claim(second);
            (w.join(), b)
        });
        let winner = winner
            .map_err(|_| "claim thread panicked")??
            .ok_or("first claim")?;
        assert_eq!(winner.effect_id, "z");
        assert!(blocked?.is_none());
        assert!(claim_lane(&store, second, 21)?.is_none());
        store.enqueue(
            "other",
            &OutboxDecision {
                effect_id: "other".into(),
                thread_id: "other-thread".into(),
                effect_type: second,
                payload: json!({"restoreFiles": true}),
            },
            21,
        )?;
        assert_eq!(
            claim_lane(&store, second, 21)?.ok_or("other")?.effect_id,
            "other"
        );
        store.succeed_fenced("z", first.as_str(), winner.attempt_count, 22)?;
        assert_eq!(
            claim_lane(&store, second, 22)?.ok_or("second")?.effect_id,
            "a"
        );
    }
    Ok(())
}

#[test]
fn only_explicit_false_allows_capture_and_rollback_to_overlap() -> TestResult {
    for restore in [
        json!(false),
        json!(true),
        json!("false"),
        json!(0),
        Value::Null,
    ] {
        for first in [CheckpointCapture, ProviderThreadRollback] {
            let (_home, store) = fixture()?;
            let second = if first == CheckpointCapture {
                ProviderThreadRollback
            } else {
                CheckpointCapture
            };
            for ty in [first, second] {
                store.enqueue(
                    ty.as_str(),
                    &OutboxDecision {
                        effect_id: ty.as_str().into(),
                        thread_id: "t".into(),
                        effect_type: ty,
                        payload: json!({"restoreFiles": restore}),
                    },
                    0,
                )?;
            }
            assert!(claim_lane(&store, first, 0)?.is_some());
            assert_eq!(claim_lane(&store, second, 0)?.is_some(), restore == false);
        }
    }
    Ok(())
}

#[test]
fn rollback_registration_loss_expiry_and_legacy_attempts_never_replay_or_block() -> TestResult {
    for mode in ["unregistered", "expired", "legacy"] {
        let (_home, store) = fixture()?;
        enqueue(&store, "rewind", ProviderThreadRollback, 0)?;
        enqueue(&store, "capture", CheckpointCapture, 0)?;
        let row = store.claim_next("w", Default::default())?.ok_or("rewind")?;
        assert_eq!(row.effect_id, "rewind");
        match mode {
            "unregistered" => store.release_unregistered(&row, "w", 1)?,
            "legacy" => store.retry_fenced("rewind", "w", 1, 1, 2, "old worker")?,
            _ => {}
        }
        let capture = claim_lane(&store, CheckpointCapture, 100)?.ok_or("unblocked capture")?;
        assert_eq!(capture.effect_id, "capture");
        let rows = store.list_rows()?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status, OutboxStatus::Cancelled);
        assert_eq!(rows[0].attempt_count, 1);
        assert!(rows[0].lease_owner.is_none() && rows[0].lease_expires_at_ms.is_none());
        assert!(rows[0].settled_at_ms.is_some());
        assert!(store.succeed_fenced("rewind", "w", 1, 99).is_err());
    }
    Ok(())
}
