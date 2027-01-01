//! Avoid copying tools' inputs, command lines or responses into the parent context.
use super::*;
use coop_server_runtime::{CommandOutputHub, output_hub::CommandWait};
use std::collections::HashSet;

const TOOL_KINDS: &[&str] = &[
    "command_execution",
    "dynamic_tool",
    "file_change",
    "file_search",
    "web_search",
];

pub(super) struct Progress {
    fields: Value,
    last_ms: Option<i64>,
    commands: HashSet<String>,
}

impl Progress {
    pub(super) fn merge(mut self, hub: &CommandOutputHub, thread: &str) -> Value {
        let activity = hub.activity(thread, &self.commands);
        if let Some(ms) = activity.last_output_ms.and_then(|t| i64::try_from(t).ok())
            && Some(ms) > self.last_ms
        {
            let iso = crate::auth_schema::format_unix_secs_rfc3339(ms / 1000);
            self.fields["lastActivityAt"] =
                json!(format!("{}.{:03}Z", iso.trim_end_matches('Z'), ms % 1000));
            self.fields["lastActivity"] = json!("command_execution (running)");
        }
        if let Some(wait @ CommandWait::BuildLock) = activity.waiting {
            self.fields["waitingReason"] = json!("build_lock");
            self.fields["waitingDetail"] = json!(wait.detail());
        }
        self.fields
    }
}

pub(super) fn read(db: &rusqlite::Connection, tid: &str, run: &str) -> rusqlite::Result<Progress> {
    let mut query = db.prepare_cached(
        "SELECT type,status,updated_at,turn_item_id,
                    cast(round(unixepoch(updated_at,'subsec')*1000) as integer),ordinal
             FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND run_id=?2",
    )?;
    let mut rows = query.query((tid, run))?;
    let mut completed = 0_u64;
    let mut active = 0_u64;
    let mut commands = HashSet::new();
    let mut latest = None;
    let mut last_at: Option<String> = None;
    let mut last = None;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let status: String = row.get(1)?;
        if TOOL_KINDS.contains(&kind.as_str()) {
            match status.as_str() {
                "completed" | "failed" => completed += 1,
                "pending" | "running" | "waiting" | "queued" | "starting" | "in_progress" => {
                    active += 1;
                    if kind == "command_execution" {
                        commands.insert(row.get::<_, String>(3)?);
                    }
                }
                _ => {}
            }
        }
        let Some(at) = row.get::<_, Option<i64>>(4)? else {
            continue;
        };
        let stamp = (at, row.get::<_, i64>(5)?);
        if Some(stamp) < latest || kind == "user_message" {
            continue;
        }
        latest = Some(stamp);
        last_at = row.get(2)?;
        last = Some((kind, status, row.get::<_, String>(3)?));
    }
    let (start, status, elapsed, start_ms): (String, String, i64, Option<i64>) = db.query_row(
        "WITH current AS (
                SELECT coalesce(json_extract(payload_json,'$.workStartedAt'),
                         json_extract(payload_json,'$.startedAt'),requested_at) AS start,
                       status,coalesce(completed_at,'now') AS finish
                FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2)
             SELECT start,status,cast(max(0,coalesce(round(
                 (unixepoch(finish,'subsec')-unixepoch(start,'subsec'))*1000),0)) AS integer),
                    cast(round(unixepoch(start,'subsec')*1000) as integer)
             FROM current",
        (tid, run),
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let label = if let Some((kind, state, id)) = last {
        // Parsing a large tool payload is only necessary for the most recent item.
        let name = if kind == "dynamic_tool" {
            db.query_row(
                "SELECT substr(json_extract(payload_json,'$.toolName'),1,128)
                     FROM orchestration_v2_projection_turn_items WHERE turn_item_id=?1",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )?
            .filter(|name| !name.trim().is_empty() && !name.contains(char::is_control))
        } else {
            None
        };
        format!("{} ({state})", name.unwrap_or(kind))
    } else {
        status
    };
    Ok(Progress {
        commands,
        last_ms: latest.map(|(at, _)| at).or(start_ms),
        fields: json!({
            "completedToolCalls":completed, "activeToolCalls":active,
            "lastActivityAt":last_at.unwrap_or(start), "lastActivity":label,
            "elapsedMs":elapsed
        }),
    })
}
