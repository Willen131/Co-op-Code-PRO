//! All resume decisions, including the watermark sent in the marker, are
//! made against one pinned SQLite snapshot. Subscribe before entering it.
use super::*;
use crate::projection_sql_shell::application_watermarks;
use coop_contracts::OrchestrationDomainEvent;
use coop_orchestrator::paging::{
    THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES as BYTE_LIMIT,
    THREAD_RESUME_MAX_REPLAY_EVENTS as ROW_LIMIT, is_fork_history_replacement_event,
};
use rusqlite::{Connection, OptionalExtension};

// Prices depend on the requested model and the merged metering rows, which
// need not be present together in the last provider event. Refresh on settlement
// for both live delivery and replay, keeping streamed partial updates incremental.
pub(super) fn needs_projection(event: &OrchestrationDomainEvent) -> bool {
    if event.event_type == "provider-turn.updated"
        && matches!(
            event.payload["status"].as_str(),
            Some("completed" | "failed" | "interrupted" | "cancelled")
        )
        && ["turnTokenUsage", "tokenUsage"].iter().any(|key| {
            let usage = &event.payload[*key];
            usage["inputTokens"].is_u64() || usage["outputTokens"].is_u64()
        })
    {
        return true;
    }
    (event.event_type == "thread.metadata-updated" && event.base.id.ends_with(":lineage-refresh"))
        || (matches!(event.event_type.as_str(), "provider-turn.updated" | "run.updated")
            && event.payload["status"] == "rolled_back")
        || coop_server_runtime::event_sink_sql::skills::has_usage(event)
}

pub(super) fn cursor(payload: &Value) -> Option<(u64, &str)> {
    if payload["requestCompletionMarker"] != true {
        return None;
    }
    Some((
        payload["afterSequence"].as_u64()?,
        payload["eventLogId"].as_str().filter(|id| !id.is_empty())?,
    ))
}

pub(super) fn marker(id: &Value, sequence: u64) -> Value {
    json!({"kind":"synchronized","eventLogId":id,"sequence":sequence})
}

pub(super) fn internal(err: coop_sqlite::SqliteError) -> GatewayError {
    GatewayError::Internal {
        reason: err.to_string(),
    }
}

// The full and bounded loaders own their own read transactions. An identity
// rotation between either fence invalidates the entire result.
pub(crate) fn identified_snapshot(
    sqlite: &SqliteKernel,
    load: impl FnOnce() -> Result<Value, GatewayError>,
) -> Result<Value, GatewayError> {
    let identity = || {
        sqlite
            .read(|db| Ok(coop_sqlite::event_log_id(db)?))
            .map_err(internal)
    };
    let id = identity()?;
    let mut snapshot = load()?;
    if identity()? != id {
        return Err(GatewayError::ServiceUnavailable {
            reason: "event log changed during snapshot".into(),
        });
    }
    snapshot["eventLogId"] = Value::String(id);
    Ok(snapshot)
}

// Check the whole batch before fetching even one payload. octet_length on a
// SQLite column uses the record header, including for a multi-MiB TEXT value.
pub(super) const THREAD_SEQUENCE: &str = "
    SELECT COUNT(*), COALESCE(SUM(raw_bytes),0), COALESCE(SUM(header_bytes),0)
    FROM (
        SELECT octet_length(payload_json) AS raw_bytes,
               octet_length(metadata_json)+octet_length(event_type) AS header_bytes
        FROM orchestration_events INDEXED BY idx_orchestration_events_agent_stream_sequence
        WHERE application_event_version=2 AND aggregate_kind='thread' AND stream_id=?1
            AND sequence>?2 ORDER BY sequence LIMIT ?3
    )";

pub(super) const THREAD_LEGACY: &str = "
    SELECT COALESCE((SELECT MAX(sequence) FROM orchestration_v2_events WHERE thread_id=?1),0)
    FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL";

pub(super) fn thread(
    sqlite: &SqliteKernel,
    thread_id: &str,
    after: u64,
    id: &str,
) -> Result<Option<(u64, Vec<Value>)>, GatewayError> {
    sqlite
        .read(|db| {
            if coop_sqlite::event_log_id(db)? != id {
                return Ok(None);
            }
            let (high, pruned) = application_watermarks(db)?;
            if after > high || after < pruned {
                return Ok(None);
            }
            let legacy = db
                .query_row(THREAD_LEGACY, [thread_id], |row| row.get::<_, u64>(0))
                .optional()?;
            if legacy.is_none_or(|seq| seq > after) {
                return Ok(None);
            }
            // A planned deferred build is not a storage failure. Unexpected
            // index loss must reach the client's bounded retry / repair path.
            if sqlite.deferred_indexes_remaining() != 0
                && !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index'
                     AND name='idx_orchestration_events_agent_stream_sequence')",
                    [],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(None);
            }
            let Some(mut frames) = read_events(db, thread_id, after)? else {
                return Ok(None);
            };
            frames.push(marker(&json!(id), high));
            Ok(Some((high, frames)))
        })
        .map_err(internal)
}

fn read_events(
    db: &Connection,
    thread_id: &str,
    after: u64,
) -> rusqlite::Result<Option<Vec<Value>>> {
    let (count, raw, headers): (usize, usize, usize) =
        db.query_row(THREAD_SEQUENCE, (thread_id, after, ROW_LIMIT + 1), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    if count > ROW_LIMIT || raw.saturating_add(headers) > BYTE_LIMIT {
        return Ok(None);
    }
    let mut frames = Vec::with_capacity(count + 1);
    if count == 0 {
        return Ok(Some(frames));
    }
    let mut stmt = db.prepare(
        "
        SELECT sequence,event_type,metadata_json,payload_json
        FROM orchestration_events INDEXED BY idx_orchestration_events_agent_stream_sequence
        WHERE application_event_version=2 AND aggregate_kind='thread' AND stream_id=?1
            AND sequence>?2 ORDER BY sequence LIMIT ?3",
    )?;
    let mut rows = stmt.query((thread_id, after, ROW_LIMIT))?;
    let mut remaining = BYTE_LIMIT;
    while let Some(row) = rows.next()? {
        let Ok(base) = serde_json::from_slice(row.get_ref(2)?.as_bytes()?) else {
            return Ok(None);
        };
        let Ok(payload) = serde_json::from_slice(row.get_ref(3)?.as_bytes()?) else {
            return Ok(None);
        };
        let mut event = OrchestrationDomainEvent {
            base,
            event_type: row.get(1)?,
            payload,
        };
        if !event.is_known_type()
            || event.base.thread_id != thread_id
            || is_fork_history_replacement_event(&event)
            || needs_projection(&event)
            || matches!(
                event.event_type.as_str(),
                "thread.created" | "thread.deleted"
            )
        {
            return Ok(None);
        }
        // The sink stores patches but publishes complete app-thread rows.
        // Only the final event may borrow the current projection as its post-image.
        if event.event_type.starts_with("thread.")
            && !matches!(
                event.event_type.as_str(),
                "thread.visited" | "thread.visit-recorded" | "thread.pull-request-link-updated"
            )
        {
            if frames.len() + 1 != count {
                return Ok(None);
            }
            let raw: Option<String> = db
                .query_row(
                    "SELECT payload_json FROM orchestration_v2_projection_threads
                    WHERE thread_id=?1 AND octet_length(payload_json)<=?2",
                    (thread_id, BYTE_LIMIT),
                    |r| r.get(0),
                )
                .optional()?;
            let Some(full) = raw.and_then(|s| serde_json::from_str(&s).ok()) else {
                return Ok(None);
            };
            event.payload = full;
        }
        let frame = forward::event_frame(row.get(0)?, forward::project_live_event(&event));
        if !charge(&mut remaining, &frame) {
            return Ok(None);
        }
        frames.push(frame);
    }
    Ok(Some(frames))
}

// Count serialized bytes without allocating a second encoded copy.
pub(super) fn charge(remaining: &mut usize, frame: &Value) -> bool {
    struct Budget<'a>(&'a mut usize);
    impl std::io::Write for Budget<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            *self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(std::io::ErrorKind::WriteZero)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Budget(remaining), frame).is_ok()
}

#[cfg(test)]
#[tokio::test]
async fn child_creation_invalidates_parent_resume_without_invalidating_other_streams()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_contracts::OrchestrationCommand;
    use coop_orchestrator::CommandEnvelope;
    use coop_server_runtime::{CommitCommandInput, EventSink};

    struct Home(PathBuf);
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let path = std::env::temp_dir().join(format!("lineage-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let db = Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?);
    let sink = EventSink::new(db.clone());
    let now = "2026-12-01T00:00:00Z";
    let create = |id: &str| -> Result<_, Box<dyn std::error::Error>> {
        Ok(sink.decide_and_commit(CommandEnvelope {
            command_id: format!("create-{id}"), thread_id: id.into(), occurred_at: now.into(),
            command: OrchestrationCommand {
                command_type: "thread.create".into(),
                fields: serde_json::from_value(json!({"projectId":"p","title":id,
                    "providerInstanceId":"codex","runtimeMode":"full-access","interactionMode":"default"}))?,
            },
            existing_receipt: None, max_runtime_mode_ceiling: None, parent_read_only: false,
        })?)
    };
    create("other")?;
    let parent = create("parent")?;
    let after = u64::try_from(parent.result_sequence.as_i64())?;
    let id = db.read(|conn| Ok(coop_sqlite::event_log_id(conn)?))?;
    let mut event = parent
        .events
        .into_iter()
        .find(|row| row.event.event_type == "thread.created")
        .ok_or("no created thread")?
        .event;
    event.base.id = "evt:create-child".into();
    event.base.thread_id = "child".into();
    event.payload["id"] = json!("child");
    event.payload["lineage"] = json!({"rootThreadId":"parent","parentThreadId":"parent","relationshipToParent":"subagent"});
    let result = sink
        .commit_command(CommitCommandInput {
            command_id: "create-child".into(),
            command_type: "thread.create".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: "child".into(),
            occurred_at: now.into(),
            actor_kind: "user".into(),
            events: vec![event],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await?;
    assert!(thread(&db, "parent", after, &id)?.is_none());
    let high = u64::try_from(result.result_sequence.as_i64())?;
    for (tid, cursor) in [("other", after), ("parent", high)] {
        let (seq, frames) = thread(&db, tid, cursor, &id)?.ok_or("unnecessary snapshot")?;
        assert_eq!(seq, high);
        assert_eq!(frames, [marker(&json!(id), high)]);
    }
    Ok(())
}
