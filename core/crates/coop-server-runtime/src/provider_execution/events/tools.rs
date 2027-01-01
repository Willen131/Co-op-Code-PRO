//! Provider-independent activity payloads. Updates may omit fields sent by a start frame.
use serde_json::{Value, json};

fn bounded_text(mut text: String) -> String {
    let limit = super::activities::MAX_STREAM_BYTES;
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit));
        text.shrink_to_fit();
    }
    text
}

#[test]
fn empty_terminal_input_preserves_skill_path() {
    let mut item = json!({});
    ToolSpec::dynamic(
        ToolStatus::Running,
        Some("Read"),
        Some(&json!({"path":"skills/gold/SKILL.md"})),
        None,
    )
    .merge(&mut item);
    ToolSpec::dynamic(
        ToolStatus::Completed,
        None,
        Some(&json!({})),
        Some(&json!("done")),
    )
    .merge(&mut item);
    assert_eq!(item["input"]["path"], "skills/gold/SKILL.md");
    assert_eq!(item["output"], "done");
}

pub(crate) struct ToolSpec {
    pub status: ToolStatus,
    pub kind: ToolKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl ToolStatus {
    pub(super) fn wire(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

pub(crate) enum ToolKind {
    Acp {
        name: Option<String>,
        kind: Option<String>,
        title: Option<String>,
        locations: Option<Value>,
        input: Option<Value>,
        output: Option<Value>,
    },
    Dynamic {
        name: Option<String>,
        input: Option<Value>,
        output: Option<Value>,
    },
    Command {
        input: Option<String>,
        output: Option<String>,
        exit_code: Option<i64>,
    },
    FileChange {
        file_name: Option<String>,
        changes: Option<Vec<Value>>,
        diff: Option<String>,
    },
    WebSearch {
        patterns: Vec<String>,
        results: Vec<Value>,
    },
}

impl ToolSpec {
    pub(crate) fn dynamic(
        status: ToolStatus,
        name: Option<&str>,
        input: Option<&Value>,
        output: Option<&Value>,
    ) -> Self {
        Self {
            status,
            kind: ToolKind::Dynamic {
                name: name.map(str::to_owned),
                input: input.cloned(),
                output: output.cloned(),
            },
        }
    }

    pub(crate) fn merge(self, item: &mut Value) {
        item["status"] = json!(self.status.wire());
        match self.kind {
            ToolKind::Acp {
                name,
                kind,
                title,
                locations,
                input,
                output,
            } => {
                // Keep a stable machine name across title-only progress updates.
                let name = name.or_else(|| {
                    if item["toolName"].is_string() {
                        return None;
                    }
                    kind.as_ref()
                        .filter(|s| s.as_str() != "other")
                        .or(title.as_ref())
                        .or(kind.as_ref())
                        .cloned()
                });
                if let Some(title) = title {
                    item["title"] = Value::String(title);
                }
                if let Some(kind) = kind {
                    item["kind"] = Value::String(kind);
                }
                // Locations can arrive before or after rawInput. Keep both available
                // to the same file-read detector used for other dynamic tools.
                let locations = locations.or_else(|| {
                    item["input"]["locations"]
                        .is_array()
                        .then(|| item["input"]["locations"].take())
                });
                Self {
                    status: self.status,
                    kind: ToolKind::Dynamic {
                        name,
                        input,
                        output,
                    },
                }
                .merge(item);
                if let Some(locations) = locations {
                    let input = &mut item["input"];
                    if !input.is_object() && !input.is_null() {
                        *input = json!({"rawInput":input.take()});
                    }
                    input["locations"] = locations;
                }
            }
            ToolKind::Dynamic {
                name,
                input,
                output,
            } => {
                item["type"] = json!("dynamic_tool");
                if let Some(name) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    item["toolName"] = json!(name);
                } else if item.get("toolName").is_none() {
                    item["toolName"] = Value::Null;
                }
                if let Some(input) = input.filter(|v| {
                    !v.is_null()
                        && (item["input"].is_null()
                            || !v.as_object().is_some_and(|obj| obj.is_empty()))
                }) {
                    item["input"] = input;
                } else if item.get("input").is_none() {
                    item["input"] = Value::Null;
                }
                if let Some(output) = output.filter(|v| !v.is_null() && v != "") {
                    item["output"] = match output {
                        Value::String(text) => Value::String(bounded_text(text)),
                        other => other,
                    };
                }
            }
            ToolKind::Command {
                input,
                output,
                exit_code,
            } => {
                item["type"] = json!("command_execution");
                if let Some(input) = input.filter(|s| !s.trim().is_empty()) {
                    item["input"] = Value::String(input);
                } else if !item["input"].is_string() {
                    item["input"] = json!("");
                }
                if let Some(output) = output.filter(|s| !s.is_empty()) {
                    item["output"] = Value::String(bounded_text(output));
                }
                if let Some(code) = exit_code {
                    item["exitCode"] = json!(code);
                }
            }
            ToolKind::FileChange {
                file_name,
                changes,
                diff,
            } => {
                item["type"] = json!("file_change");
                if let Some(changes) = changes.filter(|c| !c.is_empty()) {
                    item["changes"] = Value::Array(changes);
                }
                if let Some(path) = file_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| item["changes"][0]["path"].as_str())
                {
                    item["fileName"] = json!(path);
                }
                if let Some(diff) = diff.filter(|d| !d.is_empty()) {
                    item["diffStr"] = Value::String(bounded_text(diff));
                }
            }
            ToolKind::WebSearch { patterns, results } => {
                item["type"] = json!("web_search");
                if !patterns.is_empty() {
                    item["patterns"] = json!(patterns);
                }
                if !results.is_empty() {
                    item["results"] = Value::Array(results);
                }
            }
        }
    }
}
