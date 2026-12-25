//! The live turn already owns the thread's primary lane. Its own stdin handles steering.
use super::{EventSink, ProviderExecution, RuntimeError, error};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_provider_core::ResolvedAttachment;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Notify;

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
    sink: EventSink,
    thread: String,
    run: String,
    driver: String,
    wake: Notify,
    claimed: Mutex<HashMap<String, Value>>,
}

impl ProviderExecution {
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

    pub(super) fn new(sink: &EventSink, thread: &str, run: &str, driver: &str) -> Self {
        Self {
            sink: sink.clone(),
            thread: thread.into(),
            run: run.into(),
            driver: driver.into(),
            wake: Notify::new(),
            claimed: Mutex::new(HashMap::new()),
        }
    }

    pub(super) async fn notified(&self) {
        self.wake.notified().await;
    }

    pub(super) fn claim(&self) -> Result<Option<ClaimedSteer>, &'static str> {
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
        let text = message["text"].as_str().unwrap_or_default();
        let paths: Vec<PathBuf> = message["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                a.get("path")
                    .or_else(|| a.get("savedPath"))
                    .or_else(|| a.get("filePath"))
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
            })
            .collect();
        let native_images = self.driver == "codex" || self.driver == "claudeAgent";
        let (prompt, images, resolved_attachments) = if paths.len()
            == message["attachments"].as_array().map_or(0, Vec::len)
        {
            super::session::with_context(&message, text, paths, native_images)
                .map_err(|_| "invalid steer context")?
        } else {
            let mut stripped = message.clone();
            stripped["attachments"] = json!([]);
            if let Some(records) = stripped["context"]["records"].as_array_mut() {
                records.retain(|r| !matches!(r["kind"].as_str(), Some("image" | "file")));
            }
            super::session::with_context(&stripped, text, Vec::new(), native_images)
                .map_err(|_| "invalid steer context")?
        };
        self.claimed
            .lock()
            .insert(effect_id.clone(), message);
        Ok(Some(ClaimedSteer {
            effect_id,
            prompt,
            images,
            resolved_attachments,
        }))
    }

    pub(super) fn ack(&self, id: String, ok: bool) -> Result<(), &'static str> {
        let run = self.run.clone();
        let now = now_ms_str();
        let message = self.claimed.lock().remove(&id);
        let id_copy = id.clone();
        let changed = self
            .sink
            .kernel()
            .submit_write(move |tx| {
                Ok(tx.execute(
                    "UPDATE orchestration_v2_effect_outbox SET status=?3,
                        updated_at=?5,completed_at=?5,
                        lease_owner=NULL,last_error=?4 WHERE effect_id=?1 AND lease_owner=?2 AND status='running'",
                    (
                        id_copy,
                        run,
                        if ok { "succeeded" } else { "failed" },
                        (!ok).then_some("Provider refused steering"),
                        now,
                    ),
                )?)
            })
            .map_err(|_| "cannot settle steer")?;
        if changed != 1 {
            return Err("stale steer receipt");
        }
        if let Some(msg) = message {
            if ok {
                if !msg["delegatedCompletion"].is_null() {
                    self.accept_delegated_delivery(&id, &msg);
                }
            } else {
                self.enqueue_followup(&id, &msg);
            }
        }
        self.wake.notify_one();
        Ok(())
    }

    pub(super) fn finish(&self) -> Result<(), RuntimeError> {
        let thread = self.thread.clone();
        let run = self.run.clone();
        let now = now_ms_str();
        let pending = self
            .sink
            .kernel()
            .submit_write(move |tx| {
                let mut stmt = tx.prepare(
                    "SELECT o.effect_id, m.payload_json FROM orchestration_v2_effect_outbox o
                     LEFT JOIN orchestration_v2_projection_messages m ON m.thread_id=o.thread_id
                       AND m.message_id=json_extract(o.payload_json,'$.messageId')
                     WHERE o.thread_id=?1 AND o.effect_type='provider-turn.steer'
                       AND json_extract(o.payload_json,'$.runId')=?2
                       AND o.status IN ('pending','running') ORDER BY o.rowid",
                )?;
                let mut rows = Vec::new();
                for row in stmt.query_map((&thread, &run), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })? {
                    rows.push(row?);
                }
                tx.execute(
                    "UPDATE orchestration_v2_effect_outbox SET status='failed',lease_owner=NULL,
                        updated_at=?3,completed_at=?3,
                        last_error='Turn ended before steering was confirmed' WHERE thread_id=?1
                        AND effect_type='provider-turn.steer' AND json_extract(payload_json,'$.runId')=?2
                        AND status IN ('pending','running')",
                    (&thread, &run, &now),
                )?;
                Ok(rows)
            })
            .map_err(error)?;
        self.claimed.lock().clear();
        for (effect_id, payload_json) in pending {
            if let Some(raw) = payload_json
                && let Ok(msg) = serde_json::from_str::<Value>(&raw)
            {
                self.enqueue_followup(&effect_id, &msg);
            }
        }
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

    fn enqueue_followup(&self, effect_id: &str, msg: &Value) {
        let selection: Option<Value> = self
            .sink
            .kernel()
            .read(|db| {
                let raw: Option<String> = db
                    .query_row(
                        "SELECT COALESCE(
                            (SELECT json_extract(payload_json,'$.modelSelection') FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL),
                            (SELECT json_extract(payload_json,'$.modelSelection') FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2)
                         )",
                        (&self.thread, &self.run),
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
            })
            .ok()
            .flatten();
        let Some(selection) = selection else {
            return;
        };
        let now = chrono_iso_now(&self.sink);
        let mut fields = serde_json::Map::new();
        fields.insert("messageId".into(), json!(format!("steer-followup:{effect_id}")));
        fields.insert("text".into(), msg["text"].clone());
        fields.insert("attachments".into(), msg["attachments"].clone());
        if !msg["context"].is_null() {
            fields.insert("context".into(), msg["context"].clone());
        }
        fields.insert("modelSelection".into(), selection);
        fields.insert("dispatchMode".into(), json!({"type": "queue_after_active"}));
        fields.insert("steerFollowUpOfRunId".into(), json!(self.run));
        for key in [
            "createdBy",
            "creationSource",
            "delegatedCompletion",
            "scheduledTaskId",
            "senderThreadId",
            "linkedSender",
        ] {
            if !msg[key].is_null() {
                fields.insert(key.into(), msg[key].clone());
            }
        }
        let _ = self.sink.decide_and_commit(CommandEnvelope {
            command_id: format!("steer-fallback:{effect_id}"),
            thread_id: self.thread.clone(),
            command: OrchestrationCommand {
                command_type: "message.dispatch".into(),
                fields,
            },
            occurred_at: now,
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        });
    }
}

fn chrono_iso_now(sink: &EventSink) -> String {
    sink.kernel()
        .read(|db| Ok(db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?))
        .unwrap_or_else(|_| "2026-12-01T00:00:00.000Z".into())
}
