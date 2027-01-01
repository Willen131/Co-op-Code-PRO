//! The MSP reducer already applies deltas and drops stale revisions.
use super::*;
use crate::provider_execution::events::{ToolKind, ToolSpec, ToolStatus};
use std::{borrow::Cow, collections::HashMap, time::Instant};

#[derive(Default)]
pub(super) struct Items {
    messages: HashMap<String, usize>,
    reasoning_bytes: HashMap<String, usize>,
    last_flush: Option<Instant>,
    retained: HashMap<String, usize>,
    retained_bytes: usize,
}

fn status(item: &Value) -> ToolStatus {
    match item["status"].as_str() {
        Some("completed") => ToolStatus::Completed,
        Some("failed" | "error") => ToolStatus::Failed,
        Some("cancelled" | "canceled") => ToolStatus::Cancelled,
        Some("interrupted") => ToolStatus::Interrupted,
        _ => ToolStatus::Running,
    }
}

fn text(item: &Value) -> Cow<'_, str> {
    if let Some(s) = item["text"].as_str() {
        return Cow::Borrowed(s);
    }
    if let Some(summary) = item["summary"].as_array() {
        return Cow::Owned(
            summary
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    Cow::Borrowed(item["fallbackText"].as_str().unwrap_or_default())
}

fn tool(item: &Value) -> ToolSpec {
    let output = ["visibleOutput", "output", "result"]
        .iter()
        .find_map(|name| item.get(*name).filter(|v| !v.is_null() && *v != ""));
    let input = item
        .get("input")
        .or_else(|| item.get("arguments"))
        .or_else(|| item.get("args"));
    if item["kind"] == "commandExecution" {
        let command = item["command"].as_str().or_else(|| {
            let input = input?;
            input.as_str().or_else(|| input["command"].as_str())
        });
        return ToolSpec {
            kind: ToolKind::Command {
                input: command.map(str::to_owned),
                output: output.and_then(Value::as_str).map(str::to_owned),
                exit_code: item["exitCode"].as_i64(),
            },
            status: status(item),
        };
    }
    let name = item["tool"].as_str().or_else(|| item["toolName"].as_str());
    ToolSpec::dynamic(status(item), name, input, output)
}

impl Items {
    // MSP keeps completed snapshots too. A replacement frees its prior allocation,
    // while a delta grows just the updated field, not another copy of the envelope.
    pub(super) fn account(&mut self, item: &Value, frame: &Value, bytes: usize) -> Result {
        const MAX_ITEMS: usize = 16_384;
        const MAX_RETAINED_BYTES: usize = 64 * 1024 * 1024;
        let id = item["itemId"].as_str().ok_or("missing Muse item id")?;
        let previous = self.retained.get(id).copied();
        if id.len() > 1024 || (previous.is_none() && self.retained.len() >= MAX_ITEMS) {
            return Err("Muse item limit exceeded".into());
        }
        let old = previous.unwrap_or_default();
        let next = if frame["method"] == "item/delta" {
            old.saturating_add(frame["params"]["delta"].as_str().map_or(0, str::len))
        } else {
            bytes
        };
        let total = self.retained_bytes.saturating_sub(old).saturating_add(next);
        if total > MAX_RETAINED_BYTES {
            return Err("Muse output limit exceeded".into());
        }
        self.retained_bytes = total;
        if let Some(size) = self.retained.get_mut(id) {
            *size = next;
        } else {
            self.retained.insert(id.to_owned(), next);
        }
        Ok(())
    }

    pub(super) async fn update(
        &mut self,
        state: &mut Turn<'_>,
        item: &Value,
        streaming: bool,
    ) -> Result {
        let id = item["itemId"].as_str().ok_or("missing Muse item id")?;
        let done = status(item) != ToolStatus::Running;
        if let Some(parent) = item["subagentOrigin"]["subagentId"].as_str() {
            if matches!(item["kind"].as_str(), Some("toolCall" | "commandExecution")) {
                state.upsert_child_tool(parent, id, tool(item)).await?;
            }
            return Ok(());
        }
        match item["kind"].as_str() {
            Some("agentMessage" | "assistantMessage") => {
                let text = text(item);
                let has_text = !text.is_empty();
                let index = if let Some(&index) = self.messages.get(id) {
                    // A delta may address visibleOutput or an empty field. The MSP
                    // reducer still returns the full previous text in that case.
                    if !done && (!has_text || state.messages[index].1 == text.as_ref()) {
                        return Ok(());
                    }
                    if !text.is_empty() {
                        state.messages[index].1 = text.into_owned();
                    }
                    index
                } else {
                    if text.is_empty() {
                        return Ok(());
                    }
                    let index = state.messages.len();
                    self.messages.insert(id.into(), index);
                    state.messages.push((id.into(), text.into_owned()));
                    index
                };
                if done {
                    state.complete_message(index).await?;
                } else if streaming {
                    state.partial_if_due(index, &mut self.last_flush).await?;
                } else {
                    if has_text {
                        state.observe_output();
                    }
                    state
                        .flush_partial_if_due(index, &mut self.last_flush)
                        .await?;
                }
            }
            Some("reasoning") => {
                let text = text(item);
                let offset = self.reasoning_bytes.get(id).copied().unwrap_or_default();
                if let Some(delta) = text.get(offset..).filter(|s| !s.is_empty()) {
                    state.reasoning_frame(id, delta, None, streaming).await?;
                    self.reasoning_bytes.insert(id.into(), text.len());
                }
                if done {
                    state.complete_reasoning(Some(id)).await?;
                }
            }
            Some("toolCall") if item["status"] == "generating" => {
                state.upsert_generating_tool(id, tool(item)).await?;
            }
            Some("toolCall" | "commandExecution") => state.upsert_tool_item(id, tool(item)).await?,
            Some("todoList" | "todo_list") => todo(state, item).await?,
            _ => {}
        }
        Ok(())
    }
}
