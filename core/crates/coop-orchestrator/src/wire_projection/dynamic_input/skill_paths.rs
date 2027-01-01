//! Retain only explicit skill file operands, never a prefix of read data.
use super::{
    JsonPrefix, MAX_DYNAMIC_VALUE_BYTES, MAX_ON_DEMAND_BYTES, Value, dynamic_summary, hidden,
    is_path, short_name, token,
};

pub(super) fn read_tool(name: &str) -> bool {
    // FILE_READ_TOOLS from packages/shared/src/toolActivity.ts plus legacy aliases.
    matches!(
        token(&short_name(name)).as_str(),
        "read"
            | "readfile"
            | "readtextfile"
            | "readmultiplefiles"
            | "view"
            | "viewfile"
            | "clientviewfile"
            | "open"
            | "openfile"
            | "cat"
            | "getfile"
            | "loadfile"
            | "fetchfile"
            | "inspectfile"
            | "showfile"
            | "fsget"
            | "fsreadfile"
            | "fsreadtextfile"
            | "readfiles"
            | "fileread"
    )
}

struct Selection {
    nodes: usize,
    remaining: usize,
    json_bytes: usize,
    paths: Vec<String>,
}

impl Selection {
    fn select(&mut self, value: &Value, depth: u8, envelope: bool) -> Option<()> {
        if depth > 8 || self.nodes == 0 || self.remaining == 0 {
            return Some(());
        }
        self.nodes -= 1;
        match value {
            Value::Object(fields) => {
                if hidden(fields) {
                    return None;
                }
                for (key, child) in fields.iter().take(128) {
                    if key.len() > 32 {
                        continue;
                    }
                    match token(key).as_str() {
                        "path" | "file" | "filename" | "filepath" | "paths" | "files"
                        | "filepaths" | "locations" | "uri" | "fileuri" | "skillpath"
                        | "absolutepath" | "relativepath" | "targetfile" | "targetfilepath"
                        | "targetpath" | "filepathabsolute" => {
                            self.select(child, depth + 1, false)?
                        }
                        "arguments" | "input" | "rawinput" | "toolinput" | "args" | "params" => {
                            self.select(child, depth + 1, true)?
                        }
                        _ => {}
                    }
                }
            }
            Value::Array(items) => {
                for item in items.iter().take(self.nodes) {
                    self.select(item, depth + 1, envelope)?;
                }
            }
            Value::String(s) if envelope && s.trim_start().starts_with(['{', '[']) => {
                self.json_bytes = self.json_bytes.checked_sub(s.len())?;
                let decoded = serde_json::from_str::<Value>(s).ok()?;
                self.select(&decoded, depth + 1, true)?;
            }
            Value::String(s)
                if !envelope
                    && is_path(s)
                    && s.trim()
                        .rsplit_once(['/', '\\'])
                        .is_some_and(|(dir, file)| {
                            !dir.is_empty() && file.eq_ignore_ascii_case("SKILL.md")
                        }) =>
            {
                let cost = serde_json::to_vec(s).ok()?.len() + 1;
                if cost <= self.remaining && !self.paths.contains(s) {
                    self.remaining -= cost;
                    self.paths.push(s.clone());
                }
            }
            _ => {}
        }
        Some(())
    }
}

pub(super) fn summary(input: &Value) -> Option<Value> {
    let mut selection = Selection {
        nodes: 512,
        remaining: MAX_DYNAMIC_VALUE_BYTES - 1024,
        json_bytes: MAX_ON_DEMAND_BYTES,
        paths: Vec::new(),
    };
    selection.select(input, 0, true)?;
    let mut out = dynamic_summary(selection.paths.first()?);
    out["paths"] = Value::from(selection.paths);
    serde_json::to_writer(JsonPrefix::default(), &out).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire_projection::WireProjector;
    use serde_json::json;

    #[test]
    fn large_reads_keep_only_skill_operands() -> serde_json::Result<()> {
        let path = r"C:\with space\demo\skill.MD";
        let mut item = json!({
            "type":"dynamic_tool", "toolName":"mcp__fs__read_text_file",
            "input":{"FiLe_PaTh":path, "files":[path,"private.txt"],
                "output":{"path":"/private/SKILL.md"}, "content":"private".repeat(4000)}
        });
        for input in [
            item["input"].clone(),
            Value::from(item["input"].to_string()),
        ] {
            item["input"] = input;
            let wire = WireProjector::project_turn_item_for_wire(&item);
            assert_eq!(wire["input"]["paths"], json!([path]));
            assert_eq!(wire["input"]["truncated"], true);
            assert!(!wire.to_string().contains("private"));
            assert!(serde_json::to_vec(&wire["input"])?.len() <= MAX_DYNAMIC_VALUE_BYTES);
            assert_eq!(WireProjector::project_turn_item_for_wire(&wire), wire);
        }
        for arguments in [
            json!({"sensitive":true,"path":path}),
            json!("private text referencing /tools/demo/SKILL.md"),
            json!({"path":"private.txt"}),
        ] {
            item["input"] = json!({"arguments":arguments,"content":"x".repeat(20000)});
            let wire = WireProjector::project_turn_item_for_wire(&item);
            assert_eq!(wire["input"], dynamic_summary("Large tool input"));
        }
        Ok(())
    }
}
