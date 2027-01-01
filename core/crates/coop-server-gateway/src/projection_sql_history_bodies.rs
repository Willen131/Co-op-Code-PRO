//! Body markers must be reversible from this same snapshot after wire projection.
//! Inherited items have no corresponding local source records.
use std::collections::HashMap;

use serde_json::Value;

type Records<'a> = HashMap<&'a str, &'a Value>;

fn records(rows: &Value) -> Records<'_> {
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect()
}

struct Bodies<'a> {
    messages: Records<'a>,
    checkpoints: Records<'a>,
    subagents: Records<'a>,
}

impl Bodies<'_> {
    fn dedupe(&self, item: &mut Value) {
        match item["type"].as_str() {
            Some("user_message" | "assistant_message") => {
                if let Some(id) = item["messageId"].as_str()
                    && let Some(message) = self.messages.get(id)
                    && item["text"].as_str().is_some_and(|s| !s.is_empty())
                    && message["text"] == item["text"]
                {
                    item["text"] = Value::String(String::new());
                    item["textOmitted"] = Value::Bool(true);
                }
            }
            Some("checkpoint") => {
                if let Some(id) = item["checkpointId"].as_str()
                    && let Some(checkpoint) = self.checkpoints.get(id)
                    && item["files"]
                        .as_array()
                        .is_some_and(|files| !files.is_empty())
                    && checkpoint["files"] == item["files"]
                {
                    item["files"] = Value::Array(Vec::new());
                    item["filesOmitted"] = Value::Bool(true);
                }
            }
            Some("subagent") => {
                let Some(record) = item["subagentId"]
                    .as_str()
                    .and_then(|id| self.subagents.get(id))
                else {
                    return;
                };
                if item["prompt"].as_str().is_some_and(|s| !s.is_empty())
                    && record["promptOmitted"] != true
                    && record["prompt"] == item["prompt"]
                {
                    item["prompt"] = Value::String(String::new());
                    item["promptOmitted"] = Value::Bool(true);
                }
                if item["result"].is_string()
                    && record["resultOmitted"] != true
                    && record["result"] == item["result"]
                {
                    item["result"] = Value::Null;
                    item["resultOmitted"] = Value::Bool(true);
                }
            }
            _ => {}
        }
    }
}

pub(super) fn dedupe_snapshot(projection: &mut Value) {
    // Move the arrays out temporarily so the indexes can borrow even large
    // message bodies and checkpoint files without copying them.
    let mut visible = projection["visibleTurnItems"].take();
    let mut local = projection["turnItems"].take();
    let bodies = Bodies {
        messages: records(&projection["messages"]),
        checkpoints: records(&projection["checkpoints"]),
        subagents: records(&projection["subagents"]),
    };
    for row in visible.as_array_mut().into_iter().flatten() {
        if row["visibility"] == "local" {
            bodies.dedupe(&mut row["item"]);
        }
    }
    for item in local.as_array_mut().into_iter().flatten() {
        bodies.dedupe(item);
    }
    projection["visibleTurnItems"] = visible;
    projection["turnItems"] = local;
}
