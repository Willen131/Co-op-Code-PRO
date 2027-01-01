//! Complete model limits in the outgoing snapshot only. Never promote a default to measured usage.
use coop_server_runtime::provider_registry::{model_context_window, positive_token_count};
use serde_json::{Value, json};
use std::collections::HashMap;

fn cursor_tokens(value: &str) -> Option<u64> {
    // Cursor's SDK uses decimal K/M parameters, not the binary ACP usage size.
    let value = value.trim();
    let (digits, suffix) = value.split_at_checked(value.len().checked_sub(1)?)?;
    let multiplier = match suffix {
        "k" | "K" => 1_000,
        "m" | "M" => 1_000_000,
        _ => return None,
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = digits.parse::<u64>().ok()?.checked_mul(multiplier)?;
    positive_token_count(&Value::from(n))
}

fn cursor_catalog_window(driver: &str, model: &Value) -> Option<u64> {
    if driver != "cursor" {
        return None;
    }
    let descriptor = model["capabilities"]["optionDescriptors"]
        .as_array()?
        .iter()
        .find(|item| item["id"] == "contextWindow" && item["type"] == "select")?;
    let selected = descriptor["currentValue"].as_str().or_else(|| {
        descriptor["options"]
            .as_array()?
            .iter()
            .find(|choice| choice["isDefault"] == true)?["id"]
            .as_str()
    })?;
    cursor_tokens(selected)
}

/// Instance settings override individual limits without replacing a discovered
/// model's identity, capabilities, or default selection.
pub(super) fn merge_custom(config: &Value, models: &mut Vec<Value>) {
    let Some(custom) = config["customModels"]
        .as_array()
        .filter(|rows| !rows.is_empty())
    else {
        return;
    };
    let mut by_slug: HashMap<_, _> = models
        .iter()
        .enumerate()
        .filter_map(|(i, row)| Some((row["slug"].as_str()?.to_owned(), i)))
        .collect();
    for entry in custom {
        let Some(slug) = entry
            .as_str()
            .or_else(|| entry["slug"].as_str())
            .map(str::trim)
            .filter(|slug| !slug.is_empty())
        else {
            continue;
        };
        let index = *by_slug.entry(slug.to_owned()).or_insert_with(|| {
            let name = entry["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(slug);
            models.push(json!({
                "slug": slug, "name": name, "isCustom": true,
                "capabilities": entry["capabilities"].as_object()
            }));
            models.len() - 1
        });
        let model = &mut models[index];
        if let Some(limit) = model_context_window(entry) {
            model["maxContextTokens"] = limit.into();
        }
        if let Some(threshold) = positive_token_count(&entry["autoCompactThreshold"]) {
            model["autoCompactThreshold"] = threshold.into();
        }
    }
}

pub(super) fn hydrate(driver: &str, models: &mut [Value]) {
    for model in models {
        if positive_token_count(&model["autoCompactThreshold"]).is_none()
            && let Some(fields) = model.as_object_mut()
        {
            fields.remove("autoCompactThreshold");
        }
        let limit = model_context_window(model).or_else(|| cursor_catalog_window(driver, model));
        if let Some(limit) = limit {
            model["maxContextTokens"] = limit.into();
        } else if let Some(fields) = model.as_object_mut() {
            fields.remove("maxContextTokens");
        }
    }
}
