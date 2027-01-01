//! Receipt upsert and outbox enqueue/cancel SQL macros shared with `event_sink_sql`.

/// Live provider I/O leases have no timeout. Fence them in the same transaction
/// as the terminal run projection, including responses without a payload runId.
pub(crate) fn cancel_terminal_replies(
    tx: &rusqlite::Transaction<'_>,
    events: &[super::SequencedEvent],
    now: &str,
) -> Result<Vec<String>, coop_sqlite::SqliteError> {
    let mut cancelled = Vec::new();
    for entry in events {
        let event = &entry.event;
        if event.event_type != "run.updated"
            || !matches!(
                event.payload["status"].as_str(),
                Some("completed" | "failed" | "interrupted" | "cancelled")
            )
        {
            continue;
        }
        let Some(run) = event.payload["id"]
            .as_str()
            .or(event.base.run_id.as_deref())
        else {
            continue;
        };
        let mut stmt = tx.prepare_cached(
            "UPDATE orchestration_v2_effect_outbox
             SET status='cancelled',lease_owner=NULL,updated_at=?3,completed_at=?3,
                 last_error='owning run terminated'
             WHERE thread_id=?1 AND status='running' AND lease_owner=?2
               AND lease_expires_at IS NULL
               AND effect_type IN ('provider-turn.steer','runtime-request.respond')
             RETURNING effect_id",
        )?;
        for id in stmt.query_map((&event.base.thread_id, run, now), |r| r.get::<_, String>(0))? {
            cancelled.push(id?);
        }
    }
    Ok(cancelled)
}

macro_rules! sql_upsert_receipt {
    ($tx:expr, $cmd_id:expr, $agg_kind:expr, $agg_id:expr, $cmd_type:expr, $acc_at:expr, $seq:expr, $status:expr, $err:expr) => {{
        $tx.execute(
            "INSERT INTO orchestration_command_receipts \
             (command_id, aggregate_kind, aggregate_id, accepted_at, result_sequence, status, error, command_type) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT(command_id) DO UPDATE SET \
              result_sequence = excluded.result_sequence, \
              status = excluded.status, \
              error = excluded.error",
            (
                $cmd_id,
                $agg_kind,
                $agg_id,
                $acc_at,
                $seq,
                crate::event_sink_sql::status_str($status),
                $err,
                $cmd_type,
            ),
        )?;
    }};
}

macro_rules! sql_enqueue_outbox {
    ($tx:expr, $cmd_id:expr, $now_iso:expr, $effects:expr) => {{
        for eff in $effects {
            let payload_json = serde_json::to_string(&eff.payload).map_err(|e| {
                coop_sqlite::SqliteError::WriteRejected {
                    reason: format!("serialize outbox payload: {e}"),
                }
            })?;
            $tx.execute(
                "INSERT INTO orchestration_v2_effect_outbox \
                 (effect_id, command_id, thread_id, effect_type, payload_json, status, \
                  attempt_count, available_at, lease_owner, lease_expires_at, \
                  created_at, updated_at, completed_at, last_error) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0, ?6, NULL, NULL, ?6, ?6, NULL, NULL)",
                (
                    eff.effect_id.as_str(),
                    $cmd_id,
                    eff.thread_id.as_str(),
                    eff.effect_type.as_str(),
                    payload_json.as_str(),
                    $now_iso,
                ),
            )?;
        }
    }};
}

macro_rules! sql_cancel_outbox {
    ($tx:expr, $filter:expr, $now_iso:expr) => {{
        let mut cancelled = Vec::new();
        for effect_id in &$filter.effect_ids {
            let changed = $tx.execute(
                "UPDATE orchestration_v2_effect_outbox \
                 SET status = 'cancelled', updated_at = ?1, completed_at = ?1, lease_owner=NULL, lease_expires_at=NULL \
                 WHERE effect_id = ?2 AND thread_id = ?3 AND status IN ('pending', 'running')",
                ($now_iso, effect_id.as_str(), $filter.thread_id.as_str()),
            )?;
            if changed > 0 {
                cancelled.push(effect_id.clone());
            }
        }
        for effect_type in &$filter.effect_types {
            let mut stmt = $tx.prepare(
                "SELECT effect_id FROM orchestration_v2_effect_outbox \
                 WHERE thread_id = ?1 AND effect_type = ?2 AND status IN ('pending', 'running')",
            )?;
            let ids: Vec<String> = stmt
                .query_map(($filter.thread_id.as_str(), effect_type.as_str()), |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for id in ids {
                let changed = $tx.execute(
                    "UPDATE orchestration_v2_effect_outbox \
                      SET status = 'cancelled', updated_at = ?1, completed_at = ?1, lease_owner=NULL, lease_expires_at=NULL \
                     WHERE effect_id = ?2 AND status IN ('pending', 'running')",
                    ($now_iso, id.as_str()),
                )?;
                if changed > 0 && !cancelled.contains(&id) {
                    cancelled.push(id);
                }
            }
        }
        cancelled
    }};
}

pub(crate) use sql_cancel_outbox;
pub(crate) use sql_enqueue_outbox;
pub(crate) use sql_upsert_receipt;
