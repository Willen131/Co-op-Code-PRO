//! @layer L1
//! @purpose Verify bounded group commit and backup publication gates
//! @invariants Failed checks never publish or issue a receipt
//! @public-surface Integration tests

use coop_sqlite::{
    BackupChecks, BackupPolicy, BackupSnapshot, GroupCommitPolicy, MigrationLedgerEntry,
    SqliteError, WriteUnit,
};
use std::path::Path;

fn job(estimated_bytes: usize) -> WriteUnit<(), ()> {
    WriteUnit {
        estimated_bytes,
        barrier: false,
        run: Box::new(|_| Ok(((), None))),
    }
}

#[test]
fn fifo_limits_preserve_barriers_and_oversized_head_progress() {
    let policy = GroupCommitPolicy::default();
    let backlog: Vec<_> = (0..257).map(|_| job(1)).collect();
    assert_eq!(policy.batch_len(&backlog[..0]), 0);
    assert_eq!(policy.batch_len(&backlog), 64);
    assert_eq!(policy.batch_len(&[job(1), job(1_048_575), job(1)]), 2);
    assert_eq!(policy.batch_len(&[job(1), job(usize::MAX)]), 1);
    assert_eq!(policy.batch_len(&[job(usize::MAX), job(0)]), 1);
    let mut ready = [job(1), job(1), job(1)];
    ready[1].barrier = true;
    assert_eq!(policy.batch_len(&ready), 1);
    assert_eq!(policy.batch_len(&ready[1..]), 1);
    assert!(policy.can_enqueue(255));
    assert!(!policy.can_enqueue(256));
    assert!(!policy.hold_expired(99));
    assert!(policy.hold_expired(100));
}

fn snapshot() -> BackupSnapshot {
    BackupSnapshot {
        source_identity: "home-a".into(),
        ledger: vec![MigrationLedgerEntry {
            migration_id: 1,
            created_at: "2026-01-01 00:00:00".into(),
            name: "OrchestrationEvents".into(),
        }],
        sequences: [("orchestration_events".into(), 42)].into(),
    }
}

#[test]
fn only_verified_snapshots_can_publish_and_be_reused() -> Result<(), SqliteError> {
    let source = Path::new("statev2.sqlite");
    let destination = Path::new("statev2.sqlite.pre-rust.bak");
    let mut checks = BackupChecks {
        snapshot: snapshot(),
        integrity_check: vec!["ok".into()],
        foreign_key_violations: 0,
    };
    let prepare = || BackupPolicy::prepare(source, "home-a", snapshot());
    assert!(BackupPolicy::prepare(source, "home-b", snapshot()).is_err());
    let mut missing = snapshot();
    missing.sequences.clear();
    assert!(BackupPolicy::prepare(source, "home-a", missing).is_err());
    let receipt = prepare()?.finish_online_backup(&checks, |path| {
        assert_eq!(path, destination);
        Ok(())
    })?;
    assert_eq!(receipt.destination(), destination);
    assert_eq!(receipt, prepare()?.reuse_existing(&checks)?);
    assert_eq!(
        prepare()?.finish_online_backup(&checks, |_| Err(SqliteError::Busy)),
        Err(SqliteError::Busy)
    );

    let reject = |checks: &BackupChecks| {
        assert!(matches!(
            prepare().and_then(|plan| plan.finish_online_backup(checks, |_| panic!("published"))),
            Err(SqliteError::BackupIntegrityFailed { .. })
        ));
        assert!(
            prepare()
                .and_then(|plan| plan.reuse_existing(checks))
                .is_err()
        );
    };
    checks.foreign_key_violations = 1;
    reject(&checks);
    checks.foreign_key_violations = 0;
    checks.integrity_check.push("damaged".into());
    reject(&checks);
    checks.integrity_check.clear();
    reject(&checks);
    checks.integrity_check.push("ok".into());
    checks.snapshot.ledger[0].created_at.clear();
    reject(&checks);
    checks.snapshot = snapshot();
    checks.snapshot.source_identity = "home-b".into();
    reject(&checks);
    checks.snapshot = snapshot();
    checks
        .snapshot
        .sequences
        .insert("orchestration_events".into(), 41);
    reject(&checks);
    checks.snapshot.sequences.clear();
    reject(&checks);
    Ok(())
}
