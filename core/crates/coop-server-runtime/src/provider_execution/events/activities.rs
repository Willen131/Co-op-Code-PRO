//! Keys are scoped by activity kind. Retire completed tool payloads but remember their ids.
use super::*;
use std::collections::{HashMap, HashSet};

const MAX_ACTIVITY_KEYS: usize = 16_384;
pub(super) const MAX_ACTIVE_SLOTS: usize = 256;
pub(super) const MAX_KEY_BYTES: usize = 1_024;
pub(super) const MAX_STREAM_BYTES: usize = 256 * 1024;

#[derive(Default)]
pub(super) struct Activities {
    tools: HashMap<String, ActivitySlot>,
    reasoning: HashMap<String, ActivitySlot>,
    completed: HashSet<String>,
    next_id: usize,
}

pub(super) struct ActivitySlot {
    item: Value,
    executing: bool,
    pending: bool,
    last_flush: Option<Instant>,
    part: Option<String>,
}

enum ToolEvent<'a> {
    Generating,
    Execution,
    Output,
    Child(&'a str),
}

impl ActivitySlot {
    fn due(&self) -> bool {
        self.last_flush
            .is_none_or(|at| at.elapsed() >= FLUSH_INTERVAL)
    }

    fn append(&mut self, field: &str, delta: &str) -> bool {
        if self.item[field].is_null() {
            self.item[field] = json!("");
        }
        let Value::String(text) = &mut self.item[field] else {
            return false;
        };
        let size = delta.floor_char_boundary(MAX_STREAM_BYTES.saturating_sub(text.len()));
        text.push_str(&delta[..size]);
        self.pending |= size > 0;
        size > 0
    }
}

impl Activities {
    pub(super) fn pending_text(&self) -> impl Iterator<Item = Value> {
        self.tools
            .values()
            .chain(self.reasoning.values())
            .filter_map(|slot| {
                if !slot.pending {
                    return None;
                }
                let item = &slot.item;
                let field = match item["type"].as_str()? {
                    "reasoning" => "text",
                    "file_change" => "diffStr",
                    _ => "output",
                };
                let text = item[field].as_str().filter(|s| !s.is_empty())?;
                Some(json!({"id":item["id"],"type":item["type"],(field):text}))
            })
    }

    pub(super) fn terminal_items(&self, status: &str, now: &str) -> impl Iterator<Item = Value> {
        self.tools
            .values()
            .chain(self.reasoning.values())
            .map(move |slot| {
                let mut item = slot.item.clone();
                item["status"] = json!(status);
                item["updatedAt"] = json!(now);
                item["completedAt"] = json!(now);
                if item["type"] == "reasoning" {
                    item["streaming"] = json!(false);
                }
                item
            })
    }
}

impl Turn<'_> {
    fn new_slot(&mut self, key: &str) -> ExecResult<ActivitySlot> {
        if key.is_empty() || key.len() > MAX_KEY_BYTES {
            return Err("invalid provider activity key".into());
        }
        if self.slots.next_id >= MAX_ACTIVITY_KEYS
            || self.slots.reasoning.len() + self.slots.tools.len() >= MAX_ACTIVE_SLOTS
        {
            return Err("too many provider activities".into());
        }
        let (now, ordinal) = self
            .item_position(None)
            .map_err(|_| "cannot read activity position")?;
        let id = format!("{}:activity:{}", self.nonce, self.slots.next_id);
        self.slots.next_id += 1;
        let mut item = self.base_item(&id, ordinal, &now);
        item["nativeItemId"] = json!(key);
        Ok(ActivitySlot {
            item,
            executing: false,
            pending: false,
            last_flush: None,
            part: None,
        })
    }

    async fn flush_activity(&mut self, mut item: Value) -> ExecResult {
        let now = super::super::steering::chrono_iso_now(self.sink);
        item["updatedAt"] = json!(now);
        if item["status"] != "running" {
            item["completedAt"] = json!(now);
        }
        let batch = self.batch("activity", now, [("turn-item.updated", item)]);
        self.sink
            .commit_command(batch)
            .await
            .map_err(|_| "cannot persist provider activity")?;
        self.meaningful_progress = true;
        Ok(())
    }

    pub(crate) async fn append_reasoning(
        &mut self,
        key: &str,
        delta: &str,
        part: Option<&str>,
    ) -> ExecResult {
        self.reasoning_frame(key, delta, part, true).await
    }

    pub(crate) async fn reasoning_frame(
        &mut self,
        key: &str,
        delta: &str,
        part: Option<&str>,
        streaming: bool,
    ) -> ExecResult {
        if delta.is_empty() {
            return Ok(());
        }
        self.job.watchdog.touch_activity();
        self.finish_active_messages().await?;
        if streaming {
            self.stream_frame();
        } else {
            self.observe_output();
        }
        if !self.slots.reasoning.contains_key(key) {
            let mut slot = self.new_slot(key)?;
            slot.item["type"] = json!("reasoning");
            slot.item["streaming"] = json!(true);
            self.slots.reasoning.insert(key.to_owned(), slot);
        }
        let slot = self
            .slots
            .reasoning
            .get_mut(key)
            .ok_or("missing reasoning slot")?;
        if let Some(part) = part.filter(|s| s.len() <= MAX_KEY_BYTES)
            && slot.part.as_deref() != Some(part)
        {
            if slot.part.is_some() {
                slot.append("text", "\n");
            }
            slot.part = Some(part.to_owned());
        }
        if !slot.append("text", delta) || !slot.due() {
            return Ok(());
        }
        slot.last_flush = Some(Instant::now());
        let item = slot.item.clone();
        self.flush_activity(item).await?;
        if let Some(slot) = self.slots.reasoning.get_mut(key) {
            slot.pending = false;
        }
        Ok(())
    }

    pub(crate) async fn complete_reasoning(&mut self, key: Option<&str>) -> ExecResult {
        if self.slots.reasoning.is_empty() {
            return Ok(());
        }
        let keys = match key {
            Some(id) => vec![id.to_owned()],
            None => self.slots.reasoning.keys().cloned().collect(),
        };
        for key in keys {
            if let Some(slot) = self.slots.reasoning.get_mut(&key) {
                self.timing.end();
                slot.item["status"] = json!("completed");
                slot.item["streaming"] = json!(false);
                let item = slot.item.clone();
                self.flush_activity(item).await?;
                self.slots.reasoning.remove(&key);
            }
        }
        Ok(())
    }

    pub(crate) async fn upsert_tool_item(&mut self, key: &str, spec: ToolSpec) -> ExecResult {
        self.upsert_scoped_tool(key, spec, ToolEvent::Execution)
            .await
    }

    pub(crate) async fn upsert_generating_tool(&mut self, key: &str, spec: ToolSpec) -> ExecResult {
        self.upsert_scoped_tool(key, spec, ToolEvent::Generating)
            .await
    }

    pub(crate) async fn upsert_executing_tool_output(
        &mut self,
        key: &str,
        spec: ToolSpec,
    ) -> ExecResult {
        self.upsert_scoped_tool(key, spec, ToolEvent::Output).await
    }

    pub(crate) fn tool_input_frame(&mut self, key: &str) {
        if !self.slots.completed.contains(key)
            && self.slots.tools.get(key).is_none_or(|slot| !slot.executing)
        {
            self.timing.tool_input_frame();
        }
    }

    pub(crate) fn tool_input_changed(&self, key: &str, input: &Value) -> bool {
        let Some(slot) = self.slots.tools.get(key) else {
            return false;
        };
        let previous = &slot.item["input"];
        if input.is_null() || previous == input {
            return false;
        }
        // ACP can attach locations to the displayed input or wrap scalar input.
        if previous["locations"].is_array() && input.get("locations").is_none() {
            if let Some(fields) = input.as_object() {
                return previous.as_object().is_none_or(|saved| {
                    saved.len() != fields.len() + 1
                        || fields
                            .iter()
                            .any(|(name, value)| saved.get(name) != Some(value))
                });
            }
            return previous["rawInput"] != *input;
        }
        true
    }

    pub(crate) async fn upsert_child_tool(
        &mut self,
        parent: &str,
        key: &str,
        spec: ToolSpec,
    ) -> ExecResult {
        let scoped = format!("child:{}:{parent}:{key}", parent.len());
        self.upsert_scoped_tool(&scoped, spec, ToolEvent::Child(parent))
            .await
    }

    async fn upsert_scoped_tool(
        &mut self,
        key: &str,
        spec: ToolSpec,
        event: ToolEvent<'_>,
    ) -> ExecResult {
        if self.slots.completed.contains(key) {
            return Ok(());
        }
        // Queueing a SQLite write can take longer than the gap between two tool calls.
        self.job.watchdog.touch_activity();
        let received_at = super::super::budget::timestamp_ms();
        let previous = self.slots.tools.get(key);
        let first = previous.is_none();
        let executing = previous.is_some_and(|slot| slot.executing);
        let generating = matches!(event, ToolEvent::Generating);
        let parent = match event {
            ToolEvent::Child(id) => Some(id),
            _ => None,
        };
        if parent.is_none() {
            if spec.status != ToolStatus::Running {
                if first {
                    self.observe_output();
                }
                if !executing {
                    self.timing.missing_execution_start();
                }
                self.tool_finished(key);
            } else if generating && first {
                self.tool_input_frame(key);
            } else if !generating && !executing {
                if matches!(event, ToolEvent::Output) {
                    self.timing.missing_execution_start();
                }
                self.tool_started(key);
            } else if executing {
                self.timing.tool_progress(key);
            }
        }
        if first {
            if parent.is_none() {
                self.finish_active_messages().await?;
                self.complete_reasoning(None).await?;
            }
            let mut slot = self.new_slot(key)?;
            if let Some(parent) = parent {
                slot.item["parentItemId"] = self
                    .slots
                    .tools
                    .get(parent)
                    .map(|slot| slot.item["id"].clone())
                    .unwrap_or_else(|| json!(parent));
            }
            self.slots.tools.insert(key.to_owned(), slot);
        }
        let slot = self.slots.tools.get_mut(key).ok_or("missing tool slot")?;
        let status = spec.status;
        slot.executing |= !generating;
        spec.merge(&mut slot.item);
        slot.pending = true;
        if status != ToolStatus::Running {
            // Failed file changes may have no path and therefore no displayable card.
            self.slots.completed.insert(key.to_owned());
            self.tools.record(status);
        }
        if slot.item["type"] == "file_change" && !slot.item["fileName"].is_string() {
            self.slots.tools.remove(key);
            if parent.is_none() {
                self.tool_finished(key);
            }
            return Ok(());
        }
        if !first && status == ToolStatus::Running && !slot.due() {
            self.sink
                .command_output_hub()
                .buffered_output(&self.job.thread, &slot.item);
            return Ok(());
        }
        slot.last_flush = Some(Instant::now());
        let item = slot.item.clone();
        self.flush_activity(item).await?;
        if status == ToolStatus::Running {
            let slot = self
                .slots
                .tools
                .get_mut(key)
                .ok_or("missing running tool")?;
            slot.pending = false;
            if first
                && parent.is_none()
                && let Some(budget) = self.budget.as_mut()
            {
                budget.record(&slot.item, received_at);
            }
        } else if let Some(slot) = self.slots.tools.remove(key)
            && matches!(status, ToolStatus::Completed | ToolStatus::Failed)
            && parent.is_none()
            && let Some(budget) = self.budget.as_mut()
            && budget.record(&slot.item, received_at)
        {
            self.evaluate_budget(None)?;
        }
        Ok(())
    }

    pub(crate) async fn append_item_output(&mut self, key: &str, delta: &str) -> ExecResult {
        // A late delta for an absent tool must never create an invented tool name.
        let Some(slot) = self.slots.tools.get_mut(key) else {
            return Ok(());
        };
        if !delta.is_empty() {
            if slot.executing {
                self.timing.tool_progress(key);
            } else if slot.item["parentItemId"].is_null() {
                slot.executing = true;
                self.timing.missing_execution_start();
                self.timing.tool_started(key);
            }
            self.job.watchdog.touch_activity();
        }
        let field = if slot.item["type"] == "file_change" {
            "diffStr"
        } else {
            "output"
        };
        if !slot.append(field, delta) {
            return Ok(());
        }
        if !slot.due() {
            self.sink
                .command_output_hub()
                .buffered_output(&self.job.thread, &slot.item);
            return Ok(());
        }
        slot.last_flush = Some(Instant::now());
        let item = slot.item.clone();
        self.flush_activity(item).await?;
        if let Some(slot) = self.slots.tools.get_mut(key) {
            slot.pending = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn command_output_burst_reaches_viewer_between_provider_snapshots()
    -> crate::provider_execution::tests::TestResult {
        use crate::provider_execution::{
            ProviderExecution,
            tests::{dispatch, fixture},
        };
        use crate::{COMMAND_OUTPUT_OVERFLOW_BYTES, CommandOutputFrameKind, CommandOutputKey};
        use coop_orchestrator::ClaimPlanOptions;
        use std::path::PathBuf;
        let (dir, sink) = fixture()?;
        let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
        service.submit(&dispatch(&sink, "stdout", "codex")?, &dir.0)?;
        let store = service.pool.store();
        let row = store
            .claim_next(
                "worker",
                ClaimPlanOptions {
                    now_ms: 1_900_000_000_000,
                    ..Default::default()
                },
            )?
            .ok_or("missing claim")?;
        let job = service
            .jobs
            .lock()
            .remove(&row.effect_id)
            .ok_or("missing job")?;
        let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
        let mut turn = Turn::new(&sink, &ctx, &job);
        turn.turn_id = Some("native".into());
        turn.publish("running", None).await?;
        let command = |status, output| ToolSpec {
            status,
            kind: ToolKind::Command {
                input: Some("echo hello".into()),
                output,
                exit_code: None,
            },
        };
        turn.upsert_tool_item("cmd", command(ToolStatus::Running, None))
            .await?;
        let slot = turn.slots.tools.get_mut("cmd").ok_or("missing command")?;
        let key = CommandOutputKey::new("stdout", slot.item["id"].as_str().ok_or("missing id")?);
        let mut sub = sink
            .command_output_hub()
            .subscribe(key.clone(), Instant::now());
        assert_eq!(sub.try_recv().ok_or("missing start")?.text, "");
        // Hold the SQLite throttle open independent of the test host's load.
        slot.last_flush = Some(Instant::now() + Duration::from_secs(60));
        for _ in 0..128 {
            turn.append_item_output("cmd", "ok\n").await?;
        }
        let mut seen = String::new();
        while seen.len() < 128 * 3 {
            let frame = tokio::time::timeout(Duration::from_secs(5), sub.recv())
                .await?
                .ok_or("lost append")?;
            assert_eq!(frame.kind, CommandOutputFrameKind::Append);
            assert!(frame.running);
            seen.push_str(&frame.text);
        }
        assert_eq!(seen, "ok\n".repeat(128));
        let big = "x".repeat(COMMAND_OUTPUT_OVERFLOW_BYTES + 1);
        turn.append_item_output("cmd", &big).await?;
        let frame = tokio::time::timeout(Duration::from_secs(5), sub.recv())
            .await?
            .ok_or("lost replacement")?;
        assert_eq!(frame.kind, CommandOutputFrameKind::Replace);
        assert_eq!(frame.text, format!("{seen}{big}"));
        let projected = || {
            sink.kernel().read(|db| {
                Ok(db.query_row(
                    "SELECT payload_json FROM orchestration_v2_projection_turn_items
                     WHERE thread_id=?1 AND turn_item_id=?2",
                    (&key.thread_id, &key.item_id),
                    |r| r.get::<_, String>(0),
                )?)
            })
        };
        assert!(serde_json::from_str::<Value>(&projected()?)?["output"].is_null());
        turn.slots
            .tools
            .get_mut("cmd")
            .ok_or("missing slot")?
            .last_flush = None;
        turn.append_item_output("cmd", " committed").await?;
        let expected = format!("{seen}{big} committed");
        assert_eq!(
            serde_json::from_str::<Value>(&projected()?)?["output"],
            expected
        );
        assert_eq!(
            sink.command_output_hub()
                .snapshot(&key)
                .ok_or("missing snapshot")?
                .text,
            expected
        );
        turn.upsert_tool_item("cmd", command(ToolStatus::Completed, Some("final".into())))
            .await?;
        let frame = sub.try_recv().ok_or("missing terminal frame")?;
        assert_eq!(frame.kind, CommandOutputFrameKind::Replace);
        assert!(!frame.running);
        assert_eq!(frame.text, "final");
        assert_eq!(
            serde_json::from_str::<Value>(&projected()?)?["output"],
            frame.text
        );
        assert!(sub.recv().await.is_none());
        Ok(())
    }

    #[test]
    fn terminal_snapshots_respect_the_same_utf8_limit_as_deltas() {
        let text = "界".repeat(MAX_STREAM_BYTES / 3 + 1);
        let mut item = json!({});
        ToolSpec::dynamic(
            ToolStatus::Completed,
            Some("read"),
            None,
            Some(&json!(text)),
        )
        .merge(&mut item);
        assert_eq!(
            item["output"],
            &text[..text.floor_char_boundary(MAX_STREAM_BYTES)]
        );
    }

    #[test]
    fn output_is_bounded_on_utf8_boundaries_and_survives_sparse_completion() {
        let mut slot = ActivitySlot {
            item: json!({}),
            executing: false,
            pending: false,
            part: None,
            last_flush: None,
        };
        ToolSpec::dynamic(
            ToolStatus::Running,
            Some("scan"),
            Some(&json!({"path":"a"})),
            None,
        )
        .merge(&mut slot.item);
        assert!(slot.append("output", &"x".repeat(MAX_STREAM_BYTES - 4)));
        assert!(slot.append("output", "🟢🟠"));
        assert!(!slot.append("output", "z"));
        ToolSpec::dynamic(ToolStatus::Completed, None, None, None).merge(&mut slot.item);
        assert_eq!(slot.item["toolName"], "scan");
        assert_eq!(slot.item["input"], json!({"path":"a"}));
        let text = slot.item["output"].as_str().unwrap_or_default();
        assert_eq!(text.len(), MAX_STREAM_BYTES);
        assert!(text.ends_with('🟢'));
    }
}
