//! Project provider models and saved options for both MCP inventories.
//! Publish only option IDs and values accepted by the selected instance's driver.
use super::{public_option_descriptor, resolve_driver_kind, validate_driver_option};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashSet};

/// Hydrated providers carry the driver resolved by the catalog. Older entries
/// without that field use the same instance mapping as saved selections.
pub(crate) fn catalog_driver<'a>(provider: &'a Value, settings: &Value) -> Cow<'a, str> {
    match provider["driver"].as_str().filter(|s| !s.is_empty()) {
        Some(driver) => Cow::Borrowed(driver),
        None => {
            let instance = provider["instanceId"].as_str().unwrap_or_default();
            Cow::Owned(resolve_driver_kind(settings, instance))
        }
    }
}

pub(crate) fn model(driver: &str, model: &Value) -> Option<Value> {
    let slug = model["slug"].as_str()?;
    let mut item = json!({"id":slug});
    if let Some(name) = model["name"]
        .as_str()
        .filter(|n| !slug.eq_ignore_ascii_case(n))
    {
        item["label"] = json!(name);
    }
    if let Some(descriptors) = model["capabilities"]["optionDescriptors"].as_array() {
        let options: Vec<_> = descriptors
            .iter()
            .filter_map(|d| public_option_descriptor(driver, d))
            .collect();
        if !options.is_empty() {
            item["options"] = Value::Array(options);
        }
    }
    Some(item)
}

pub(crate) fn selection_options(settings: &Value, selection: &Value) -> Vec<Value> {
    let (Some(instance), Some(options)) = (
        selection["instanceId"].as_str(),
        selection["options"].as_array(),
    ) else {
        return Vec::new();
    };
    let driver = resolve_driver_kind(settings, instance);
    let mut seen = HashSet::new();
    options
        .iter()
        .filter_map(|opt| {
            let id = opt["id"].as_str()?;
            let value = &opt["value"];
            (validate_driver_option(&driver, id, value) && seen.insert(id))
                .then(|| json!({"id":id,"value":value}))
        })
        .collect()
}

pub(crate) fn note_omitted_models(provider: &mut Value, count: usize, tool: &str) {
    if count > 0 {
        provider["omittedModels"] =
            json!(provider["omittedModels"].as_u64().unwrap_or(0) + count as u64);
        provider["searchHint"] = json!(format!("Use {tool} with search to narrow the model list."));
    }
}

/// Preserve small catalogs and divide the remaining envelope among larger ones.
pub(crate) fn budget_models(data: &mut Value, bytes: usize, tool: &str) -> bool {
    budget_models_to(data, bytes, tool, 30 * 1024)
}

pub(crate) fn budget_models_to(data: &mut Value, bytes: usize, tool: &str, limit: usize) -> bool {
    if bytes > limit.saturating_sub(256)
        && let Some(providers) = data.get_mut("providers").and_then(Value::as_array_mut)
    {
        let sizes: Vec<_> = providers
            .iter()
            .map(|p| p["models"].to_string().len())
            .collect();
        let overhead = bytes.saturating_sub(sizes.iter().sum::<usize>());
        let mut remaining = limit.saturating_sub(overhead + 256 + providers.len() * 144);
        let mut order: Vec<_> = (0..providers.len()).collect();
        order.sort_by_key(|&i| sizes[i]);
        for (n, index) in order.into_iter().enumerate() {
            let mut budget = remaining / (providers.len() - n);
            let provider = &mut providers[index];
            if let Some(models) = provider["models"].as_array_mut() {
                let before = models.len();
                models.retain(|model| {
                    let bytes = model.to_string().len() + 1;
                    if bytes > budget {
                        return false;
                    }
                    budget -= bytes;
                    remaining -= bytes;
                    true
                });
                let omitted = before - models.len();
                note_omitted_models(provider, omitted, tool);
            }
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_option_name_uses_the_configured_driver_type() {
        let selection = json!({"instanceId":"work","options":[
            {"id":"thinking","value":"high","private":"discard"},
            {"id":"thinking","value":true},
            {"id":"thinking","value":"low"},
            {"id":"thinking","value":false}
        ]});
        for (driver, value) in [("pi", json!("high")), ("claudeAgent", json!(true))] {
            let settings = json!({"providerInstances":{"work":{"driver":driver}}});
            assert_eq!(
                catalog_driver(&json!({"instanceId":"work"}), &settings),
                driver
            );
            assert_eq!(
                selection_options(&settings, &selection),
                vec![json!({"id":"thinking","value":value})]
            );
        }
        assert!(selection_options(&json!({}), &selection).is_empty());
    }
}
