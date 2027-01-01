//! One worker per shell. Only committed usage-limit failures inherit server defaults.
//! Persisted recovery choices are authoritative across restarts and setting changes.
use super::ShellStore;
use coop_server_runtime::CommitCommandResult;
use coop_sqlite::SqliteError;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::Notify,
    time::{Instant, sleep_until},
};

#[cfg(test)]
#[path = "usage_limit_tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct LimitRecovery {
    wake: Arc<Notify>,
    started: OnceLock<()>,
    // Coalesce by thread until the worker takes the new failures. Deadlines live in SQLite.
    failures: Mutex<BTreeMap<String, (String, String)>>,
}

impl Drop for LimitRecovery {
    fn drop(&mut self) {
        self.wake.notify_one();
    }
}

impl ShellStore {
    /// Start once after the provider executor and settings are installed.
    pub fn start_limit_recovery(self: &Arc<Self>) {
        self.limit_recovery.started.get_or_init(|| {
            tokio::spawn(run(Arc::downgrade(self), self.limit_recovery.wake.clone()));
        });
    }

    /// Also called on power resume. A monotonic sleep may exclude suspended time.
    pub fn wake_limit_recovery(&self) {
        self.limit_recovery.wake.notify_one();
    }

    pub(super) fn observe_limit_recovery(&self, result: &CommitCommandResult) {
        if !result.committed {
            return;
        }
        for row in &result.events {
            let event = &row.event;
            let thread = &event.base.thread_id;
            let p = &event.payload;
            match event.event_type.as_str() {
                "turn-item.updated"
                    if p["type"] == "error" && p["failure"]["class"] == "usage_limit" =>
                {
                    if let (Some(run), Some(reset)) =
                        (p["runId"].as_str(), p["failure"]["resetAt"].as_str())
                    {
                        self.limit_recovery
                            .failures
                            .lock()
                            .insert(thread.clone(), (run.into(), reset.into()));
                    }
                }
                "thread.metadata-updated" if p.get("limitRecovery").is_some() => {
                    self.limit_recovery.failures.lock().remove(thread);
                }
                "thread.archived" | "thread.deleted" | "thread.settled" => {
                    self.limit_recovery.failures.lock().remove(thread);
                }
                "thread.unarchived"
                | "thread.snoozed"
                | "thread.unsnoozed"
                | "runtime-request.updated" => {}
                _ => continue,
            }
            self.wake_limit_recovery();
        }
    }

    fn apply_limit_defaults(&self) -> Result<(), SqliteError> {
        if self.limit_recovery.failures.lock().is_empty() {
            return Ok(());
        }
        let Some(settings) = self.settings.get() else {
            return Ok(());
        };
        let settings = settings.snapshot();
        let auto = settings["autoResumeLimitedThreads"] == true;
        let snooze = settings["snoozeLimitedThreads"] == true;
        loop {
            let _serial = self.mutations.lock();
            let Some((thread, (run, reset))) = self.limit_recovery.failures.lock().pop_first()
            else {
                break;
            };
            if !auto && !snooze {
                continue;
            }
            // Never shorten a later manual snooze or overwrite an explicit opt-out.
            let defaults = self.sqlite.read(|db| Ok(db.query_row(
                "SELECT julianday(?3)>julianday('now') AND
                        coalesce(julianday(json_extract(payload_json,'$.snoozedUntil')),0)<julianday(?3)
                 FROM orchestration_v2_projection_threads WHERE thread_id=?1
                   AND json_extract(payload_json,'$.limitRecovery.runId') IS NOT ?2
                   AND julianday(?3) IS NOT NULL",
                (&thread, &run, &reset), |row| row.get::<_,bool>(0)).optional()?))?;
            let Some(may_snooze) = defaults else { continue };
            let snooze = snooze && may_snooze;
            if auto || snooze {
                self.commit_queue_followup(
                    &thread,
                    command_id("options", &run),
                    "thread.metadata.update",
                    serde_json::Map::from_iter([(
                        "limitRecovery".into(),
                        json!({"runId":run,"resetAt":reset,"autoResume":auto,"snooze":snooze}),
                    )]),
                );
            }
        }
        Ok(())
    }

    fn reconcile_limits(&self) -> Result<Option<i64>, SqliteError> {
        self.apply_limit_defaults()?;
        let mut cursor = None;
        loop {
            // Serialize validation with UI cancellation, snooze and manual dispatch. The
            // transaction additionally fences the source run via manualContinuationOfRunId.
            let _serial = self.mutations.lock();
            let Some(job) = self.sqlite.read(|db| next(db, cursor.as_ref()))? else {
                return Ok(None);
            };
            if job.at > wall_ms() {
                return Ok(Some(job.at));
            }
            let id = command_id("resume", &job.run);
            let mut fields = serde_json::Map::from_iter([
                ("messageId".into(), json!(format!("msg:{id}"))),
                ("dispatchMode".into(), json!({"type":"start_immediately"})),
                ("usageLimitContinuationOfRunId".into(), json!(job.run)),
                ("manualContinuationOfRunId".into(), json!(job.run)),
                ("text".into(), json!("")),
                ("attachments".into(), json!([])),
            ]);
            if let Some(request) = &job.request {
                fields.insert("usageLimitRecoveryRequestId".into(), json!(request));
            }
            self.commit_queue_followup(&job.thread, id, "message.dispatch", fields);
            // A rejected or replayed command must not spin or starve other due threads.
            cursor = Some(job);
        }
    }
}

fn command_id(action: &str, run: &str) -> String {
    // A continuation can itself hit a limit. Keep the derived IDs bounded.
    format!("usage-limit:{action}:{:x}", Sha256::digest(run.as_bytes()))
}

struct Job {
    thread: String,
    run: String,
    request: Option<String>,
    at: i64,
}

// Match the partial usage_limit index. Only the last root error of the current
// executed run may resume, and only in the original provider instance.
const NEXT: &str = "
WITH eligible AS (
    SELECT i.thread_id AS tid, i.run_id AS rid,
           json_extract(t.payload_json,'$.limitRecovery.requestId') AS request,
           CAST(round(1000 * max(unixepoch(json_extract(i.payload_json,'$.failure.resetAt'),'subsec'),
                coalesce(unixepoch(json_extract(t.payload_json,'$.snoozedUntil'),'subsec'),0))) AS INTEGER) AS at_ms
    FROM orchestration_v2_projection_turn_items i
    JOIN orchestration_v2_projection_threads t ON t.thread_id=i.thread_id
    JOIN orchestration_v2_projection_runs r ON r.run_id=i.run_id AND r.thread_id=i.thread_id
    WHERE i.type='error' AND i.status='failed'
      AND CASE WHEN json_valid(i.payload_json) THEN json_extract(i.payload_json,'$.failure.class')='usage_limit' ELSE 0 END
      AND t.deleted_at IS NULL AND t.archived_at IS NULL
      AND json_extract(t.payload_json,'$.settledOverride') IS NOT 'settled'
      AND json_extract(t.payload_json,'$.limitRecovery.autoResume')=1
      AND json_extract(t.payload_json,'$.limitRecovery.runId')=i.run_id
      AND json_extract(t.payload_json,'$.limitRecovery.resetAt')=json_extract(i.payload_json,'$.failure.resetAt')
      AND julianday(json_extract(i.payload_json,'$.failure.resetAt'))>julianday(coalesce(r.completed_at,r.requested_at))
      AND r.status='failed' AND i.node_id=json_extract(r.payload_json,'$.rootNodeId')
      AND coalesce(r.provider_instance_id,r.provider)=coalesce(t.provider_instance_id,t.default_provider)
      AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items e
          WHERE e.thread_id=i.thread_id AND e.run_id=i.run_id AND e.node_id=i.node_id
            AND e.type='error' AND e.ordinal>i.ordinal)
      AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runs n
          WHERE n.thread_id=r.thread_id AND n.ordinal>r.ordinal AND n.status NOT IN ('queued','rolled_back')
            AND (n.status<>'cancelled' OR json_extract(n.payload_json,'$.startedAt') IS NOT NULL))
      AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runtime_requests q
          WHERE q.thread_id=t.thread_id AND q.status='pending')
)
SELECT tid,rid,request,at_ms FROM eligible
WHERE (at_ms,tid)>(?1,?2) ORDER BY at_ms,tid LIMIT 1";

fn next(db: &rusqlite::Connection, cursor: Option<&Job>) -> Result<Option<Job>, SqliteError> {
    let after = cursor.map_or((0, ""), |j| (j.at, j.thread.as_str()));
    Ok(db
        .query_row(NEXT, after, |row| {
            Ok(Job {
                thread: row.get(0)?,
                run: row.get(1)?,
                request: row.get(2)?,
                at: row.get(3)?,
            })
        })
        .optional()?)
}

fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

async fn wait(wake: &Notify, at: Option<i64>) {
    let Some(at) = at else {
        wake.notified().await;
        return;
    };
    let deadline =
        Instant::now() + Duration::from_millis(at.saturating_sub(wall_ms()).max(0) as u64);
    tokio::select! {
        _ = wake.notified() => {}
        _ = sleep_until(deadline) => {}
    }
}

async fn run(shell: Weak<ShellStore>, wake: Arc<Notify>) {
    while let Some(store) = shell.upgrade() {
        let at = match tokio::task::spawn_blocking(move || store.reconcile_limits()).await {
            Ok(Ok(at)) => at,
            Ok(Err(err)) => {
                tracing::warn!(%err, "cannot read usage limit recovery state");
                None
            }
            Err(err) => {
                tracing::warn!(%err, "usage limit recovery task stopped");
                return;
            }
        };
        // Windows monotonic time can omit suspended time. Subscribe before
        // measuring the remaining delay, only when a deadline exists.
        #[cfg(windows)]
        let _resume = at.and_then(|_| {
            coop_process_guard::PowerResume::subscribe(&wake)
                .inspect_err(|err| tracing::warn!(%err, "cannot watch system resume"))
                .ok()
        });
        wait(&wake, at).await;
    }
}
