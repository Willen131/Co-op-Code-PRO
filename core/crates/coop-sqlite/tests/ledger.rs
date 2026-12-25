//! @layer L1
//! @purpose Exercise every baseline identity and preview transition
//! @invariants A pending suffix is distinct from an internal gap
//! @public-surface Integration tests

use coop_sqlite::{
    BASELINE_107_MIGRATIONS as BASELINE, MigrationLedgerEntry, SqliteError,
    reconcile_v2_preview_plan, validate_migration_ledger,
};

fn history(count: usize) -> Vec<MigrationLedgerEntry> {
    BASELINE[..count]
        .iter()
        .map(|&(migration_id, name)| MigrationLedgerEntry {
            migration_id,
            name: name.into(),
            created_at: "2026-01-01 00:00:00".into(),
        })
        .collect()
}

#[test]
fn all_prefixes_and_all_identity_errors() {
    assert_eq!(BASELINE.len(), 107);
    let rows = history(107);
    assert_eq!(validate_migration_ledger(&[]), Ok(None));
    for (index, &(id, name)) in BASELINE.iter().enumerate() {
        assert_eq!(id, index as i64 + 1);
        assert_eq!(validate_migration_ledger(&rows[..=index]), Ok(None));
        let mut changed = rows.clone();
        changed[index].name.push('!');
        assert_eq!(
            validate_migration_ledger(&changed),
            Err(SqliteError::BadMigrationState {
                migration_id: id,
                expected: name.into(),
                found: Some(format!("{name}!")),
            })
        );
        changed.remove(index);
        if id < 107 {
            assert_eq!(
                validate_migration_ledger(&changed),
                Err(SqliteError::BadMigrationState {
                    migration_id: id,
                    expected: name.into(),
                    found: None,
                })
            );
        }
    }
}

#[test]
fn order_is_irrelevant_but_duplicates_and_unknown_ids_are_rejected() {
    let mut rows = history(107);
    rows.reverse();
    assert_eq!(validate_migration_ledger(&rows), Ok(None));
    for id in [0, 1, 53, 107, 108, i64::MAX] {
        let mut extra = rows[0].clone();
        extra.migration_id = id;
        rows.push(extra);
        assert!(matches!(
            validate_migration_ledger(&rows),
            Err(SqliteError::BadMigrationState { migration_id, .. }) if migration_id == id
        ));
        rows.pop();
    }
}

#[test]
fn preview_renumbers_without_replaying_v2() -> Result<(), SqliteError> {
    for (count, preview, moves) in [
        (53, 53, vec![(53, 55)]),
        (54, 54, vec![(54, 55)]),
        (55, 54, vec![(55, 56), (54, 55)]),
    ] {
        let mut rows = history(count);
        rows[preview - 1].name = "OrchestrationV2".into();
        if count == 55 {
            rows[54].name = "RemoveRedundantProjectionIndexes".into();
        }
        let Some(plan) = validate_migration_ledger(&rows)? else {
            panic!("missing preview reconciliation");
        };
        assert_eq!(plan.execute, &BASELINE[preview - 1..54]);
        assert_eq!(plan.moves, moves);
        assert_eq!(reconcile_v2_preview_plan(&rows[52..])?, Some(plan));
    }
    Ok(())
}

#[test]
fn ambiguous_preview_or_unexpected_suffix_is_rejected() {
    for (count, preview) in [(54, 53), (55, 54), (56, 54)] {
        let mut rows = history(count);
        rows[preview - 1].name = "OrchestrationV2".into();
        if count == 56 {
            rows[54].name = "RemoveRedundantProjectionIndexes".into();
        }
        assert!(reconcile_v2_preview_plan(&rows).is_err());
    }
    let mut rows = history(54);
    rows[53].name = "OrchestrationV2".into();
    rows[52].name = "OrchestrationV2".into();
    assert!(reconcile_v2_preview_plan(&rows).is_err());
    rows.remove(52);
    assert!(validate_migration_ledger(&rows).is_err());
}
