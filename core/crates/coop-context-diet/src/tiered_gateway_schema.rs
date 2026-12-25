//! @layer L2
//! @purpose Compact single-line TS schema signature renderer and Levenshtein/token fuzzy tool self-healing
//! @invariants depth <= 4, enums <= 12, description <= 90 chars; zero panics
//! @public-surface render_json_schema_type, strip_coop_tool_prefix, levenshtein_distance, find_closest_tool_names, format_unknown_tool_message, enhance_validation_error_text

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::tiered_gateway::{
    COOP_TOOL_HELP_NAME, CompactToolSpec, MAX_DESCRIPTION_CHARS, MAX_ENUM_LITERALS,
    MAX_SCHEMA_DEPTH, McpTieredGateway,
};

pub fn render_json_schema_type(schema: &Value, depth: usize) -> String {
    let Some(map) = schema.as_object() else {
        return String::from("unknown");
    };
    if depth > MAX_SCHEMA_DEPTH {
        return String::from("unknown");
    }
    if let Some(const_val) = map.get("const") {
        return serde_json::to_string(const_val).unwrap_or_else(|_| String::from("unknown"));
    }
    if let Some(arr) = map.get("enum").and_then(Value::as_array)
        && !arr.is_empty()
    {
        let mut shown: Vec<String> = arr
            .iter()
            .take(MAX_ENUM_LITERALS)
            .map(|v| serde_json::to_string(v).unwrap_or_else(|_| String::from("unknown")))
            .collect();
        if arr.len() > MAX_ENUM_LITERALS {
            shown.push(String::from("..."));
        }
        return shown.join(" | ");
    }
    if let Some(branches) = map
        .get("anyOf")
        .and_then(Value::as_array)
        .or_else(|| map.get("oneOf").and_then(Value::as_array))
        && !branches.is_empty()
    {
        let mut seen = BTreeSet::new();
        let mut rendered = Vec::new();
        for branch in branches {
            let item = render_json_schema_type(branch, depth + 1);
            if seen.insert(item.clone()) {
                rendered.push(item);
            }
        }
        return rendered.join(" | ");
    }
    render_primitive_or_container_type(map, depth)
}

fn render_primitive_or_container_type(
    map: &serde_json::Map<String, Value>,
    depth: usize,
) -> String {
    if let Some(arr) = map.get("type").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(Value::as_str)
            .map(|t| if t == "integer" { "number" } else { t })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    match map.get("type").and_then(Value::as_str) {
        Some("string") => return String::from("string"),
        Some("boolean") => return String::from("boolean"),
        Some("null") => return String::from("null"),
        Some("number" | "integer") => return String::from("number"),
        Some("array") => {
            let item = map
                .get("items")
                .map(|v| render_json_schema_type(v, depth + 1))
                .unwrap_or_else(|| String::from("unknown"));
            return if item.contains(" | ") {
                format!("({item})[]")
            } else {
                format!("{item}[]")
            };
        }
        _ => {}
    }
    if map.get("type").and_then(Value::as_str) == Some("object") || map.contains_key("properties") {
        if let Some(Value::Object(props)) = map.get("properties")
            && !props.is_empty()
        {
            let required: HashSet<&str> = map
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let fields: Vec<String> = props
                .iter()
                .map(|(k, v)| {
                    let opt = if required.contains(k.as_str()) { "" } else { "?" };
                    format!("{k}{opt}: {}", render_json_schema_type(v, depth + 1))
                })
                .collect();
            return format!("{{ {} }}", fields.join("; "));
        }
        if let Some(add_props) = map.get("additionalProperties").filter(|v| v.is_object()) {
            return format!(
                "Record<string, {}>",
                render_json_schema_type(add_props, depth + 1)
            );
        }
        return String::from("Record<string, unknown>");
    }
    String::from("unknown")
}

pub(crate) fn summarize_description(description: Option<&str>) -> String {
    let Some(desc) = description else {
        return String::new();
    };
    let collapsed = desc.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_count = collapsed.chars().count();
    if char_count <= MAX_DESCRIPTION_CHARS {
        return collapsed;
    }
    if let Some(dot_byte) = collapsed.find(". ") {
        let dot_chars = collapsed[..dot_byte].chars().count();
        if dot_chars > 16 && dot_chars < MAX_DESCRIPTION_CHARS {
            return collapsed[..=dot_byte].to_owned();
        }
    }
    let clipped: String = collapsed.chars().take(MAX_DESCRIPTION_CHARS - 3).collect();
    format!("{}...", clipped.trim_end())
}

pub fn strip_coop_tool_prefix(name: &str) -> &str {
    name.trim()
        .strip_prefix("mcp__coop-code__")
        .or_else(|| name.trim().strip_prefix("mcp_coop-code_"))
        .unwrap_or_else(|| name.trim())
}

pub fn levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0; b_chars.len() + 1];
    for (i, &ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}

pub fn find_closest_tool_names(
    requested_name: &str,
    candidates: &[CompactToolSpec],
    limit: usize,
) -> Vec<String> {
    let target = strip_coop_tool_prefix(requested_name).to_ascii_lowercase();
    if target.is_empty() || limit == 0 {
        return Vec::new();
    }
    let split_tokens = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let target_tokens: HashSet<String> = split_tokens(&target).into_iter().collect();
    let mut scored: Vec<(String, f64)> = candidates
        .iter()
        .filter_map(|tool| {
            let lower = tool.name.to_ascii_lowercase();
            let mut score = 0.0;
            if lower.contains(&target) || target.contains(&lower) {
                score += 6.0;
            }
            for token in split_tokens(&lower) {
                if target_tokens.contains(&token) {
                    score += 3.0;
                }
            }
            let dist = levenshtein_distance(&target, &lower);
            let max_len = target.chars().count().max(lower.chars().count());
            let similarity = if max_len > 0 {
                1.0 - (dist as f64 / max_len as f64)
            } else {
                0.0
            };
            if similarity >= 0.45 {
                score += similarity * 5.0;
            }
            (score > 0.0).then(|| (tool.name.clone(), score))
        })
        .collect();
    scored.sort_by(|l, r| r.1.total_cmp(&l.1).then_with(|| l.0.cmp(&r.0)));
    scored.into_iter().take(limit).map(|(n, _)| n).collect()
}

pub fn format_unknown_tool_message(target_name: &str, permitted_tools: &[CompactToolSpec]) -> String {
    let closest = find_closest_tool_names(target_name, permitted_tools, 3);
    if closest.is_empty() {
        return format!(
            "Unknown tool \"{target_name}\". Call {COOP_TOOL_HELP_NAME} to inspect available tools."
        );
    }
    let by_name: HashMap<&str, &CompactToolSpec> =
        permitted_tools.iter().map(|t| (t.name.as_str(), t)).collect();
    let mut lines = vec![format!("Unknown tool \"{target_name}\". Did you mean:")];
    for name in closest {
        if let Some(tool) = by_name.get(name.as_str()) {
            lines.push(McpTieredGateway::format_compact_tool_signature(tool));
        }
    }
    lines.join("\n")
}

pub fn enhance_validation_error_text(
    message: &str,
    is_ai_error_tag: bool,
    tool: &CompactToolSpec,
) -> String {
    static PARAM_ERR_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let matches_param = PARAM_ERR_RE
        .get_or_init(|| {
            Regex::new(r"(?i)Unknown argument|Missing key|Expected |Invalid input|ToolParameterValidationError|Invalid params|must be ")
                .ok()
        })
        .as_ref()
        .is_some_and(|re| re.is_match(message));
    if !is_ai_error_tag && !matches_param {
        return message.to_owned();
    }
    let signature = McpTieredGateway::format_compact_tool_signature(tool);
    if message.contains(&signature) {
        return message.to_owned();
    }
    format!("{message}\n\nExpected signature:\n{signature}")
}
