use coop_primitives::model_id::split_acp_tier;
use serde_json::Value;

// Only a base selection leaves the wire tier open. A legacy set_model
// selecting a complete wire id must be confirmed with that exact id.
pub(crate) fn matches_target(driver: &str, selected: &str, reply: &Value) -> bool {
    let agy = driver == "antigravity";
    let tiered = split_acp_tier(selected).filter(|_| agy);
    let matches = |value: &Value| {
        value.as_str().is_some_and(|id| {
            id == selected
                || (agy
                    && tiered.is_none()
                    && split_acp_tier(id).is_some_and(|(base, _)| base == selected))
        })
    };
    [
        reply["models"].get("currentModelId"),
        reply.get("currentModelId"),
        reply.get("modelId"),
    ]
    .into_iter()
    .flatten()
    .all(matches)
        && reply["configOptions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o["id"] == "model")
            .filter_map(|o| o.get("currentValue"))
            .all(|value| matches(value) || tiered.is_some_and(|(base, _)| value == base))
}

pub(super) fn observed_slug<'a>(
    driver: &str,
    selected: &'a str,
    reply: &'a Value,
) -> Option<&'a str> {
    if reply["success"] == false || !reply["error"].is_null() {
        return None;
    }
    let configured = reply["configOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|option| option["id"] == "model")
        .and_then(|option| option["currentValue"].as_str());
    let agy = driver == "antigravity";
    let target = if selected == "default" || (agy && selected == "antigravity-default") {
        configured
            .or_else(|| reply["models"]["currentModelId"].as_str())
            .or_else(|| reply["currentModelId"].as_str())
            .or_else(|| reply["modelId"].as_str())?
    } else {
        selected
    };
    if !matches_target(driver, target, reply) {
        return None;
    }
    let slug = if agy
        && let Some((base, _)) = split_acp_tier(target)
        && configured != Some(target)
    {
        base
    } else {
        target
    };
    super::valid_slug(slug).then_some(slug)
}
