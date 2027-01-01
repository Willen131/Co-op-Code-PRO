//! Resume from changed aggregate keys. Read the current shells in the same
//! transaction as the high water, without decoding the event bodies.
use super::*;
use crate::projection_sql_shell::{
    application_watermarks, build_shell_threads_for_ids, query_shell_projects,
};
use coop_orchestrator::paging::{
    MAX_CHANGED_AGGREGATES, SHELL_REPLAY_PAYLOAD_BUDGET_BYTES, SHELL_RESUME_MAX_GAP,
};
use coop_primitives::EventSequence;
use coop_server_runtime::{ShellChangeEntry, ShellChangeLog};
use rusqlite::Connection;
use std::collections::HashMap;

#[derive(Clone, Copy, Default)]
pub(crate) struct Omissions {
    pub idle: bool,
    pub older: bool,
}

impl Omissions {
    // Changed keys carry only the post-image. There is no deletion event for a
    // thread that moved outside the requested slice. Rebuild that slice rather
    // than inventing a tombstone or advancing a stale older-settled count.
    fn needs_snapshot(self, row: &Value) -> bool {
        (self.idle && row["lineage"]["relationshipToParent"] == "subagent")
            || (self.older && row["settledOverride"] == "settled")
    }
}

pub(crate) fn http_resumable(
    sqlite: &SqliteKernel,
    after: u64,
    id: &str,
    omissions: Omissions,
) -> Result<bool, GatewayError> {
    sqlite
        .read(|db| {
            let Some((_, entries)) = changes(db, None, after, id)? else {
                return Ok(false);
            };
            Ok(project_changes(db, entries, omissions)?.is_some())
        })
        .map_err(resume::internal)
}

pub(super) fn replay(
    shell: &ShellStore,
    after: u64,
    id: &str,
    omissions: Omissions,
) -> Result<Option<(u64, Vec<Value>)>, GatewayError> {
    shell
        .sqlite()
        .read(|db| {
            let Some((high, entries)) = changes(db, shell.changes_for_log(id), after, id)? else {
                return Ok(None);
            };
            let Some(mut frames) = project_changes(db, entries, omissions)? else {
                return Ok(None);
            };
            frames.push(resume::marker(&json!(id), high));
            Ok(Some((high, frames)))
        })
        .map_err(resume::internal)
}

fn project_changes(
    db: &Connection,
    entries: Vec<ShellChangeEntry>,
    omissions: Omissions,
) -> rusqlite::Result<Option<Vec<Value>>> {
    if entries.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let mut thread_ids = Vec::new();
    let mut project_ids = Vec::new();
    for entry in &entries {
        match entry.aggregate_kind.as_str() {
            "thread" => thread_ids.push(entry.aggregate_id.clone()),
            "project" => project_ids.push(entry.aggregate_id.clone()),
            _ => return Ok(None),
        }
    }
    let mut threads = indexed(build_shell_threads_for_ids(db, &thread_ids)?);
    let mut projects = indexed(query_shell_projects(db, Some(&project_ids))?);
    let mut remaining = SHELL_REPLAY_PAYLOAD_BUDGET_BYTES;
    let mut frames = Vec::with_capacity(entries.len() + 1);
    for entry in entries {
        let key = entry.aggregate_id;
        let sequence = entry.sequence.as_i64();
        let frame = if entry.aggregate_kind == "project" {
            if let Some(project) = projects.remove(&key) {
                let mut frame = json!({"kind":"project.updated","sequence":sequence});
                frame["project"] = project;
                frame
            } else {
                json!({"kind":"project.removed","sequence":sequence,"projectId":key})
            }
        } else if let Some(thread) = threads.remove(&key) {
            if omissions.needs_snapshot(&thread) {
                return Ok(None);
            }
            let location = if thread["archivedAt"].is_null() {
                "active"
            } else {
                "archive"
            };
            let mut frame =
                json!({"kind":"thread.updated","sequence":sequence,"location":location});
            frame["thread"] = thread;
            frame
        } else {
            // A filtered-out row isn't deletion. Only a durable tombstone proves it.
            let deleted: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_deleted_thread_ids WHERE thread_id=?1)",
                [&key], |r|r.get(0),
            )?;
            if !deleted {
                return Ok(None);
            }
            json!({"kind":"thread.removed","sequence":sequence,"threadId":key,"location":"active"})
        };
        if !resume::charge(&mut remaining, &frame) {
            return Ok(None);
        }
        frames.push(frame);
    }
    Ok(Some(frames))
}

fn indexed(rows: Vec<Value>) -> HashMap<String, Value> {
    rows.into_iter()
        .filter_map(|row| Some((row["id"].as_str()?.to_owned(), row)))
        .collect()
}

fn changes(
    db: &Connection,
    log: Option<&ShellChangeLog>,
    after: u64,
    id: &str,
) -> rusqlite::Result<Option<(u64, Vec<ShellChangeEntry>)>> {
    if coop_sqlite::event_log_id(db)? != id {
        return Ok(None);
    }
    let (high, pruned) = application_watermarks(db)?;
    if after > high {
        return Ok(None);
    }
    if after == high {
        return Ok(Some((high, Vec::new())));
    }
    if let Some(log) = log
        && let (Ok(start), Ok(end)) = (i64::try_from(after), i64::try_from(high))
        && let Some(entries) = log.changes_through(EventSequence(start), EventSequence(end))
        && entries.len() <= MAX_CHANGED_AGGREGATES
    {
        return Ok(Some((high, entries)));
    }
    // A cold server or publication lag can still recover a short, intact gap.
    // Reject holes, including legacy-only events, rather than advancing over them.
    if after < pruned || high - after > SHELL_RESUME_MAX_GAP {
        return Ok(None);
    }
    let mut stmt = db.prepare("SELECT sequence,aggregate_kind,stream_id,octet_length(payload_json)
        FROM orchestration_events INDEXED BY idx_orchestration_events_application_high_water
        WHERE (aggregate_kind='project' OR (application_event_version=2 AND aggregate_kind='thread'))
            AND sequence>?1 AND sequence<=?2 ORDER BY sequence")?;
    let mut rows = stmt.query((after, high))?;
    let mut latest = HashMap::new();
    let mut remaining = SHELL_REPLAY_PAYLOAD_BUDGET_BYTES;
    let mut last = after;
    while let Some(row) = rows.next()? {
        let sequence: u64 = row.get(0)?;
        if sequence != last + 1 {
            return Ok(None);
        }
        last = sequence;
        let Some(left) = remaining.checked_sub(row.get(3)?) else {
            return Ok(None);
        };
        remaining = left;
        latest.insert(
            (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
            row.get::<_, i64>(0)?,
        );
        if latest.len() > MAX_CHANGED_AGGREGATES {
            return Ok(None);
        }
    }
    if last != high {
        return Ok(None);
    }
    let mut entries: Vec<_> = latest
        .into_iter()
        .map(|((aggregate_kind, aggregate_id), seq)| ShellChangeEntry {
            aggregate_kind,
            aggregate_id,
            sequence: EventSequence(seq),
        })
        .collect();
    entries.sort_by_key(|e| e.sequence);
    Ok(Some((high, entries)))
}
