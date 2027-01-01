//! Claude Code model flags and settings.
use serde_json::{Map, Value};

pub const MODEL_ALIASES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

#[derive(Debug, PartialEq)]
pub struct ClaudeModelOptions {
    pub api_model_id: String,
    pub pinned_alias: Option<String>,
    pub effort: Option<String>,
    pub settings: Map<String, Value>,
}

pub fn compile_claude_model_selection(
    model: &str,
    options: &Map<String, Value>,
) -> ClaudeModelOptions {
    let model = model.trim();
    let api_model_id = options
        .get("apiModelId")
        .and_then(Value::as_str)
        .unwrap_or(model);
    let pinned_alias =
        (api_model_id == model && MODEL_ALIASES.contains(&model)).then(|| model.to_owned());
    let mut settings = options
        .get("settings")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for key in ["alwaysThinkingEnabled", "fastMode", "ultracode"] {
        let mut value = options.get(key);
        if key == "alwaysThinkingEnabled" {
            value = value.or_else(|| options.get("thinking"));
        }
        if let Some(enabled) = value.and_then(Value::as_bool) {
            settings.insert(key.into(), enabled.into());
        }
    }
    ClaudeModelOptions {
        api_model_id: api_model_id.to_owned(),
        pinned_alias,
        effort: options
            .get("effort")
            .and_then(Value::as_str)
            .map(str::to_owned),
        settings,
    }
}
