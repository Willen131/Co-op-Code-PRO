//! Pi restarts contentIndex at zero for each assistant message.
use super::*;
use std::{collections::HashMap, time::Instant};

struct Text {
    index: usize,
    closed: bool,
}

#[derive(Default)]
pub(super) struct Stream {
    sequence: usize,
    message_bytes: usize,
    text: HashMap<u64, Text>,
    reasoning: HashMap<u64, usize>,
    last_flush: Option<Instant>,
}

impl Stream {
    // The same call can appear in toolcall_start, toolcall_end and message_end.
    // Pi's tool_execution_* frames reuse its id and own the execution pause.
    async fn generating(state: &mut Turn<'_>, call: &Value) -> Result {
        let Some(id) = call["id"].as_str().filter(|id| !id.is_empty()) else {
            return Ok(());
        };
        let spec = ToolSpec::dynamic(
            ToolStatus::Running,
            call["name"].as_str(),
            call.get("arguments"),
            None,
        );
        state.upsert_generating_tool(id, spec).await
    }

    async fn text(&mut self, state: &mut Turn<'_>, slot: u64, value: &str, done: bool) -> Result {
        if value.is_empty() && !self.text.contains_key(&slot) {
            return Ok(());
        }
        let part = self.text.entry(slot).or_insert_with(|| {
            let index = state.messages.len();
            state
                .messages
                .push((format!("pi:{}:{slot}", self.sequence), String::new()));
            Text {
                index,
                closed: false,
            }
        });
        let text = &mut state.messages[part.index].1;
        if done {
            if part.closed && (value.is_empty() || text == value) {
                return Ok(());
            }
            if !value.is_empty() && text != value {
                let next = self
                    .message_bytes
                    .saturating_sub(text.len())
                    .saturating_add(value.len());
                if next > LIMIT {
                    return Err("provider output too large".into());
                }
                text.clear();
                append(text, value)?;
                self.message_bytes = next;
            }
            part.closed = true;
            return state.complete_message(part.index).await;
        }
        if !part.closed && !value.is_empty() {
            // Segmentation must not multiply the original per-turn message limit.
            if self.message_bytes.saturating_add(value.len()) > LIMIT {
                return Err("provider output too large".into());
            }
            append(text, value)?;
            self.message_bytes += value.len();
            state
                .partial_if_due(part.index, &mut self.last_flush)
                .await?;
        }
        Ok(())
    }

    async fn thinking(
        &mut self,
        state: &mut Turn<'_>,
        slot: u64,
        value: &str,
        done: bool,
    ) -> Result {
        if value.is_empty() && !self.reasoning.contains_key(&slot) {
            return Ok(());
        }
        let key = format!("pi:{}:thinking:{slot}", self.sequence);
        let bytes = self.reasoning.entry(slot).or_default();
        let delta = if done {
            value.get(*bytes..).unwrap_or_default()
        } else {
            value
        };
        if !delta.is_empty() {
            state.reasoning_frame(&key, delta, None, !done).await?;
            *bytes = bytes.saturating_add(delta.len());
        }
        if done {
            state.complete_reasoning(Some(&key)).await?;
        }
        Ok(())
    }

    pub(super) async fn update(&mut self, state: &mut Turn<'_>, event: &Value) -> Result {
        let slot = event["contentIndex"].as_u64().unwrap_or_default();
        let partial_call = || {
            event["partial"]["content"]
                .get(usize::try_from(slot).ok()?)
                .filter(|call| call["type"] == "toolCall")
        };
        match event["type"].as_str() {
            Some("toolcall_start") => {
                if let Some(call) = partial_call() {
                    Self::generating(state, call).await?;
                }
                Ok(())
            }
            Some("toolcall_delta") => {
                if event["delta"].as_str().is_some_and(|s| !s.is_empty()) {
                    let id = partial_call().and_then(|call| call["id"].as_str());
                    state.tool_input_frame(id.unwrap_or_default());
                    state.mark_meaningful_progress();
                }
                Ok(())
            }
            Some("toolcall_end") => Self::generating(state, &event["toolCall"]).await,
            Some("text_delta") => {
                let delta = event["delta"].as_str().ok_or("invalid Pi text delta")?;
                self.text(state, slot, delta, false).await
            }
            Some("thinking_delta") => {
                let delta = event["delta"].as_str().ok_or("invalid Pi thinking delta")?;
                self.thinking(state, slot, delta, false).await
            }
            Some("text_end") => {
                self.text(
                    state,
                    slot,
                    event["content"].as_str().unwrap_or_default(),
                    true,
                )
                .await
            }
            Some("thinking_end") => {
                let value = event["content"]
                    .as_str()
                    .or_else(|| event["thinking"].as_str());
                self.thinking(state, slot, value.unwrap_or_default(), true)
                    .await
            }
            _ => Ok(()),
        }
    }

    pub(super) async fn finish(&mut self, state: &mut Turn<'_>, message: &Value) -> Result {
        if let Some(text) = message["content"].as_str() {
            self.text(state, 0, text, true).await?;
        }
        if let Some(parts) = message["content"].as_array() {
            for (index, part) in parts.iter().enumerate() {
                match part["type"].as_str() {
                    Some("toolCall") => Self::generating(state, part).await?,
                    Some("text") => {
                        self.text(
                            state,
                            index as u64,
                            part["text"].as_str().unwrap_or_default(),
                            true,
                        )
                        .await?;
                    }
                    Some("thinking") => {
                        let text = part["thinking"].as_str().unwrap_or_default();
                        self.thinking(state, index as u64, text, true).await?;
                    }
                    _ => {}
                }
            }
        }
        self.boundary(state).await
    }

    pub(super) async fn boundary(&mut self, state: &mut Turn<'_>) -> Result {
        state.end_output();
        if self.text.is_empty() && self.reasoning.is_empty() {
            return Ok(());
        }
        state.finish_active_messages().await?;
        state.complete_reasoning(None).await?;
        self.text.clear();
        self.reasoning.clear();
        self.sequence += 1;
        Ok(())
    }
}
