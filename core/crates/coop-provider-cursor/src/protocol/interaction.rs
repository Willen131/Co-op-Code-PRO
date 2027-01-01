use super::{DRIVER, Error, Event, field, malformed, required};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Interaction {
    ordinal: u64,
    segment: Option<Segment>,
    tools: Vec<Tool>,
}

struct Tool {
    id: String,
    kind: String,
    ordinal: u64,
}

struct Segment {
    reasoning: bool,
    text: String,
    ordinal: u64,
}

fn item(value: Value) -> Event {
    Event::TurnItemUpdated {
        driver: DRIVER.into(),
        turn_item: value,
        session_scoped: None,
        extra: Default::default(),
    }
}

impl Interaction {
    pub(super) fn next_ordinal(&self) -> u64 {
        self.ordinal + 1
    }

    fn emit_segment(&self, thread: &str, run: &str, done: bool, events: &mut Vec<Event>) {
        let Some(segment) = &self.segment else { return };
        let id = format!("{run}:segment:{}", segment.ordinal);
        if !segment.reasoning {
            events.push(Event::MessageUpdated {
                driver: DRIVER.into(),
                message: json!({
                    "id":id, "threadId":thread, "runId":run, "role":"assistant",
                    "text":segment.text, "streaming":!done
                }),
                extra: Default::default(),
            });
        }
        let mut content = json!({
            "id":id,"threadId":thread,"runId":run,"ordinal":segment.ordinal,
            "type":if segment.reasoning {"reasoning"} else {"assistant_message"},
            "text":segment.text, "streaming":!done,
            "status":if done {"completed"} else {"running"}
        });
        if !segment.reasoning {
            content["messageId"] = id.into();
        }
        events.push(item(content));
    }

    pub(super) fn finish(&mut self, thread: &str, run: &str, events: &mut Vec<Event>) {
        self.emit_segment(thread, run, true, events);
        self.segment = None;
    }

    pub(super) fn apply(
        &mut self,
        thread: &str,
        run: &str,
        update: &Value,
        events: &mut Vec<Event>,
    ) -> Result<(), Error> {
        let kind = required(update, "type")?;
        match kind {
            "text-delta" | "thinking-delta" => {
                let reasoning = kind == "thinking-delta";
                let delta = update["text"]
                    .as_str()
                    .or_else(|| update["delta"].as_str())
                    .ok_or_else(|| malformed("missing text delta"))?;
                if delta.is_empty() {
                    return Ok(());
                }
                if self
                    .segment
                    .as_ref()
                    .is_none_or(|s| s.reasoning != reasoning)
                {
                    self.finish(thread, run, events);
                    self.ordinal += 1;
                    self.segment = Some(Segment {
                        reasoning,
                        text: String::new(),
                        ordinal: self.ordinal,
                    });
                }
                if let Some(segment) = self.segment.as_mut() {
                    segment.text.push_str(delta);
                }
                self.emit_segment(thread, run, false, events);
            }
            "thinking-completed" if self.segment.as_ref().is_some_and(|s| s.reasoning) => {
                self.finish(thread, run, events);
            }
            "turn-ended" | "step-completed" => {
                self.finish(thread, run, events);
                if let Some(usage) = update.get("usage") {
                    events.push(Event::ProviderTurnUpdated {
                        driver: DRIVER.into(),
                        thread_id: Some(
                            thread.parse().map_err(|_| malformed("invalid thread ID"))?,
                        ),
                        provider_turn: json!({"id":run, "usage":usage, "status":"running"}),
                        retained_runtime_request_ids: None,
                        extra: Default::default(),
                    });
                }
            }
            "tool-call-started"
            | "partial-tool-call"
            | "tool-call-delta"
            | "tool-call-completed" => {
                self.tool(thread, run, kind, update, events)?;
            }
            "shell-output-delta" => self.shell(thread, update, events)?,
            _ => {}
        }
        Ok(())
    }

    fn tool(
        &mut self,
        thread: &str,
        run: &str,
        kind: &str,
        update: &Value,
        events: &mut Vec<Event>,
    ) -> Result<(), Error> {
        let call = &update["toolCall"];
        let id = field(update, "callId")
            .or_else(|| field(update, "toolCallId"))
            .or_else(|| field(call, "id"))
            .ok_or_else(|| malformed("missing tool call ID"))?;
        let name = field(call, "type").or_else(|| field(update, "toolName"));
        if kind != "tool-call-delta" {
            self.finish(thread, run, events);
        }
        let index = match self.tools.iter().position(|tool| tool.id == id) {
            Some(index) => index,
            None => {
                self.ordinal += 1;
                self.tools.push(Tool {
                    id: id.into(),
                    kind: String::new(),
                    ordinal: self.ordinal,
                });
                self.tools.len() - 1
            }
        };
        let tool = &mut self.tools[index];
        if let Some(name) = name {
            tool.kind = name.into();
        }
        let done = kind == "tool-call-completed";
        let result = &call["result"];
        // Cursor reports nonzero shell exits as successful tool invocations.
        let failed = result["status"] == "error"
            || update["isError"] == true
            || (tool.kind == "shell"
                && result["value"]["exitCode"].as_i64().is_some_and(|n| n != 0))
            || (tool.kind == "mcp" && result["value"]["isError"] == true);
        let status = if !done {
            "running"
        } else if failed {
            "failed"
        } else {
            "completed"
        };
        events.push(item(json!({
            "id":id, "threadId":thread,"runId":run, "ordinal":tool.ordinal,
            "type":if tool.kind == "shell" {"command_execution"} else {"dynamic_tool"},
            "name":tool.kind, "status":status, "update":update
        })));
        if done {
            self.tools.remove(index);
        }
        Ok(())
    }

    fn shell(&self, thread: &str, update: &Value, events: &mut Vec<Event>) -> Result<(), Error> {
        let event = &update["event"];
        if field(event, "case").is_some_and(|case| !matches!(case, "stdout" | "stderr")) {
            return Ok(());
        }
        let Some(chunk) = event["value"]["data"]
            .as_str()
            .or_else(|| update["delta"].as_str())
            .or_else(|| update["text"].as_str())
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let id = field(event, "toolCallId")
            .or_else(|| field(update, "toolCallId"))
            .or_else(|| field(update, "callId"));
        let Some(shell) = self
            .tools
            .iter()
            .rev()
            .find(|tool| tool.kind == "shell" && id.is_none_or(|id| tool.id == id))
        else {
            return Ok(());
        };
        events.push(Event::CommandOutputDelta {
            driver: DRIVER.into(),
            thread_id: thread.parse().map_err(|_| malformed("invalid thread ID"))?,
            item_id: shell.id.parse().map_err(|_| malformed("invalid tool ID"))?,
            chunk: chunk.into(),
            extra: Default::default(),
        });
        Ok(())
    }
}
