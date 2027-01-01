use super::{EventSink, Path, ProviderExecution, Value, json};
use coop_sqlite::SqliteError;
use coop_vcs::{VcsEngine, checkpoint_ref_for_scope};
use rusqlite::OptionalExtension;

// A scope can skip turns. Rollback can also hide runs outside the scope
// whose checkpoints were marked stale. The ordinal-zero baseline has no run.
const PREVIOUS_READY: &str = "
    SELECT c.ordinal_within_scope, json_extract(c.payload_json,'$.ref')
    FROM orchestration_v2_projection_checkpoints c
    WHERE c.thread_id=?1 AND c.scope_id=?2 AND c.ordinal_within_scope<?3
      AND c.status='ready'
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_runs r
        WHERE r.run_id=c.run_id AND r.thread_id=c.thread_id AND r.status='rolled_back')
    ORDER BY c.ordinal_within_scope DESC LIMIT 1";

impl ProviderExecution {
    /// Select the same verified baseline for a captured summary and its single-turn patch.
    pub fn previous_ready_checkpoint(
        db: &rusqlite::Connection,
        thread: &str,
        scope: &str,
        ordinal: u64,
    ) -> Result<Option<(u64, String)>, SqliteError> {
        let previous = db
            .query_row(PREVIOUS_READY, (thread, scope, ordinal), |row| {
                Ok((row.get::<_, u64>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .optional()?;
        Ok(match previous {
            Some((n, Some(reference))) if reference == checkpoint_ref_for_scope(scope, n) => {
                Some((n, reference))
            }
            Some((previous, _)) => {
                tracing::warn!(thread, scope, ordinal, previous, "Invalid baseline ref");
                None
            }
            None => {
                tracing::warn!(thread, scope, ordinal, "No ready checkpoint baseline found");
                None
            }
        })
    }
}

pub(super) async fn summaries(
    sink: &EventSink,
    cwd: &Path,
    thread: &str,
    scope: &str,
    ordinal: u64,
    reference: &str,
) -> Vec<Value> {
    let previous = sink
        .kernel()
        .read(|db| ProviderExecution::previous_ready_checkpoint(db, thread, scope, ordinal));
    let (previous, from) = match previous {
        Ok(Some(previous)) => previous,
        Ok(None) => return Vec::new(),
        Err(error) => {
            tracing::warn!(thread, scope, ordinal, %error, "Checkpoint baseline lookup failed");
            return Vec::new();
        }
    };
    let diff = match VcsEngine::new()
        .diff_checkpoints(cwd, &from, reference)
        .await
    {
        Ok(diff) => diff,
        Err(error) => {
            tracing::warn!(thread, scope, ordinal, previous, %error, "Checkpoint diff failed");
            return Vec::new();
        }
    };
    diff.files
        .into_iter()
        .map(|file| {
            let mut summary = json!({
                "path": file.path,
                "kind": file.kind,
                "additions": file.insertions.unwrap_or_default(),
                "deletions": file.deletions.unwrap_or_default(),
            });
            if let Some(old_path) = file.old_path {
                summary["oldPath"] = Value::String(old_path);
            }
            summary
        })
        .collect()
}

#[cfg(test)]
#[path = "checkpoint_files_tests.rs"]
mod tests;
