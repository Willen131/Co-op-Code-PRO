//! @layer L1
//! @purpose Validate Effect history and plan collision-free preview renumbering
//! @invariants Never replay OrchestrationV2 or overwrite an occupied migration id
//! @public-surface MigrationLedgerEntry, PreviewPlan, reconcile_v2_preview_plan, validate_migration_ledger

use crate::{BASELINE_107_MIGRATIONS as BASELINE, SqliteError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationLedgerEntry {
    pub migration_id: i64,
    pub created_at: String,
    pub name: String,
}

/// In one transaction execute these migrations, move existing rows in order
/// (preserving created_at), then insert only the executed ids and names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewPlan {
    pub execute: &'static [(i64, &'static str)],
    pub moves: Vec<(i64, i64)>,
}

fn invalid(id: i64, expected: &str, found: Option<&MigrationLedgerEntry>) -> SqliteError {
    SqliteError::BadMigrationState {
        migration_id: id,
        expected: expected.into(),
        found: found.map(|entry| entry.name.clone()),
    }
}

/// Check just the preview suffix. Startup must also validate the full prefix.
pub fn reconcile_v2_preview_plan(
    history: &[MigrationLedgerEntry],
) -> Result<Option<PreviewPlan>, SqliteError> {
    let Some(preview) = history
        .iter()
        .find(|row| matches!(row.migration_id, 53 | 54) && row.name == BASELINE[54].1)
    else {
        return Ok(None);
    };
    let id = preview.migration_id;
    let mut seen = [false; 3];
    for row in history.iter().filter(|row| row.migration_id >= 53) {
        let expected = match row.migration_id {
            n if n == id => BASELINE[54].1,
            53 if id == 54 => BASELINE[52].1,
            55 if id == 54 => BASELINE[55].1,
            _ => {
                return Err(invalid(
                    row.migration_id,
                    "no extra preview rows",
                    Some(row),
                ));
            }
        };
        let slot = &mut seen[(row.migration_id - 53) as usize];
        if *slot || row.name != expected {
            return Err(invalid(row.migration_id, expected, Some(row)));
        }
        *slot = true;
    }
    let mut moves = Vec::with_capacity(2);
    if seen[2] {
        moves.push((55, 56));
    }
    moves.push((id, 55));
    Ok(Some(PreviewPlan {
        execute: &BASELINE[(id - 1) as usize..54],
        moves,
    }))
}

/// Accept an empty database or a contiguous prefix. Missing trailing rows
/// are pending. Unknown future ids and pre-55 drift block takeover as well.
pub fn validate_migration_ledger(
    history: &[MigrationLedgerEntry],
) -> Result<Option<PreviewPlan>, SqliteError> {
    let plan = reconcile_v2_preview_plan(history)?;
    let mut ordered: Vec<_> = history.iter().collect();
    ordered.sort_unstable_by_key(|row| row.migration_id);
    for (index, row) in ordered.into_iter().enumerate() {
        let Some(&(id, name)) = BASELINE.get(index) else {
            return Err(invalid(row.migration_id, "end of baseline", Some(row)));
        };
        if row.migration_id > id {
            return Err(invalid(id, name, None));
        }
        if row.migration_id < id {
            return Err(invalid(row.migration_id, "unique positive id", Some(row)));
        }
        if (id < 53 || plan.is_none()) && row.name != name {
            return Err(invalid(id, name, Some(row)));
        }
    }
    Ok(plan)
}
