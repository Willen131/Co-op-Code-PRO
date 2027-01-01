use std::collections::{BTreeMap, HashMap};

use coop_provider_core::{ProviderAdapterEvent as Event, ProviderCoreError};
use serde_json::{Map, Value, json};

use crate::{
    DRIVER_KIND,
    control::{malformed, required},
};

#[derive(Default)]
pub(super) struct Messages(HashMap<String, Message>);

#[derive(Default)]
struct Message {
    id: String,
    blocks: BTreeMap<u64, Block>,
    current: u64,
}

#[derive(Default)]
struct Block {
    kind: String,
    text: String,
    tool: Value,
    complete: bool,
}

fn metadata(raw: &Value, id: &str, index: u64) -> Map<String, Value> {
    let mut extra = Map::new();
    for key in ["uuid", "session_id", "parent_tool_use_id"] {
        if let Some(value) = raw.get(key) {
            extra.insert(key.into(), value.clone());
        }
    }
    extra.insert("messageId".into(), id.into());
    extra.insert("streaming".into(), (raw["type"] == "stream_event").into());
    if let Some(model) = raw["message"]["model"]
        .as_str()
        .or_else(|| raw["event"]["message"]["model"].as_str())
    {
        extra.insert("model".into(), model.into());
    }
    extra.insert("index".into(), index.into());
    if let Some(usage) = raw["message"].get("usage") {
        extra.insert("usage".into(), usage.clone());
    }
    extra
}

impl Messages {
    pub(super) fn ingest(&mut self, raw: &Value) -> Result<Vec<Event>, ProviderCoreError> {
        let parent = raw["parent_tool_use_id"].as_str().unwrap_or_default();
        let msg = self.0.entry(parent.into()).or_default();
        let mut events = Vec::new();
        if raw["type"] == "stream_event" {
            let event = &raw["event"];
            let index = event["index"].as_u64().unwrap_or_default();
            let part = match required(event, "type")? {
                "message_start" => {
                    *msg = Message {
                        id: event["message"]["id"].as_str().unwrap_or_default().into(),
                        ..Message::default()
                    };
                    events.push(msg.boundary(raw, "message_start", &event["message"]["usage"]));
                    return Ok(events);
                }
                "message_delta" if event["usage"].is_object() => {
                    events.push(msg.boundary(raw, "message_delta", &event["usage"]));
                    return Ok(events);
                }
                "message_stop" => {
                    events.push(msg.boundary(raw, "message_stop", &event["usage"]));
                    return Ok(events);
                }
                "content_block_stop" => {
                    if let Some(block) = msg.blocks.get_mut(&index)
                        && block.kind == "tool_use"
                        && !block.complete
                        && let Some(input) = if block.text.is_empty() {
                            block.tool.get("input").cloned()
                        } else {
                            serde_json::from_str::<Value>(&block.text).ok()
                        }
                    {
                        block.complete = true;
                        block.text = String::new();
                        let mut item = block.tool.clone();
                        item["input"] = input;
                        item["type"] = json!("tool_input");
                        events.push(Event::TurnItemUpdated {
                            driver: DRIVER_KIND.into(),
                            turn_item: item,
                            session_scoped: None,
                            extra: metadata(raw, &msg.id, index),
                        });
                    }
                    return Ok(events);
                }
                "content_block_start" => &event["content_block"],
                "content_block_delta" => &event["delta"],
                _ => return Ok(events),
            };
            msg.current = index;
            msg.apply(raw, index, part, false, &mut events)?;
        } else {
            let id = raw["message"]["id"].as_str().unwrap_or_default();
            if !id.is_empty() && !msg.id.is_empty() && id != msg.id {
                *msg = Message::default();
            }
            if !id.is_empty() {
                msg.id = id.into();
            }
            let content = &raw["message"]["content"];
            if let Some(text) = content.as_str() {
                msg.apply(
                    raw,
                    msg.current,
                    &json!({"type":"text","text":text}),
                    true,
                    &mut events,
                )?;
            } else {
                let blocks = content
                    .as_array()
                    .ok_or_else(|| malformed("invalid assistant content"))?;
                for (i, part) in blocks.iter().enumerate() {
                    // Claude emits one completed block per assistant envelope or a full array.
                    let index = if blocks.len() == 1 {
                        msg.current
                    } else {
                        i as u64
                    };
                    msg.apply(raw, index, part, true, &mut events)?;
                }
            }
            // A full envelope can repeat every streamed block but carry the only token counts.
            if events.is_empty() && raw["message"]["usage"].is_object() {
                events.push(msg.boundary(raw, "usage", &raw["message"]["usage"]));
            }
            if id.is_empty() {
                self.0.remove(parent);
            }
        }
        Ok(events)
    }
}

impl Message {
    fn boundary(&self, raw: &Value, kind: &str, usage: &Value) -> Event {
        let mut extra = metadata(raw, &self.id, self.current);
        if usage.is_object() {
            extra.insert("usage".into(), usage.clone());
        }
        Event::ProviderSessionUpdated {
            driver: DRIVER_KIND.into(),
            provider_session: json!({"type":kind}),
            extra,
        }
    }

    fn apply(
        &mut self,
        raw: &Value,
        index: u64,
        part: &Value,
        full: bool,
        out: &mut Vec<Event>,
    ) -> Result<(), ProviderCoreError> {
        let kind = required(part, "type")?;
        let state = self.blocks.entry(index).or_default();
        let extra = metadata(raw, &self.id, index);
        let driver = DRIVER_KIND.into();
        match kind {
            "text" | "text_delta" | "thinking" | "thinking_delta" => {
                let key = kind.trim_end_matches("_delta");
                let value = part[key]
                    .as_str()
                    .ok_or_else(|| malformed("missing block text"))?;
                if state.kind != key || (full && !value.starts_with(&state.text)) {
                    *state = Block {
                        kind: key.into(),
                        ..Block::default()
                    };
                }
                let chunk = if full {
                    state.complete = true;
                    value.strip_prefix(&state.text).unwrap_or(value)
                } else {
                    value
                };
                if chunk.is_empty() {
                    return Ok(());
                }
                state.text.push_str(chunk);
                if key == "text" {
                    out.push(Event::MessageUpdated {
                        driver,
                        message: json!({
                            "id":self.id,"role":"assistant","text":chunk
                        }),
                        extra,
                    });
                } else {
                    out.push(Event::TurnItemUpdated {
                        driver,
                        turn_item: json!({
                            "type":"thinking","thinking":chunk,"text":chunk
                        }),
                        session_scoped: None,
                        extra,
                    });
                }
            }
            "tool_use" => {
                let id = required(part, "id")?;
                if state.tool["id"] == id
                    && (state.complete
                        || state.tool["input"] == part["input"]
                        || serde_json::from_str::<Value>(&state.text)
                            .is_ok_and(|input| input == part["input"]))
                {
                    state.complete |= full;
                    return Ok(());
                }
                *state = Block {
                    kind: kind.into(),
                    tool: part.clone(),
                    complete: full,
                    ..Block::default()
                };
                out.push(Event::TurnItemUpdated {
                    driver,
                    turn_item: part.clone(),
                    session_scoped: None,
                    extra,
                });
            }
            "input_json_delta" if state.kind == "tool_use" && !state.complete => {
                let chunk = part["partial_json"]
                    .as_str()
                    .ok_or_else(|| malformed("missing partial_json"))?;
                state.text.push_str(chunk);
                out.push(Event::TurnItemUpdated {
                    driver,
                    turn_item: json!({
                        "type":"input_json_delta","id":state.tool["id"],"partial_json":chunk
                    }),
                    session_scoped: None,
                    extra,
                });
            }
            _ => {}
        }
        Ok(())
    }
}

pub(super) fn tool_results(raw: &Value) -> Vec<Event> {
    raw["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, part)| part["type"] == "tool_result")
        .map(|(index, part)| Event::TurnItemUpdated {
            driver: DRIVER_KIND.into(),
            turn_item: part.clone(),
            session_scoped: None,
            extra: metadata(
                raw,
                raw["message"]["id"].as_str().unwrap_or_default(),
                index as u64,
            ),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_text_still_delivers_assistant_usage_with_its_parent()
    -> Result<(), ProviderCoreError> {
        let mut messages = Messages::default();
        let raw = json!({
            "type":"assistant", "parent_tool_use_id":"nested",
            "message":{"id":"m", "content":[{"type":"text","text":"same"}]}
        });
        let events = messages.ingest(&raw)?;
        assert!(matches!(events.as_slice(), [Event::MessageUpdated { .. }]));
        let mut repeated = raw;
        repeated["message"]["usage"] = json!({"input_tokens":4});
        let events = messages.ingest(&repeated)?;
        assert!(
            matches!(events.as_slice(), [Event::ProviderSessionUpdated {extra,..}]
            if extra["messageId"] == "m" && extra["parent_tool_use_id"] == "nested"
                && extra["usage"]["input_tokens"] == 4)
        );
        Ok(())
    }
}
