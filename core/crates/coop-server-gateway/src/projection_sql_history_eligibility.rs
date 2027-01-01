//! Resolve work ownership from the projection tables. Turn item bodies generally
//! carry neither run status nor attempt status.
use std::collections::HashMap;

use rusqlite::{Connection, Statement};
use serde::Deserialize;

#[derive(PartialEq, Eq)]
pub(super) struct GroupId {
    run: String,
    attempt: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemFlags {
    #[serde(alias = "runAttemptId")]
    attempt_id: Option<String>,
    persistent_output: Option<bool>,
    status: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Default)]
struct Run {
    completed: bool,
    blocked: Option<bool>,
    by_root: HashMap<String, String>,
    attempts: HashMap<String, String>,
}

impl Run {
    fn load(conn: &Connection, thread: &str, run: &str, completed: bool) -> rusqlite::Result<Self> {
        let mut state = Self {
            completed,
            ..Self::default()
        };
        let mut attempts = conn.prepare_cached(
            "SELECT attempt_id, root_node_id, status FROM orchestration_v2_projection_run_attempts
             WHERE thread_id=?1 AND run_id=?2 ORDER BY attempt_ordinal",
        )?;
        let mut rows = attempts.query((thread, run))?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            state.by_root.insert(row.get(1)?, id.clone());
            state.attempts.insert(id, row.get(2)?);
        }
        Ok(state)
    }

    fn group(&self, item: Candidate) -> Option<GroupId> {
        let root_attempt = item.root.as_ref().and_then(|id| self.by_root.get(id));
        let explicit = item
            .provider_attempt
            .as_ref()
            .or(item.flags.attempt_id.as_ref());
        if let (Some(a), Some(b)) = (root_attempt, explicit)
            && a != b
        {
            return None;
        }
        let attempt = root_attempt.or(explicit).or_else(|| {
            if self.completed && self.attempts.len() == 1 {
                self.attempts.keys().next()
            } else {
                None
            }
        });
        let eligible = match attempt {
            Some(id) => match self.attempts.get(id).map(String::as_str) {
                // Only a positively identified superseded attempt can be
                // folded while its replacement is running.
                Some("superseded") => true,
                Some("completed") => self.completed,
                _ => false,
            },
            None => self.completed && self.attempts.is_empty(),
        };
        eligible.then(|| GroupId {
            run: item.run,
            attempt: attempt.cloned(),
        })
    }
}

struct Candidate {
    run: String,
    root: Option<String>,
    provider_attempt: Option<String>,
    flags: ItemFlags,
}

pub(super) struct Eligibility<'a> {
    conn: &'a Connection,
    lookup: Statement<'a>,
    runs: HashMap<String, Run>,
}

impl<'a> Eligibility<'a> {
    pub(super) fn new(conn: &'a Connection) -> rusqlite::Result<Self> {
        let lookup = conn.prepare(
            "SELECT i.rowid, i.run_id, COALESCE(n.root_node_id,i.node_id), pt.run_attempt_id,
                    i.ordinal, r.status, i.payload_json, i.type
             FROM json_each(?1) keys
             CROSS JOIN orchestration_v2_projection_turn_items i
             CROSS JOIN orchestration_v2_projection_runs r
             LEFT JOIN orchestration_v2_projection_nodes n
               ON n.node_id=i.node_id AND n.thread_id=i.thread_id AND n.run_id=i.run_id
             LEFT JOIN orchestration_v2_projection_provider_turns pt
               ON pt.provider_turn_id=i.provider_turn_id AND pt.thread_id=i.thread_id
             WHERE i.rowid=keys.value AND i.thread_id=?2 AND i.run_id<>''
               AND r.run_id=i.run_id AND r.thread_id=i.thread_id
               AND i.status='completed' AND i.inline_work_output=0
               AND r.status IN ('completed','running','superseded')",
        )?;
        Ok(Self {
            conn,
            lookup,
            runs: HashMap::new(),
        })
    }

    pub(super) fn blocked(&mut self, thread: &str, group: &GroupId) -> rusqlite::Result<bool> {
        let run = self
            .runs
            .get_mut(&group.run)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        if let Some(blocked) = run.blocked {
            return Ok(blocked);
        }
        // A blocker can lie on either side of the page cursor. Check it once
        // per run, using the thread/run index, before accepting any group.
        let blocked = self.conn.prepare_cached(
            r#"SELECT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_turn_items i
                WHERE i.thread_id=?1 AND i.run_id=?2 AND (
                    i.type='run_interrupt_request'
                    OR (i.type='run_interrupt_result' AND NOT EXISTS (
                        SELECT 1 FROM orchestration_v2_projection_run_attempts a
                        WHERE a.thread_id=i.thread_id AND a.run_id=i.run_id
                          AND a.root_node_id=i.node_id AND a.status='superseded'))
                    OR (i.type='error' AND i.status='failed' AND i.parent_item_id IS NULL)
                    OR (instr(i.payload_json, '"blocked"') > 0 AND
                        CASE WHEN json_valid(i.payload_json) THEN json_extract(i.payload_json,'$.blocked')=1 ELSE 0 END)
                ))"#
        )?.query_row((thread, &group.run), |row| row.get(0))?;
        run.blocked = Some(blocked);
        Ok(blocked)
    }

    // Resolve one bounded batch by rowid. Keep the visibility sort narrow even
    // for reordered threads with large tool payloads.
    pub(super) fn candidates(
        &mut self,
        ids: &[i64],
        thread: &str,
    ) -> rusqlite::Result<HashMap<i64, (GroupId, i64)>> {
        let mut result = HashMap::new();
        if ids.is_empty() {
            return Ok(result);
        }
        let mut rows = self
            .lookup
            .query((serde_json::json!(ids).to_string(), thread))?;
        while let Some(row) = rows.next()? {
            let run_id = row.get_ref(1)?.as_str()?;
            if !self.runs.contains_key(run_id) {
                let completed = row.get_ref(5)?.as_str()? != "running";
                let run = Run::load(self.conn, thread, run_id, completed)?;
                self.runs.insert(run_id.to_owned(), run);
            }
            let run = &self.runs[run_id];
            let Ok(flags) = serde_json::from_slice::<ItemFlags>(row.get_ref(6)?.as_bytes()?) else {
                continue;
            };
            let kind = row.get_ref(7)?.as_str()?;
            if flags.persistent_output == Some(true)
                || flags.status.as_deref().is_some_and(|s| s != "completed")
                || flags.kind.as_deref() != Some(kind)
            {
                continue;
            }
            let item = Candidate {
                run: run_id.to_owned(),
                root: row.get(2)?,
                provider_attempt: row.get(3)?,
                flags,
            };
            if let Some(id) = run.group(item) {
                result.insert(row.get(0)?, (id, row.get(4)?));
            }
        }
        Ok(result)
    }
}
