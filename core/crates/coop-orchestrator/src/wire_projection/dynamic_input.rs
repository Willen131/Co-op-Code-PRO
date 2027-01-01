//! Keep file targets available to the UI when a tool input exceeds the wire budget.
use serde_json::{Map, Value};

use super::{MAX_DYNAMIC_VALUE_BYTES, MAX_ON_DEMAND_BYTES, dynamic_summary, fields::JsonPrefix};

mod skill_paths;

fn token(name: &str) -> String {
    name.replace(['_', '-', ' '], "").to_ascii_lowercase()
}

// Match the file operations in outputFileChanges.ts, including namespaced MCP tools.
// A suffix match alone would also expose paths from unrelated tools like TodoWrite.
fn write_tool(name: &str) -> bool {
    if name.len() > 256 || name.chars().any(char::is_control) {
        return false;
    }
    matches!(
        token(&short_name(name)).as_str(),
        "write"
            | "writefile"
            | "writetofile"
            | "writetextfile"
            | "fswrite"
            | "fswritefile"
            | "clientwritefile"
            | "clientwritetextfile"
            | "fswritetextfile"
            | "edit"
            | "editfile"
            | "editfiles"
            | "writefiles"
            | "multiedit"
            | "multieditfile"
            | "applyedits"
            | "coopdirectedit"
            | "notebookedit"
            | "fsedit"
            | "replace"
            | "replacefile"
            | "replacefilecontent"
            | "multireplacefilecontent"
            | "strreplace"
            | "strreplaceeditor"
            | "strreplacebasededittool"
            | "replaceinfile"
            | "replaceinfiles"
            | "multireplace"
            | "multireplacestringinfile"
            | "replacestringinfile"
            | "create"
            | "createfile"
            | "appendfile"
            | "appendtofile"
            | "patch"
            | "patchfile"
            | "applypatch"
            | "applydiff"
            | "delete"
            | "deletefile"
            | "removefile"
            | "move"
            | "movefile"
            | "rename"
            | "renamefile"
    )
}

fn short_name(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    let short = lower
        .strip_prefix("mcp__")
        .and_then(|s| s.split_once("__"))
        .or_else(|| lower.strip_prefix("mcp_").and_then(|s| s.split_once('_')))
        .map_or(lower.as_str(), |(_, tool)| tool);
    short.to_owned()
}

fn hidden(fields: &Map<String, Value>) -> bool {
    [
        "sensitive",
        "hidden",
        "isSecret",
        "secret",
        "writeOnly",
        "redacted",
        "inputHidden",
        "inputOmitted",
    ]
    .iter()
    .any(|key| fields.get(*key) == Some(&Value::Bool(true)))
        || matches!(
            fields.get("format").and_then(Value::as_str),
            Some("password" | "secret" | "token")
        )
}

fn envelope(key: &str) -> bool {
    matches!(
        key,
        "input"
            | "rawinput"
            | "toolinput"
            | "toolarguments"
            | "args"
            | "arguments"
            | "params"
            | "data"
            | "item"
    )
}

fn write_kind(value: &str) -> bool {
    ["edit", "write", "delete", "move"]
        .iter()
        .any(|v| value.eq_ignore_ascii_case(v))
}

fn read_only(value: &str) -> bool {
    [
        "view", "read", "search", "execute", "grep", "glob", "find", "outline", "list", "inspect",
        "cat", "stat",
    ]
    .iter()
    .any(|s| value.len() <= 32 && value.trim().eq_ignore_ascii_case(s))
}

fn is_path(s: &str) -> bool {
    s.len() <= 4096
        && !s.trim().is_empty()
        && !s.chars().any(char::is_control)
        && !s.contains('?')
        && (!s.contains("://") || (s.starts_with("file:///") && !s.contains('#')))
}

fn move_tool(name: &str) -> bool {
    matches!(
        token(&short_name(name)).as_str(),
        "move" | "movefile" | "rename" | "renamefile"
    )
}

struct Targets {
    moving: bool,
    nested_tool: Option<String>,
    excluded: bool,
    bytes: usize,
    nodes: usize,
    json_bytes: usize,
}

impl Targets {
    fn charge(&mut self, bytes: usize) -> Option<()> {
        self.bytes = self.bytes.checked_sub(bytes)?;
        Some(())
    }

    fn select(&mut self, value: &Value, key: &str, depth: usize) -> Option<Value> {
        if depth > 10 || self.nodes == 0 || self.bytes == 0 || self.excluded {
            return None;
        }
        self.nodes -= 1;
        match value {
            Value::Object(fields) => {
                if hidden(fields) {
                    self.excluded = true;
                    return None;
                }
                if envelope(key) {
                    if ["kind", "command"]
                        .iter()
                        .any(|k| value[*k].as_str().is_some_and(read_only))
                    {
                        self.excluded = true;
                        return None;
                    }
                    if self.nested_tool.is_none() {
                        self.nested_tool = ["toolName", "tool", "name"]
                            .iter()
                            .find_map(|k| value[*k].as_str())
                            .filter(|s| write_tool(s))
                            .map(short_name);
                    }
                }
                let moving = self.moving
                    || self.nested_tool.as_deref().is_some_and(move_tool)
                    || ["op", "operation", "kind"].iter().any(|k| {
                        value[*k].as_str().is_some_and(|s| {
                            s.eq_ignore_ascii_case("move") || s.eq_ignore_ascii_case("rename")
                        })
                    });
                self.charge(3)?; // braces and an optional array separator
                let mut out = Map::new();
                for (field, child) in fields.iter().take(128) {
                    if field.len() > 32 {
                        continue;
                    }
                    let normalized = token(field);
                    let keep = match normalized.as_str() {
                        "path"
                        | "file"
                        | "filename"
                        | "filepath"
                        | "targetfile"
                        | "targetfilepath"
                        | "filepathabsolute"
                        | "targetpath"
                        | "absolutepath"
                        | "relativepath"
                        | "relativeworkspacepath"
                        | "notebookpath"
                        | "fileuri"
                        | "uri"
                        | "newpath"
                        | "destination"
                        | "destinationpath"
                        | "oldpath" => child.is_string(),
                        // Replacement text also uses from/to. Do not project it as a path.
                        "to" => {
                            child.is_string()
                                && (moving
                                    || (!fields.contains_key("from")
                                        && !fields.contains_key("path")))
                        }
                        "from" => moving && child.is_string() && value["to"].is_string(),
                        "op" | "operation" => child.as_str().is_some_and(|s| {
                            write_kind(s)
                                || s.eq_ignore_ascii_case("rename")
                                || s.eq_ignore_ascii_case("remove")
                        }),
                        "source" => {
                            child.is_string()
                                && ((moving && value["to"].is_string())
                                    || value["destination"].is_string()
                                    || value["destinationPath"].is_string()
                                    || value["newPath"].is_string())
                        }
                        "kind" => child.as_str().is_some_and(write_kind),
                        "locations" | "files" | "paths" | "filepaths" | "changes" | "edits"
                        | "operations" | "updates" | "targets" | "replacements"
                        | "replacementchunks" => child.is_array() || child.is_object(),
                        _ => envelope(&normalized),
                    };
                    // Accepted keys contain only ASCII letters, spaces, hyphens and underscores.
                    if keep
                        && self.charge(field.len() + 4).is_some()
                        && let Some(selected) = self.select(child, &normalized, depth + 1)
                    {
                        out.insert(field.clone(), selected);
                    }
                }
                (!out.is_empty()).then_some(Value::Object(out))
            }
            Value::Array(items) => {
                self.charge(3)?;
                let mut out = Vec::new();
                for item in items {
                    if self.nodes == 0 || self.bytes == 0 || self.excluded {
                        break;
                    }
                    if let Some(selected) = self.select(item, key, depth + 1) {
                        out.push(selected);
                    }
                }
                (!out.is_empty()).then_some(Value::Array(out))
            }
            Value::String(s) => {
                if envelope(key) {
                    self.json_bytes = self.json_bytes.checked_sub(s.len())?;
                    if !s.trim_start().starts_with(['{', '[']) {
                        return None;
                    }
                    let decoded = serde_json::from_str::<Value>(s).ok()?;
                    return self.select(&decoded, key, depth + 1);
                }
                if matches!(
                    key,
                    "locations"
                        | "changes"
                        | "edits"
                        | "operations"
                        | "updates"
                        | "replacements"
                        | "replacementchunks"
                ) || !is_path(s)
                {
                    return None;
                }
                self.charge(serde_json::to_vec(s).ok()?.len() + 1)?;
                Some(value.clone())
            }
            _ => None,
        }
    }
}

pub(super) fn project(item: &Map<String, Value>, input: &Value) -> Value {
    if matches!(input, Value::Null | Value::Bool(_) | Value::Number(_))
        || serde_json::to_writer(JsonPrefix::default(), input).is_ok()
    {
        return input.clone();
    }
    // A raw JSON prefix may start with file contents or credentials.
    let omitted = || dynamic_summary("Large tool input");
    let name = item
        .get("toolName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| item.get("title").and_then(Value::as_str))
        .unwrap_or_default();
    let kind = item
        .get("kind")
        .and_then(Value::as_str)
        .or_else(|| input["kind"].as_str());
    if name.len() > 256 || hidden(item) {
        return omitted();
    }
    if !write_tool(name)
        && !kind.is_some_and(write_kind)
        && (skill_paths::read_tool(name) || kind.is_some_and(|k| k.eq_ignore_ascii_case("read")))
    {
        return skill_paths::summary(input).unwrap_or_else(omitted);
    }
    if kind.is_some_and(read_only) {
        return omitted();
    }
    let nested = matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "mcp" | "mcp_tool_call" | "call_tool" | "tools/call"
    );
    let write = write_tool(name) || kind.is_some_and(write_kind);
    if !nested && !write {
        return omitted();
    }
    // Leave room for the 160-character preview and MCP discriminator. The final
    // capped writer also checks JSON escaping and all structural overhead.
    let mut budget = Targets {
        moving: move_tool(name) || kind.is_some_and(move_tool),
        nested_tool: None,
        excluded: false,
        bytes: MAX_DYNAMIC_VALUE_BYTES - 1024,
        nodes: 512,
        json_bytes: MAX_ON_DEMAND_BYTES,
    };
    let mut targets = match budget.select(input, "input", 0) {
        Some(Value::Object(fields)) => fields,
        Some(Value::Array(items)) => Map::from_iter([("changes".to_owned(), Value::Array(items))]),
        _ => return omitted(),
    };
    if budget.excluded {
        return omitted();
    }
    if nested && let Some(tool) = budget.nested_tool {
        targets.insert("toolName".to_owned(), Value::from(tool));
    } else if !write {
        return omitted();
    }
    let mut out = Value::Object(targets);
    let summary = dynamic_summary(&out.to_string());
    out["summary"] = summary["summary"].clone();
    out["truncated"] = Value::Bool(true);
    if serde_json::to_writer(JsonPrefix::default(), &out).is_err() {
        return omitted();
    }
    out
}
