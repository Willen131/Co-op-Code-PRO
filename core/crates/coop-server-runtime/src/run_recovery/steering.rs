//! Promotion moved the user input onto the live run. Only an unclaimed
//! effect proves that the provider could not have received it.
use super::{CommitCommandInput, EventSink, SqliteError, Transaction, Value, reject};
use crate::event_sink::{CommitTxOutput, command::steering::restore};

pub(super) const UNKNOWN: &str = "Steering delivery unconfirmed after claim";

pub(super) fn before_stop(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    runs: &[String],
    hold: bool,
    descendant: bool,
) -> Result<(), SqliteError> {
    let mut stmt = tx.prepare_cached(
        "SELECT effect_id,payload_json,status='pending' AND attempt_count=0
         FROM orchestration_v2_effect_outbox WHERE thread_id=?1
           AND effect_type='provider-turn.steer' AND status IN ('pending','running')
         ORDER BY rowid",
    )?;
    let rows = stmt
        .query_map([&input.aggregate_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, raw, unclaimed) in rows {
        let effect: Value = serde_json::from_str(&raw).map_err(reject)?;
        let Some(target) = effect["runId"].as_str() else {
            continue;
        };
        if !hold && !runs.iter().any(|id| id == target) {
            continue;
        }
        if !unclaimed {
            // The normal cancellation filter still owns the status and hook IDs.
            tx.execute(
                "UPDATE orchestration_v2_effect_outbox SET last_error=?2 WHERE effect_id=?1",
                (id, UNKNOWN),
            )?;
        } else if !descendant && effect["queuedRunId"].is_string() {
            // Cascaded stops cancel the entire child queue.
            restore(tx, input, target, &effect, hold)?;
        }
    }
    Ok(())
}

// RETURNING observes the updated row. Only a pending first attempt clears
// the error and returns a payload for restoration.
pub(super) const CANCEL: &str = "UPDATE orchestration_v2_effect_outbox
    SET status='cancelled',lease_owner=NULL,lease_expires_at=NULL,updated_at=?1,completed_at=?1,
        last_error=CASE WHEN effect_type<>'provider-turn.steer' THEN last_error
                        WHEN status='pending' AND attempt_count=0 THEN NULL ELSE ?2 END
    WHERE status IN ('pending','running')";
pub(super) const RETURN_STEER: &str = "RETURNING thread_id,
    CASE WHEN effect_type='provider-turn.steer' AND last_error IS NULL THEN payload_json END";

pub(super) fn boot(tx: &Transaction<'_>, now: &str) -> Result<(), SqliteError> {
    let timestamp = crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(now);
    let mut stmt = tx.prepare(&format!(
        "{CANCEL} AND effect_type='provider-turn.steer' {RETURN_STEER}"
    ))?;
    let mut rows = stmt.query((timestamp, UNKNOWN))?;
    while let Some(row) = rows.next()? {
        stage(tx, now, row)?;
    }
    Ok(())
}

pub(super) fn stage(
    tx: &Transaction<'_>,
    now: &str,
    row: &rusqlite::Row<'_>,
) -> Result<Option<CommitTxOutput>, SqliteError> {
    let Some(raw) = row.get::<_, Option<String>>(1)? else {
        return Ok(None);
    };
    let effect: Value = serde_json::from_str(&raw).map_err(reject)?;
    let Some(target) = effect["runId"]
        .as_str()
        .filter(|_| effect["queuedRunId"].is_string())
    else {
        return Ok(None);
    };
    // This prefix keeps the deferred sweep from treating recovery itself as
    // a post-boot user write and skipping the interrupted target.
    let thread: String = row.get(0)?;
    let mut input = super::sweep::recovery_input(&thread, now, "recover-bg");
    input.command_type = "provider.steering.finish".into();
    restore(tx, &mut input, target, &effect, false)?;
    Ok(Some(EventSink::stage_command(tx, input, None, None)?))
}
