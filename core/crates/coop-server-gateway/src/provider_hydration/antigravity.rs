//! Project agy model variants onto the stable model + reasoning selection used by clients.
use coop_primitives::model_id::{ACP_DEFAULT_TIERS, ACP_TIERS, split_acp_tier};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Default)]
struct Family {
    levels: HashSet<String>,
    aliases: BTreeSet<String>,
    default: Option<String>,
    emitted: bool,
}

fn variant(model: &Value) -> Option<(&str, &str)> {
    if model["isCustom"] == true {
        return None;
    }
    let (slug, level) = split_acp_tier(model["slug"].as_str()?)?;
    (!matches!(slug, "default" | "antigravity-default")
        && !slug.starts_with('-')
        && slug.trim() == slug
        && !slug.contains(char::is_control))
    .then_some((slug, level))
}

// Some caches contain raw ACP rows instead of the server's provider model shape.
fn promote_id(model: &mut Value) {
    if model["slug"].is_string() || model["isCustom"] == true {
        return;
    }
    if let Some(slug) = model.as_str() {
        *model = json!({"slug":slug,"name":slug,"isCustom":false,"capabilities":null});
    } else if let Some(slug) = model["modelId"].as_str().or_else(|| model["id"].as_str()) {
        model["slug"] = json!(slug);
        complete_fields(model);
    }
}

fn complete_fields(model: &mut Value) {
    if !model["slug"].is_string() || model["isCustom"] == true {
        return;
    }
    if !model["name"].is_string() {
        model["name"] = model["slug"].clone();
    }
    model["isCustom"] = json!(false);
    if model.get("capabilities").is_none() {
        model["capabilities"] = Value::Null;
    }
}

pub(super) fn hydrate(models: &mut Vec<Value>, cache: Option<&Value>) {
    let raw = cache.and_then(|c| c.get("models").or_else(|| c.pointer("/provider/models")));
    let current = raw.and_then(|m| m["currentModelId"].as_str());
    if let Some(rows) = raw
        .and_then(|m| m["availableModels"].as_array())
        .filter(|rows| !rows.is_empty())
    {
        models.clone_from(rows);
    }
    for model in models.iter_mut() {
        promote_id(model);
        if let Some(id) = current
            && model["slug"] == id
            && model["isCustom"] != true
        {
            model["isDefault"] = json!(true);
        }
    }
    group_tiers(models);
}

fn group_tiers(models: &mut Vec<Value>) {
    let slugs: HashSet<_> = models.iter().filter_map(|m| m["slug"].as_str()).collect();
    let mut families = HashMap::<String, Family>::new();
    for model in models.iter() {
        let Some((base, tier)) = variant(model) else {
            continue;
        };
        // A literal base ID and a suffixed ID can be two distinct provider models.
        if slugs.contains(base) {
            continue;
        }
        let family = families.entry(base.to_owned()).or_default();
        family.levels.insert(tier.to_owned());
        // A full wire ID must be decoded as a tier, never as a bare alias.
        family.aliases.extend(
            model["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|alias| split_acp_tier(alias).is_none_or(|(slug, _)| slug != base))
                .map(str::to_owned),
        );
        if model["isDefault"] == true {
            family.default = Some(tier.to_owned());
        }
    }
    if families.is_empty() {
        return;
    }
    models.retain_mut(|model| {
        let Some((base, tier)) = variant(model) else {
            complete_fields(model);
            return true;
        };
        let Some(family) = families.get_mut(base) else {
            complete_fields(model);
            return true;
        };
        if family.emitted {
            return false;
        }
        family.emitted = true;
        let slug = base.to_owned();
        let tier = tier.to_owned();
        project_family(model, slug, &tier, family);
        true
    });
}

fn family_name<'a>(name: &'a str, tier: &str) -> Option<&'a str> {
    let (base, label) = if let Some(paren) = name.strip_suffix(')') {
        paren.rsplit_once('(')?
    } else {
        name.rsplit_once([' ', '-', '_'])?
    };
    let base = base.trim_end_matches([' ', '-', '_']);
    (!base.is_empty() && label.eq_ignore_ascii_case(tier)).then_some(base)
}

fn project_family(model: &mut Value, base: String, tier: &str, family: &Family) {
    let previous = model["slug"].take();
    for key in ["id", "modelId"] {
        if model[key] == previous {
            model[key] = json!(base);
        }
    }
    for key in ["name", "shortName"] {
        if let Some(name) = model[key]
            .as_str()
            .and_then(|label| family_name(label, tier))
        {
            model[key] = json!(name);
        }
    }
    if !model["name"].is_string() {
        model["name"] = json!(base);
    }
    model["slug"] = json!(base);
    model["isCustom"] = json!(false);
    model["capabilitiesProbed"] = json!(true);
    if !family.aliases.is_empty() || model.get("aliases").is_some() {
        model["aliases"] = json!(family.aliases);
    }
    let preferred = ACP_DEFAULT_TIERS
        .iter()
        .copied()
        .find(|level| family.levels.contains(*level));
    let choices: Vec<_> = ACP_TIERS
        .iter()
        .copied()
        .filter(|level| family.levels.contains(*level))
        .map(|id| {
            let mut choice = json!({"id":id,"label":id});
            if family.default.is_none() && preferred == Some(id) {
                choice["isDefault"] = json!(true);
            }
            choice
        })
        .collect();
    let mut reasoning = json!({
        "id":"thought_level","label":"Thinking","role":"reasoning","type":"select","options":choices
    });
    if let Some(level) = &family.default {
        model["isDefault"] = json!(true);
        reasoning["currentValue"] = json!(level);
    }
    if !model["capabilities"].is_object() {
        model["capabilities"] = json!({});
    }
    let field = &mut model["capabilities"]["optionDescriptors"];
    let mut descriptors = match field.take() {
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    descriptors
        .retain(|d| d["role"] != "reasoning" && d["id"] != "thought_level" && d["id"] != "effort");
    descriptors.push(reasoning);
    *field = Value::Array(descriptors);
}
