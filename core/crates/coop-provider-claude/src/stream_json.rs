//! Stateless framing plus turn-local projection of ordered Claude frames.
use std::collections::{BTreeMap, HashSet, VecDeque};

use coop_primitives::{ProviderThreadId, ProviderTurnId};
use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderCoreError, ProviderFailure, ProviderFailureClass,
    ProviderTurnRequest, ThreadDisposition, TurnTerminalSuccessStatus as Status,
};
use serde_json::{Map, Value, json};

use crate::control::{automatic_response, malformed, required};
use crate::{DRIVER_KIND, blocks};

pub fn encode_frame(frame: &Value) -> Result<Vec<u8>, ProviderCoreError> {
    required(frame, "type")?;
    let mut encoded = serde_json::to_vec(frame)?;
    encoded.push(b'\n');
    Ok(encoded)
}

pub fn decode_frame(line: &[u8]) -> Result<Value, ProviderCoreError> {
    let frame = serde_json::from_slice(line)?;
    required(&frame, "type")?;
    Ok(frame)
}

pub(crate) fn is_replay(raw: &Value) -> bool {
    raw["isReplay"] == true || raw["is_replay"] == true
}

#[derive(Default)]
pub(crate) struct StreamState {
    session: String,
    turn: String,
    run_ordinal: u64,
    read_only: bool,
    messages: blocks::Messages,
    tasks: HashSet<String>,
    workflows: HashSet<String>,
    commands: BTreeMap<String, Value>,
    monitor_calls: VecDeque<String>,
    foreground: VecDeque<(String, String)>,
    roster_pending: bool,
    awaiting_summary: bool,
}

impl StreamState {
    pub(crate) fn running_workflow(&self, native: &str, id: &str) -> bool {
        !native.is_empty() && self.session == native && self.workflows.contains(id)
    }

    pub(crate) fn mark(
        &mut self,
        native: &str,
        ids: Vec<String>,
        waiting: bool,
    ) -> Option<(Vec<String>, Event)> {
        if native.is_empty() || self.session != native {
            return None;
        }
        let mut matched = Vec::new();
        for id in ids {
            if let Some(entry) = self.commands.get_mut(&id).and_then(Value::as_object_mut)
                && !matched.contains(&id)
            {
                if waiting {
                    entry.insert("awaited".into(), Value::Bool(true));
                } else {
                    entry.remove("awaited");
                }
                matched.push(id);
            }
        }
        Some((matched, self.roster().ok()?))
    }

    fn pending(&self) -> bool {
        self.roster_pending || !self.commands.is_empty() || !self.tasks.is_empty()
    }

    fn roster(&self) -> Result<Event, ProviderCoreError> {
        let mut extra = Map::new();
        extra.insert(
            "pendingBackgroundTasks".into(),
            Value::Array(self.commands.values().cloned().collect()),
        );
        Ok(Event::BackgroundWorkUpdated {
            driver: DRIVER_KIND.into(),
            provider_turn_id: self.turn_id()?,
            pending: self.pending(),
            extra,
        })
    }

    fn command(&mut self, id: &str, raw: &Value) {
        self.tasks.remove(id);
        self.workflows.remove(id);
        let original = self
            .foreground
            .iter()
            .find(|(task, _)| task == id)
            .map(|(_, tool)| tool.as_str())
            .filter(|s| !s.is_empty());
        let tool = raw["tool_use_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or(original);
        let entry = self
            .commands
            .entry(id.to_owned())
            .or_insert_with(|| serde_json::json!({"taskId":id,"kind":"command"}));
        if let Some(tool) = tool {
            entry["nativeItemId"] = Value::String(tool.to_owned());
            if entry["kind"] != "monitor" && self.monitor_calls.iter().any(|call| call == tool) {
                entry["kind"] = "monitor".into();
                entry["awaited"] = true.into();
            }
        }
        for (from, to) in [
            ("description", "description"),
            ("parent_task_id", "parentTaskId"),
        ] {
            if let Some(s) = raw[from].as_str().filter(|v| !v.trim().is_empty()) {
                entry[to] = Value::String(s.to_owned());
            }
        }
    }

    pub(crate) fn for_turn(req: &ProviderTurnRequest) -> Self {
        Self {
            session: req.thread_id.to_string(),
            turn: req.turn_id.to_string(),
            run_ordinal: req
                .options
                .get("runOrdinal")
                .and_then(Value::as_u64)
                .unwrap_or(1),
            read_only: req.read_only
                || req.interaction_mode == coop_primitives::InteractionMode::Plan,
            ..Self::default()
        }
    }

    fn turn_id(&self) -> Result<ProviderTurnId, ProviderCoreError> {
        ProviderTurnId::new(if self.turn.is_empty() {
            &self.session
        } else {
            &self.turn
        })
        .map_err(|_| malformed("missing turn or session id"))
    }

    pub(crate) fn normalize(&mut self, raw: &Value) -> Result<Vec<Event>, ProviderCoreError> {
        let driver = DRIVER_KIND.into();
        if is_replay(raw) {
            return Ok(Vec::new());
        }
        if self.awaiting_summary
            && raw["type"] == "user"
            && raw["parent_tool_use_id"].is_null()
            && raw["session_id"] == self.session
        {
            self.awaiting_summary = false;
            let content = &raw["message"]["content"];
            let text = content.as_str().map(str::to_owned).or_else(|| {
                content.as_array().map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|block| block["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            });
            if (raw["isSynthetic"] == true || raw["isCompactSummary"] == true)
                && let Some(text) = text.filter(|s| !s.trim().is_empty())
            {
                return Ok(vec![Event::TurnItemUpdated {
                    driver,
                    turn_item: json!({"type":"compaction_summary","text":text}),
                    session_scoped: None,
                    extra: Map::new(),
                }]);
            }
        }
        if let Some(session) = raw["session_id"].as_str() {
            if self.session != session {
                if raw["type"] == "system" && raw["subtype"] == "init" {
                    self.tasks.clear();
                    self.workflows.clear();
                    self.commands.clear();
                    self.foreground.clear();
                    self.monitor_calls.clear();
                    self.roster_pending = false;
                } else if !self.session.is_empty() && raw["type"] == "system" {
                    return Ok(Vec::new());
                } else if !self.session.is_empty() && (self.pending() || !self.workflows.is_empty())
                {
                    return Err(malformed("native session changed during background work"));
                }
            }
            self.session = session.into();
        }
        if let Some(turn) = raw["turn_id"].as_str() {
            self.turn = turn.into();
        }
        let event = match required(raw, "type")? {
            "stream_event" | "assistant" => {
                let events = self.messages.ingest(raw)?;
                for event in &events {
                    if let Event::TurnItemUpdated { turn_item, .. } = event
                        && turn_item["type"] == "tool_use"
                        && turn_item["name"] == "Monitor"
                        && let Some(id) = turn_item["id"].as_str()
                    {
                        self.monitor_calls.push_back(id.to_owned());
                        if self.monitor_calls.len() > 64 {
                            self.monitor_calls.pop_front();
                        }
                    }
                }
                return Ok(events);
            }
            "user" => return Ok(blocks::tool_results(raw)),
            "system" => return self.system(raw),
            "rate_limit_event" => Event::ProviderSessionUpdated {
                driver,
                provider_session: raw.clone(),
                extra: Map::new(),
            },
            "result" => {
                self.awaiting_summary = false;
                let terminal = self.terminal(raw)?;
                self.messages = blocks::Messages::default();
                terminal
            }
            "control_request" if raw["request"]["subtype"] == "can_use_tool" => {
                let id = required(raw, "request_id")?;
                let mut request = raw["request"].clone();
                let decision = automatic_response(raw, self.read_only)?;
                request["requestId"] = id.into();
                request
                    .as_object_mut()
                    .ok_or_else(|| malformed("invalid request"))?
                    .remove("decision");
                if let Some(response) = decision {
                    request["decision"] = response["response"]["response"].clone();
                }
                Event::RuntimeRequestUpdated {
                    driver,
                    thread_id: None,
                    runtime_request: request,
                    extra: Map::new(),
                }
            }
            "control_response" => {
                let response = &raw["response"];
                required(response, "request_id")?;
                required(response, "subtype")?;
                Event::ProviderSessionUpdated {
                    driver,
                    provider_session: response.clone(),
                    extra: Map::new(),
                }
            }
            _ => return Ok(Vec::new()),
        };
        Ok(vec![event])
    }
    fn system(&mut self, raw: &Value) -> Result<Vec<Event>, ProviderCoreError> {
        let driver = DRIVER_KIND.into();
        let mut events = Vec::new();
        match required(raw, "subtype")? {
            "api_retry" if raw["parent_tool_use_id"].is_null() => {
                return Ok(vec![Event::ProviderSessionUpdated {
                    driver,
                    provider_session: json!({"type":"api_retry"}),
                    extra: Map::new(),
                }]);
            }
            "status" if raw["status"] == "compacting" && raw["parent_tool_use_id"].is_null() => {
                return Ok(vec![Event::TurnItemUpdated {
                    driver,
                    turn_item: json!({"type":"compaction_started"}),
                    session_scoped: None,
                    extra: Map::new(),
                }]);
            }
            "compact_boundary"
                if raw["parent_tool_use_id"].is_null() && raw["compact_metadata"].is_object() =>
            {
                self.awaiting_summary = true;
                let mut metadata = raw["compact_metadata"].clone();
                metadata["id"] = raw["uuid"].clone();
                return Ok(vec![Event::TurnItemUpdated {
                    driver,
                    turn_item: json!({"type":"compaction","metadata":metadata}),
                    session_scoped: None,
                    extra: Map::new(),
                }]);
            }
            "init" => {
                self.awaiting_summary = false;
                required(raw, "session_id")?;
                self.messages = blocks::Messages::default();
                events.push(Event::ProviderThreadUpdated {
                    driver,
                    provider_thread: raw.clone(),
                    pending_background_work: None,
                    session_scoped: Some(true),
                    retained_native_turn_ids: None,
                    extra: Map::new(),
                });
                return Ok(events);
            }
            "task_started" | "task_progress" | "task_notification" => {
                let id = required(raw, "task_id")?;
                if raw["subtype"] == "task_notification" {
                    self.tasks.remove(id);
                    self.commands.remove(id);
                    self.workflows.remove(id);
                    self.foreground.retain(|(task, _)| task != id);
                } else if raw["task_type"] == "local_bash" && raw["is_backgrounded"] == false {
                    self.foreground.push_back((
                        id.to_owned(),
                        raw["tool_use_id"].as_str().unwrap_or_default().to_owned(),
                    ));
                    if self.foreground.len() > 64 {
                        self.foreground.pop_front();
                    }
                    return Ok(events);
                } else if self.foreground.iter().any(|(task, _)| task == id)
                    && !self.commands.contains_key(id)
                {
                    return Ok(events);
                } else if raw["task_type"] == "local_bash" || self.commands.contains_key(id) {
                    self.command(id, raw);
                } else {
                    self.tasks.insert(id.into());
                    if raw["task_type"] == "local_workflow"
                        || raw["workflow_progress"]
                            .as_array()
                            .is_some_and(|items| !items.is_empty())
                    {
                        self.workflows.insert(id.into());
                    }
                }
                events.push(Event::SubagentUpdated {
                    driver,
                    subagent: raw.clone(),
                    extra: Map::new(),
                });
            }
            "background_tasks_changed" => {
                if let Some(tasks) = raw["tasks"]
                    .as_array()
                    .or_else(|| raw["background_tasks"].as_array())
                {
                    let mut roster = HashSet::new();
                    for task in tasks.iter().filter(|v| v["task_type"] == "local_bash") {
                        if let Some(id) = task["task_id"].as_str().filter(|s| !s.is_empty()) {
                            roster.insert(id);
                            self.command(id, task);
                        }
                    }
                    self.commands.retain(|id, _| roster.contains(id.as_str()));
                    self.roster_pending = tasks.iter().any(|task| task.get("task_type").is_none());
                } else {
                    self.roster_pending = raw["pending"] == true;
                    if !self.roster_pending {
                        self.commands.clear();
                    }
                }
            }
            _ => return Ok(events),
        }
        events.push(self.roster()?);
        Ok(events)
    }

    fn terminal(&self, raw: &Value) -> Result<Event, ProviderCoreError> {
        let provider_thread_id =
            ProviderThreadId::new(&self.session).map_err(|_| malformed("missing session_id"))?;
        let provider_turn_id = self.turn_id()?;
        let run_ordinal = self.run_ordinal.max(1);
        let driver = DRIVER_KIND.into();
        let subtype = required(raw, "subtype")?;
        let http = raw["api_error_status"]
            .as_u64()
            .or_else(|| raw["api_error_status"].as_str()?.parse().ok());
        let reason = raw["terminal_reason"].as_str();
        let errors = raw["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().or_else(|| v["message"].as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        let error = raw["error"]["message"]
            .as_str()
            .or_else(|| raw["error"].as_str());
        let mut extra = Map::new();
        for key in [
            "uuid",
            "usage",
            "modelUsage",
            "total_cost_usd",
            "duration_ms",
            "stop_reason",
            "api_error_status",
        ] {
            if let Some(value) = raw.get(key) {
                extra.insert(key.into(), value.clone());
            }
        }
        let lower = errors.to_ascii_lowercase();
        let status = if matches!(reason, Some("aborted_tools" | "aborted_streaming"))
            || (subtype != "success" && lower.contains("interrupt"))
        {
            Status::Interrupted
        } else if subtype != "success" && lower.contains("cancel") {
            Status::Cancelled
        } else if subtype != "success"
            || raw["is_error"] == true
            || http.is_some_and(|n| n >= 400)
            || error.is_some()
            || !errors.is_empty()
            || matches!(
                reason,
                Some("api_error" | "error" | "max_turns" | "max_budget_usd")
            )
        {
            let message = error
                .or_else(|| (!errors.is_empty()).then_some(errors.as_str()))
                .or_else(|| raw["result"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Claude request failed");
            let class = match http {
                Some(402 | 429) => ProviderFailureClass::UsageLimit,
                Some(401 | 403) => ProviderFailureClass::PermissionError,
                _ => ProviderFailureClass::ProviderError,
            };
            return Ok(Event::TurnTerminalFailed {
                driver,
                provider_thread_id,
                provider_turn_id,
                run_ordinal,
                failure_item_ordinal: 1,
                failure: ProviderFailure {
                    class,
                    message: message.into(),
                    code: Some(http.map_or_else(|| subtype.to_owned(), |n| n.to_string())),
                    retryable: http.map(|n| n == 429 || n >= 500),
                    reset_at: None,
                }
                .classify(raw),
                retry: None,
                retry_started_at: None,
                thread_disposition: ThreadDisposition::Reusable,
                child_turns_continue: Some(self.pending()),
                retained_runtime_request_ids: None,
                extra,
            });
        } else {
            Status::Completed
        };
        if status == Status::Completed && raw["result"].as_str().is_some_and(|s| !s.is_empty()) {
            extra.insert("hasResultText".into(), true.into());
        }
        Ok(Event::TurnTerminalCompleted {
            driver,
            provider_thread_id,
            provider_turn_id,
            run_ordinal,
            status,
            reason: reason.map(str::to_owned),
            thread_disposition: ThreadDisposition::Reusable,
            retained_runtime_request_ids: None,
            extra,
        })
    }
}
