//! OpenCode v1 groups models under providers, v2 lists individual models.
use super::*;
use crate::provider_registry::{model_context_window, positive_token_count};

pub(super) fn limit(data: &Value) -> Option<u64> {
    [data, &data["model"], &data["info"], &data["usage"]]
        .into_iter()
        .find_map(|item| {
            model_context_window(item)
                .or_else(|| positive_token_count(&item["limit"]))
                .or_else(|| positive_token_count(&item["limits"]))
        })
}

fn provider(data: &Value) -> Option<&str> {
    ["providerID", "providerId", "provider_id", "provider"]
        .into_iter()
        .find_map(|key| data[key].as_str())
        .or_else(|| data["provider"]["id"].as_str())
}

fn matches_model(
    model: &Value,
    key: Option<&str>,
    grouped: bool,
    slug: &rpc::ParsedOpenCodeModelSlug,
) -> bool {
    let mut scoped = grouped;
    for item in [model, &model["model"]] {
        if let Some(id) = provider(item) {
            if !id.eq_ignore_ascii_case(&slug.provider_id) {
                return false;
            }
            scoped = true;
        }
    }
    let matches = |id: &str| {
        (scoped && id.eq_ignore_ascii_case(&slug.model_id))
            || id.split_once('/').is_some_and(|(prefix, name)| {
                prefix.eq_ignore_ascii_case(&slug.provider_id)
                    && name.eq_ignore_ascii_case(&slug.model_id)
            })
    };
    key.is_some_and(matches)
        || [model, &model["model"]].into_iter().any(|item| {
            ["id", "modelID", "modelId", "model_id", "model"]
                .into_iter()
                .filter_map(|field| item[field].as_str())
                .any(matches)
        })
}

fn models(data: &Value, grouped: bool, slug: &rpc::ParsedOpenCodeModelSlug) -> Option<u64> {
    match data {
        Value::Array(items) => items
            .iter()
            .filter(|model| matches_model(model, None, grouped, slug))
            .find_map(limit),
        Value::Object(items) => items
            .iter()
            .filter(|(key, model)| matches_model(model, Some(key), grouped, slug))
            .find_map(|(_, model)| limit(model)),
        _ => None,
    }
}

pub(super) fn model_limit(catalog: &Value, slug: &rpc::ParsedOpenCodeModelSlug) -> Option<u64> {
    let data = catalog.get("data").unwrap_or(catalog);
    for providers in [&data["all"], &data["providers"], data] {
        let group_limit = |key: Option<&str>, item: &Value| {
            let id = provider(item).or_else(|| item["id"].as_str()).or(key)?;
            if !id.eq_ignore_ascii_case(&slug.provider_id) {
                return None;
            }
            models(&item["models"], true, slug)
        };
        let found = match providers {
            Value::Array(items) => items.iter().find_map(|v| group_limit(None, v)),
            Value::Object(items) => items.iter().find_map(|(k, v)| group_limit(Some(k), v)),
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    models(data.get("models").unwrap_or(data), false, slug)
}

pub(super) async fn fetch(
    request: RequestBuilder,
    slug: &rpc::ParsedOpenCodeModelSlug,
) -> Option<u64> {
    // A cold server initializes plugins while opening the event subscription.
    match read_json(request.timeout(rpc::OPENCODE_V2_SUBSCRIPTION_TIMEOUT)).await {
        Ok(data) => model_limit(&data, slug),
        Err(_) => {
            tracing::debug!("OpenCode did not return a model catalog");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_accepts_nested_models_and_qualified_aliases_only_for_selected_provider() -> Result {
        let slug = rpc::parse_open_code_model_slug("work/vendor/alpha").ok_or("slug")?;
        for catalog in [
            json!({"data":{"providers":{"WORK":{"models":{"Vendor/Alpha":{"limits":{"context":300}}}}}}}),
            json!({"data":{"models":[{"id":"work/vendor/ALPHA","contextWindow":300}]}}),
            json!({"data":[{"provider":{"id":"work"},"model":{"id":"vendor/alpha","limit":{"input":300}}}]}),
            json!({"data":[{"providerID":"work","id":"alias","modelID":"vendor/alpha","limit":{"context":300}}]}),
            json!({"models":{"work/vendor/alpha":{"context_window":300}}}),
        ] {
            assert_eq!(model_limit(&catalog, &slug), Some(300), "{catalog}");
        }
        let others = json!({"data":[
            {"providerId":"other","id":"work/vendor/alpha","limit":{"context":800}},
            {"id":"vendor/alpha","contextWindow":700},
            {"providerID":"work","id":"vendor/alpha","limit":{"output":256,"input":0}},
            {"providerID":"work","id":"alpha","contextWindow":900}
        ]});
        assert_eq!(model_limit(&others, &slug), None);
        Ok(())
    }
}
