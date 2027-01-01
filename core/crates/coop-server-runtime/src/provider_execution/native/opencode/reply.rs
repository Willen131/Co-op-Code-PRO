use super::*;
use crate::provider_execution::events::{PlanStep, ToolSpec, ToolStatus};
use interaction::v1_interaction;
use std::collections::HashMap;
use std::time::Instant;

mod ownership;
mod stream;
pub(super) use stream::{Events, stream_v1, stream_v1_async};
const MAX_PARTS: usize = 16_384;

#[derive(Default)]
pub(super) struct Reply {
    pub(super) usage: usage::Requests,
    pub(super) prior_messages: HashSet<String>,
    execution: Option<String>,
    confirmed_execution: bool,
    excluded_executions: HashSet<String>,
    started: bool,
    parts: HashSet<(String, u64)>,
    active: Option<(String, u64)>,
    index: Option<usize>,
    completed_bytes: usize,
    pub(super) text: String,
    snapshot: bool,
    published: Option<Instant>,
    reasoning: HashMap<String, Option<usize>>,
    todos_tools: HashMap<String, Option<Value>>,
    last_todos: Option<Value>,
    v1: stream::Parts,
}

impl Reply {
    pub(super) fn drain_event(
        &mut self,
        id: &str,
        message_id: &str,
        resumed: bool,
        event: &Value,
        progress: &mut crate::provider_execution::compaction::Progress,
    ) -> bool {
        let data = &event["data"];
        if !self.accept_v2_event(id, message_id, resumed, event) {
            return false;
        }
        let terminal = event["type"]
            .as_str()
            .is_some_and(|kind| rpc::OPENCODE_V2_EXECUTION_ENDS.contains(&kind));
        if terminal {
            self.usage.terminal(progress, data);
        } else if matches!(
            event["type"].as_str(),
            Some("session.step.ended" | "session.step.failed")
        ) {
            // Terminal publication owns this patch. Never resurrect an interrupted run.
            self.usage.capture(progress, data);
        }
        terminal
    }

    pub(super) fn has_started(&self) -> bool {
        self.started
    }

    pub(super) async fn text_frame(
        &mut self,
        state: &mut Turn<'_>,
        kind: &str,
        data: &Value,
    ) -> Result {
        if let (Some(active), Some(message), Some(ordinal)) = (
            &self.active,
            data["assistantMessageID"].as_str(),
            data["ordinal"].as_u64(),
        ) && (active.0 != message || active.1 != ordinal)
        {
            if self.parts.contains(&(message.to_owned(), ordinal)) {
                return Ok(());
            }
            self.flush(state, true).await?;
        }
        self.observe(kind, data)?;
        if kind == "session.text.delta" && self.text.is_empty() {
            return Ok(());
        }
        self.flush(state, false).await
    }

    pub(super) fn observe(&mut self, kind: &str, data: &Value) -> Result<bool> {
        if let Some(incoming) = data["executionID"].as_str().filter(|s| !s.is_empty())
            && self
                .execution
                .as_deref()
                .is_some_and(|active| incoming != active)
        {
            return Err("OpenCode execution changed".into());
        }
        match kind {
            "session.execution.started" => {
                self.started = true;
                if let Some(id) = data["executionID"].as_str().filter(|s| !s.is_empty()) {
                    self.execution = Some(id.to_owned());
                }
            }
            "session.text.delta" | "session.text.ended" => {
                self.started = true;
                let id = data["assistantMessageID"]
                    .as_str()
                    .ok_or("missing OpenCode message id")?;
                let ordinal = data["ordinal"]
                    .as_u64()
                    .ok_or("missing OpenCode part ordinal")?;
                if self.parts.len() >= MAX_PARTS || id.len() > 1024 {
                    return Err("too many OpenCode parts or invalid id".into());
                }
                let key = (id.to_owned(), ordinal);
                if self.parts.contains(&key) {
                    return Ok(false);
                }
                if let Some(current) = &self.active {
                    if current != &key {
                        return Err("overlapping OpenCode text parts".into());
                    }
                } else {
                    self.text.clear();
                    self.active = Some(key.clone());
                }
                if kind == "session.text.delta" {
                    append(
                        &mut self.text,
                        data["delta"].as_str().ok_or("missing OpenCode delta")?,
                    )?;
                } else {
                    // Some servers end a streamed part with an empty acknowledgement.
                    if let Some(text) = data["text"].as_str().filter(|s| !s.trim().is_empty()) {
                        self.text.clear();
                        append(&mut self.text, text)?;
                        self.snapshot = true;
                    } else if self.index.is_none()
                        && self.text.is_empty()
                        && !data["text"].is_string()
                    {
                        return Err("missing OpenCode text".into());
                    }
                    self.parts.insert(key);
                }
                if self.completed_bytes.saturating_add(self.text.len()) > LIMIT {
                    return Err("OpenCode output too large".into());
                }
            }
            "session.execution.succeeded" if self.has_started() => return Ok(true),
            "session.execution.failed" | "session.error" => {
                let detail = extract_json_error(&data["error"])
                    .or_else(|| extract_json_error(data))
                    .unwrap_or_else(|| "OpenCode execution failed".to_owned());
                return Err(ProviderExecError::failed(detail));
            }
            "session.execution.interrupted" => return Err(ProviderExecError::Interrupted),
            _ => {}
        }
        Ok(false)
    }

    pub(super) async fn flush(&mut self, state: &mut Turn<'_>, force: bool) -> Result {
        let Some(key @ (id, ordinal)) = &self.active else {
            return Ok(());
        };
        let done = force || self.parts.contains(key);
        if !self.text.is_empty() || self.index.is_some() {
            let i = *self.index.get_or_insert_with(|| {
                let index = state.messages.len();
                state
                    .messages
                    .push((format!("{id}:{ordinal}"), String::new()));
                index
            });
            // The session future can be dropped between any two frames. The turn
            // must own every byte, including deltas below the SQLite flush interval.
            let text = &mut state.messages[i].1;
            if self.snapshot {
                *text = std::mem::take(&mut self.text);
                self.snapshot = false;
            } else {
                if self.completed_bytes + text.len() + self.text.len() > LIMIT {
                    return Err("OpenCode output too large".into());
                }
                text.push_str(&self.text);
                self.text.clear();
            }
            if done {
                self.completed_bytes += text.len();
                state.complete_message(i).await?;
            } else {
                state.partial_if_due(i, &mut self.published).await?;
            }
        }
        if done {
            if let Some(key) = self.active.take() {
                self.parts.insert(key);
            }
            self.published = None;
            self.index = None;
        }
        Ok(())
    }

    async fn reason(&mut self, state: &mut Turn<'_>, id: &str, data: &Value, done: bool) -> Result {
        if self.reasoning.len() >= MAX_PARTS && !self.reasoning.contains_key(id) {
            return Err("too many OpenCode reasoning parts".into());
        }
        let entry = self.reasoning.entry(id.to_owned()).or_insert(Some(0));
        let Some(len) = entry else { return Ok(()) };
        // Final snapshots usually replay all prior deltas. Only append the unseen suffix.
        let delta = if let Some(snapshot) = data["text"].as_str() {
            snapshot.get(*len..).unwrap_or_default()
        } else {
            data["delta"].as_str().unwrap_or_default()
        };
        *len = len.saturating_add(delta.len());
        state
            .reasoning_frame(id, delta, None, !done && data["text"].as_str().is_none())
            .await?;
        if done {
            state.end_output();
            state.complete_reasoning(Some(id)).await?;
            *entry = None;
        }
        Ok(())
    }

    pub(super) async fn todos(&mut self, state: &mut Turn<'_>, raw: &Value) -> Result {
        let Some(todos) = raw.as_array() else {
            return Ok(());
        };
        if self.last_todos.as_ref() == Some(raw) {
            return Ok(());
        }
        let mut steps = Vec::new();
        for todo in todos {
            match todo["status"].as_str() {
                Some("cancelled" | "canceled") => continue,
                Some("pending" | "in_progress" | "running" | "completed" | "done") | None => {}
                _ => return Ok(()),
            }
            let Some(step) = PlanStep::parse(todo) else {
                return Ok(());
            };
            steps.push(step);
        }
        state
            .upsert_todo_plan("opencode", steps, None, None)
            .await?;
        self.last_todos = Some(raw.clone());
        Ok(())
    }

    async fn tool(
        &mut self,
        state: &mut Turn<'_>,
        id: &str,
        spec: ToolSpec,
        todos: &Value,
        generating: bool,
    ) -> Result {
        let status = spec.status;
        if let crate::provider_execution::events::ToolKind::Dynamic {
            name: Some(name), ..
        } = &spec.kind
            && name.eq_ignore_ascii_case("todowrite")
        {
            self.todos_tools.entry(id.to_owned()).or_default();
        }
        if generating {
            state.upsert_generating_tool(id, spec).await?;
        } else {
            if status != ToolStatus::Running {
                // A completed snapshot may be the first evidence of the tool.
                // It also includes execution time, so it is not a generation delta.
                state.observe_output();
            }
            state.upsert_tool_item(id, spec).await?;
        }
        // Tool arguments are proposals. A denied write must not replace the checklist.
        if status == ToolStatus::Running {
            if todos.is_array()
                && let Some(proposal) = self.todos_tools.get_mut(id)
            {
                *proposal = Some(todos.clone());
            }
        } else if let Some(proposal) = self.todos_tools.remove(id)
            && status == ToolStatus::Completed
        {
            let saved = if todos.is_null() {
                proposal.as_ref().unwrap_or(todos)
            } else {
                todos
            };
            self.todos(state, saved).await?;
        }
        Ok(())
    }

    pub(super) async fn activity(
        &mut self,
        state: &mut Turn<'_>,
        kind: &str,
        data: &Value,
    ) -> Result {
        self.started = true;
        if kind.starts_with("session.reasoning.") {
            let message = data["assistantMessageID"]
                .as_str()
                .ok_or("missing OpenCode reasoning message")?;
            let ordinal = data["ordinal"]
                .as_u64()
                .ok_or("missing reasoning ordinal")?;
            let id = format!("{message}:{ordinal}");
            return self
                .reason(state, &id, data, kind == "session.reasoning.ended")
                .await;
        }
        let id = data["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("missing tool id")?;
        let generating = kind.starts_with("session.tool.input.");
        if kind == "session.tool.input.delta" {
            if data["delta"].as_str().is_none_or(str::is_empty) {
                return Ok(());
            }
            state.tool_input_frame(id);
        }
        let status = match kind {
            "session.tool.success" => ToolStatus::Completed,
            "session.tool.failed" => ToolStatus::Failed,
            "session.tool.cancelled" | "session.tool.canceled" => ToolStatus::Cancelled,
            "session.tool.output.delta" => {
                return state
                    .append_item_output(id, data["delta"].as_str().unwrap_or_default())
                    .await;
            }
            _ => ToolStatus::Running,
        };
        let output = ["output", "error", "content", "metadata"]
            .iter()
            .find_map(|key| data.get(key).filter(|v| !v.is_null()));
        let spec = ToolSpec::dynamic(status, data["name"].as_str(), data.get("input"), output);
        let todos = data
            .pointer("/metadata/todos")
            .unwrap_or(&data["input"]["todos"]);
        self.tool(state, id, spec, todos, generating).await
    }
}
