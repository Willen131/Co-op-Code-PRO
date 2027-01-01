//! The live turn already owns the thread's primary lane. Its own stdin handles steering.
use super::{EventSink, ProviderExecution, RuntimeError, error, exec_error::ExecResult};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_provider_core::ResolvedAttachment;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};
use std::{
    collections::HashMap,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Notify;

type AttachmentResolver = Arc<dyn Fn(&[Value]) -> Result<Vec<PathBuf>, &'static str> + Send + Sync>;

#[derive(Default)]
pub(super) struct JobRegistry {
    entries: Mutex<HashMap<String, Arc<super::Job>>>,
    attachments: OnceLock<AttachmentResolver>,
}

impl JobRegistry {
    pub(super) fn for_execution(&self, id: &str) -> Option<Arc<super::Job>> {
        let job = self.lock().get(id).cloned()?;
        if let Some(resolver) = self.attachments.get() {
            job.steering.attachments.get_or_init(|| resolver.clone());
        }
        Some(job)
    }

    pub(super) fn lock(&self) -> parking_lot::MutexGuard<'_, HashMap<String, Arc<super::Job>>> {
        self.entries.lock()
    }
}

pub(crate) fn driver_supports_steering(driver: &str) -> bool {
    matches!(driver, "codex" | "claudeAgent" | "grok" | "kiro")
}

fn now_ms_str() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
        .to_string()
}

pub(super) struct ClaimedSteer {
    pub effect_id: String,
    pub prompt: String,
    pub images: Vec<PathBuf>,
    pub resolved_attachments: Vec<ResolvedAttachment>,
}

pub(super) struct Steering {
    attachments: OnceLock<AttachmentResolver>,
    watchdog: super::watchdog::Watchdog,
    sink: EventSink,
    thread: String,
    run: String,
    driver: String,
    wake: Notify,
    hints: Mutex<std::collections::VecDeque<ClaimedSteer>>,
    budget_receipts: Mutex<std::collections::VecDeque<(String, bool)>>,
    claimed: Mutex<HashMap<String, Value>>,
}

impl ProviderExecution {
    pub fn with_steering_attachments(
        self,
        resolver: impl Fn(&[Value]) -> Result<Vec<PathBuf>, &'static str> + Send + Sync + 'static,
    ) -> Self {
        self.jobs.attachments.get_or_init(|| Arc::new(resolver));
        self
    }

    pub fn can_steer(&self, thread: &str, run: &str) -> bool {
        self.live_driver(thread, run)
            .as_deref()
            .is_some_and(driver_supports_steering)
    }

    pub fn live_driver(&self, thread: &str, run: &str) -> Option<String> {
        self.jobs
            .lock()
            .values()
            .find(|j| j.thread == thread && j.run["id"] == run && !*j.cancel.borrow())
            .map(|j| j.driver.clone())
    }

    pub fn wake_steering(&self, thread: &str, run: &str) {
        if let Some(job) = self
            .jobs
            .lock()
            .values()
            .find(|j| j.thread == thread && j.run["id"] == run)
        {
            job.steering.wake();
        }
    }
}

impl Steering {
    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    pub(super) fn new(
        sink: &EventSink,
        thread: &str,
        run: &str,
        driver: &str,
        watchdog: super::watchdog::Watchdog,
    ) -> Self {
        Self {
            attachments: Default::default(),
            watchdog,
            sink: sink.clone(),
            thread: thread.into(),
            run: run.into(),
            driver: driver.into(),
            wake: Notify::new(),
            hints: Default::default(),
            budget_receipts: Default::default(),
            claimed: Mutex::new(HashMap::new()),
        }
    }

    pub(super) async fn notified(&self) {
        self.wake.notified().await;
    }

    pub(super) fn budget_hint(&self, message_id: String, prompt: String) -> bool {
        if driver_supports_steering(&self.driver)
            || matches!(self.driver.as_str(), "pi" | "muse" | "antigravity")
        {
            self.hints.lock().push_back(ClaimedSteer {
                effect_id: message_id,
                prompt,
                images: vec![],
                resolved_attachments: vec![],
            });
            self.wake();
            return true;
        }
        false
    }

    pub(super) fn take_budget_receipt(&self) -> Option<(String, bool)> {
        self.budget_receipts.lock().pop_front()
    }

    pub(super) fn take_hint(&self) -> Option<ClaimedSteer> {
        self.hints.lock().pop_front()
    }

    pub(super) fn claim(&self) -> ExecResult<Option<ClaimedSteer>> {
        if let Some(hint) = self.take_hint() {
            return Ok(Some(hint));
        }
        let thread = self.thread.clone();
        let run = self.run.clone();
        let now = now_ms_str();
        let raw = self
            .sink
            .kernel()
            .submit_write(move |tx| {
                let next: Option<(String, String)> = tx
                    .query_row(
                        "SELECT o.effect_id, m.payload_json FROM orchestration_v2_effect_outbox o
                         JOIN orchestration_v2_projection_messages m ON m.thread_id=o.thread_id AND m.run_id=?2
                          AND m.message_id=json_extract(o.payload_json,'$.messageId') AND m.role='user'
                         WHERE o.thread_id=?1 AND o.effect_type='provider-turn.steer' AND o.status='pending'
                          AND json_extract(o.payload_json,'$.runId')=?2 AND o.attempt_count=0 ORDER BY o.rowid LIMIT 1",
                        (&thread, &run),
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((id, _)) = &next {
                    tx.execute(
                        "UPDATE orchestration_v2_effect_outbox SET status='running',attempt_count=1,
                            updated_at=?3,lease_owner=?2 WHERE effect_id=?1",
                        (id, &run, &now),
                    )?;
                }
                Ok(next)
            })
            .map_err(|_| "cannot claim steer")?;
        let Some((effect_id, payload_json)) = raw else {
            return Ok(None);
        };
        let message: Value =
            serde_json::from_str(&payload_json).map_err(|_| "invalid steer message")?;
        let resolved = message["attachments"].as_array().and_then(|files| {
            let paths = if files.is_empty() {
                Vec::new()
            } else {
                let resolve = self.attachments.get()?;
                resolve(files).ok()?
            };
            // Match admission. Claude builds its own inline blocks from resolved
            // attachments and retains file references when it reaches its byte limit.
            let native_images = self.driver == "codex";
            super::session::with_context(&message, message["text"].as_str()?, paths, native_images)
                .ok()
        });
        let Some((prompt, images, resolved_attachments)) = resolved else {
            self.ack(effect_id, false)?;
            return Ok(None);
        };
        self.claimed.lock().insert(effect_id.clone(), message);
        Ok(Some(ClaimedSteer {
            effect_id,
            prompt,
            images,
            resolved_attachments,
        }))
    }

    pub(super) fn ack(&self, id: String, ok: bool) -> ExecResult {
        if ok {
            self.watchdog.touch_activity();
        }
        if id.starts_with("message:preset-budget-steer:") {
            self.budget_receipts.lock().push_back((id, ok));
            self.wake();
            return Ok(());
        }
        let message = self.claimed.lock().remove(&id);
        if !ok {
            self.sink
                .settle_steering(
                    &self.thread,
                    &self.run,
                    Some(&id),
                    chrono_iso_now(&self.sink),
                )
                .map_err(|_| "cannot restore rejected steer")?;
            self.wake();
            return Ok(());
        }
        let run = self.run.clone();
        let now = now_ms_str();
        let id_copy = id.clone();
        let changed = self
            .sink
            .kernel()
            .submit_write(move |tx| {
                Ok(tx.execute(
                    "UPDATE orchestration_v2_effect_outbox SET status='succeeded',
                        updated_at=?3,completed_at=?3,lease_owner=NULL,last_error=NULL
                     WHERE effect_id=?1 AND lease_owner=?2 AND status='running'",
                    (id_copy, run, now),
                )?)
            })
            .map_err(|_| "cannot settle steer")?;
        if changed != 1 {
            return Err("stale steer receipt".into());
        }
        if let Some(msg) = message
            && !msg["delegatedCompletion"].is_null()
        {
            self.accept_delegated_delivery(&id, &msg);
        }
        self.wake.notify_one();
        Ok(())
    }

    pub(super) fn finish(&self) -> Result<(), RuntimeError> {
        self.sink
            .settle_steering(&self.thread, &self.run, None, chrono_iso_now(&self.sink))
            .map_err(error)?;
        self.claimed.lock().clear();
        Ok(())
    }

    fn accept_delegated_delivery(&self, effect_id: &str, msg: &Value) {
        let Some(message_id) = msg["id"].as_str() else {
            return;
        };
        let now = chrono_iso_now(&self.sink);
        let mut fields = serde_json::Map::new();
        fields.insert("messageId".into(), json!(message_id));
        let _ = self.sink.decide_and_commit(CommandEnvelope {
            command_id: format!("steer-delivery-accept:{effect_id}"),
            thread_id: self.thread.clone(),
            command: OrchestrationCommand {
                command_type: "notification.delivery.accept".into(),
                fields,
            },
            occurred_at: now,
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        });
    }
}

pub(super) fn chrono_iso_now(sink: &EventSink) -> String {
    sink.kernel()
        .read(|db| {
            Ok(
                db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap_or_else(|_| "2026-12-01T00:00:00.000Z".into())
}
