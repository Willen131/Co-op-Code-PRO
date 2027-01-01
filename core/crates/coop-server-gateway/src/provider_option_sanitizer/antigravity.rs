use super::{Descriptors, candidates, prompt_only};
use coop_primitives::model_id::compatible_tier;
use serde_json::{Value, json};

pub(super) fn reasoning(entry: &Value) -> bool {
    matches!(entry["id"].as_str(), Some("thought_level" | "effort"))
}

pub(super) fn normalize(
    options: &mut Vec<Value>,
    descriptors: Option<&Descriptors<'_>>,
    tier: Option<&str>,
    explicit: bool,
) -> Result<(), String> {
    let list = descriptors.map(|d| d.list).unwrap_or_default();
    let mut controls = list.iter().filter(|d| reasoning(d));
    // Older providers can expose *both* controls with unrelated values.
    // Treat the names as aliases only when a single control was advertised.
    let single = controls.next().filter(|_| controls.next().is_none());
    if let Some(level) = tier {
        if !explicit {
            options.retain(|o| !reasoning(o));
        }
        if options.iter().any(|o| reasoning(o) && o["value"] != level) {
            return Err("Requested model suffix conflicts with the reasoning option.".into());
        }
        if !options.iter().any(reasoning) {
            options.push(json!({"id":"thought_level","value":level}));
        }
    }
    for option in options.iter_mut().filter(|o| reasoning(o)) {
        let Some(control) = single.or_else(|| list.iter().find(|d| d["id"] == option["id"])) else {
            continue;
        };
        option["id"] = control["id"].clone();
        // An inherited legacy effort may have been withdrawn. Let normal
        // admission drop it instead of silently persisting a different choice.
        if !explicit && tier.is_none() && control["id"] == "effort" {
            continue;
        }
        let Some(requested) = option["value"].as_str() else {
            continue;
        };
        if prompt_only(control, &option["value"]) {
            continue;
        }
        let choices = candidates(control, "antigravity");
        if let Some(level) = compatible_tier(requested, choices.iter().filter_map(Value::as_str)) {
            option["value"] = json!(level);
        }
    }
    Ok(())
}
