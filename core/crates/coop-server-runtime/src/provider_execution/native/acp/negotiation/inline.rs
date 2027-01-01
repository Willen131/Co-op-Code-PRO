//! Some agy versions express reasoning only through the model id. Keep the
//! session's wire id separate from the catalog slug, even across an empty ACK.
use super::*;
use coop_primitives::model_id::{
    ACP_DEFAULT_TIERS, ACP_TIERS, compatible_tier, fold, split_acp_tier,
};

pub(super) fn configured(opened: &Value, driver: &str) -> bool {
    driver == "antigravity" && descriptor(opened, "model").is_some()
}

// agy exposes the same catalog twice. Only the select values are legal on
// set_config_option, while availableModels can contain one id per tier.
pub(super) fn config_model(opened: &Value, requested: &str) -> Result<String> {
    let choices = config_choices(opened, "model").ok_or("missing ACP model choices")?;
    let ids = || {
        flat_choices(choices).filter_map(choice_value).filter(|id| {
            !id.trim().is_empty() && !id.contains(char::is_control) && !id.contains('`')
        })
    };
    let find = |name: &str| -> Result<Option<&str>> {
        if let Some(exact) = ids().find(|id| *id == name) {
            return Ok(Some(exact));
        }
        let key = fold(name);
        let mut matches = ids().filter(|id| !key.is_empty() && fold(id) == key);
        let first = matches.next();
        if matches.any(|id| Some(id) != first) {
            return Err("ambiguous ACP model option".into());
        }
        Ok(first)
    };
    if let Some(id) = find(requested)? {
        return Ok(id.to_owned());
    }
    if let Some((base, _)) = requested_tier(requested)
        && let Some(id) = find(base)?
    {
        return Ok(id.to_owned());
    }
    Err(ProviderExecError::failed(format!(
        "ACP model {} is unavailable in the model option",
        diagnostic_id(requested)
    )))
}

fn requested_tier(requested: &str) -> Option<(&str, &'static str)> {
    let (base, suffix) = requested.rsplit_once(['-', '_', '.', ' '])?;
    let tier = ACP_TIERS
        .iter()
        .copied()
        .find(|tier| suffix.eq_ignore_ascii_case(tier))?;
    Some((base, tier))
}

pub(super) fn implied_level(requested: &str, selected: &str) -> Option<&'static str> {
    let (base, tier) = requested_tier(requested)?;
    (fold(base) == fold(selected)).then_some(tier)
}

pub(super) fn resolve<'a>(
    ids: impl Iterator<Item = &'a str> + Clone,
    requested: &str,
    level: Option<&str>,
    current: Option<&str>,
) -> std::result::Result<Option<&'a str>, &'static str> {
    let key = fold(requested);
    if key.is_empty() {
        return Ok(None);
    }
    let matches = ids.clone().filter_map(split_acp_tier).map(|(base, _)| base);
    let base = if matches.clone().any(|base| base == requested) {
        requested
    } else {
        let mut families = matches.filter(|base| fold(base) == key);
        let Some(first) = families.next() else {
            return Ok(None);
        };
        if families.any(|other| other != first) {
            return Err("ambiguous");
        }
        first
    };
    let mut family = ids.filter_map(|id| {
        let (slug, tier) = split_acp_tier(id)?;
        (slug == base).then_some((id, tier))
    });
    let levels = family.clone().map(|(_, tier)| tier);
    let tier = if let Some(requested) = level {
        compatible_tier(requested, levels).ok_or("unavailable at the requested reasoning level")?
    } else if let Some((id, _)) = family.clone().find(|(id, _)| Some(*id) == current) {
        return Ok(Some(id));
    } else {
        ACP_DEFAULT_TIERS
            .iter()
            .copied()
            .find(|preferred| levels.clone().any(|tier| tier == *preferred))
            .ok_or("unavailable")?
    };
    Ok(family.find_map(|(id, value)| (value == tier).then_some(id)))
}

pub(super) struct InlineModel {
    base: String,
    tier: &'static str,
    choices: Vec<&'static str>,
}

impl InlineModel {
    pub(super) fn advertised(opened: &Value, driver: &str, selected: &str) -> Option<Self> {
        if driver != "antigravity" || configured(opened, driver) {
            return None;
        }
        let actual = if provider_default(driver, selected) {
            current_model(opened)?
        } else {
            selected
        };
        let (base, tier) = split_acp_tier(actual)?;
        let mut present = [false; ACP_TIERS.len()];
        for id in opened["models"]["availableModels"]
            .as_array()?
            .iter()
            .filter_map(model_id)
        {
            if id == base {
                return None;
            }
            if let Some((slug, value)) = split_acp_tier(id)
                && slug == base
                && let Some(index) = ACP_TIERS.iter().position(|v| *v == value)
            {
                present[index] = true;
            }
        }
        let choices: Vec<_> = ACP_TIERS
            .iter()
            .copied()
            .zip(present)
            .filter_map(|(value, found)| found.then_some(value))
            .collect();
        let tier = choices.iter().copied().find(|value| *value == tier)?;
        Some(Self {
            base: base.to_owned(),
            tier,
            choices,
        })
    }

    pub(super) async fn observe(self, meta: Option<&ProgramMeta>) -> bool {
        acp_models::observe_inline(meta, &self.base, self.tier, self.choices).await
    }
}

/// An unprobed catalog might use the other name. Only translate aliases if
/// the session actually advertises one. Older agents accept controls on a bare ACK.
pub(super) fn configure_control(
    inline: Option<&InlineModel>,
    request: &mut Request,
    snapshot: &Value,
) -> bool {
    let Some(key @ ("thought_level" | "effort")) = request.1["configId"].as_str() else {
        return true;
    };
    let Some(key) = [key, "thought_level", "effort"]
        .into_iter()
        .find(|key| descriptor(snapshot, key).is_some())
    else {
        return inline.is_none();
    };
    request.1["configId"] = json!(key);
    if let Some(model) = inline {
        request.1["value"] = json!(model.tier);
    }
    true
}
