//! Shared availability checks for the external MCP inventory and task dispatch.
use super::{McpError, ResultValue, ShellStore, Value, error};
use crate::provider_option_sanitizer::{diagnostic_id, public, sanitize_selection_with_providers};
use serde_json::json;

fn valid_instance_id(s: &str) -> bool {
    s.len() <= 64
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn parse_selection(value: &Value, explicit: bool) -> Result<(Value, bool), McpError> {
    let instance = value["instanceId"]
        .as_str()
        .filter(|s| valid_instance_id(s))
        .ok_or_else(|| error("Invalid modelSelection.instanceId"))?;
    let model = value["model"]
        .as_str()
        .filter(|s| !s.contains(char::is_control))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error("Invalid modelSelection.model"))?;
    let explicit_options = explicit && value.get("options").is_some();
    let options = match &value["options"] {
        Value::Null => Vec::new(),
        Value::Object(map) => map
            .iter()
            .map(|(id, v)| json!({"id":id,"value":v}))
            .collect(),
        Value::Array(items) => items.clone(),
        _ if explicit_options => return Err(error("Expected model options as an array or object")),
        _ => Vec::new(),
    };
    Ok((
        json!({"instanceId":instance,"model":model,"options":options}),
        explicit_options,
    ))
}

pub(super) fn selection(
    shell: &ShellStore,
    settings: &Value,
    value: &Value,
    explicit: bool,
) -> ResultValue {
    let (mut selection, explicit_options) = parse_selection(value, explicit)?;
    let instance = selection["instanceId"]
        .as_str()
        .ok_or_else(|| error("Missing instance"))?;
    let driver = crate::workspace_roots::resolve_driver_kind(settings, instance);
    if !driver_allowed(settings, &driver) {
        return Err(error(format!(
            "Provider `{}` is unavailable.",
            diagnostic_id(instance)
        )));
    }
    crate::provider_option_sanitizer::sanitize_selection(
        shell.home_dir(),
        settings,
        &mut selection,
        None,
        explicit_options,
        explicit,
    )
    .map_err(|reason| {
        error(reason.replace(
            "Use orchestrator_capabilities ",
            "Use coop_list_capabilities ",
        ))
    })?;
    Ok(selection)
}

fn driver_allowed(settings: &Value, driver: &str) -> bool {
    settings["managedPolicy"]["limits"]["providers"]["allowedDrivers"]
        .as_array()
        .is_none_or(|allowed| allowed.iter().any(|v| v.as_str() == Some(driver)))
}

pub(crate) fn instance_online_for_project(p: &Value, settings: &Value, project_id: &str) -> bool {
    let Some(instance) = p["instanceId"].as_str().filter(|s| valid_instance_id(s)) else {
        return false;
    };
    if p["enabled"] != true
        || p["installed"] != true
        || p["status"] != "ready"
        || p["auth"]["status"] != "authenticated"
    {
        return false;
    }
    instance_allowed_for_project(
        instance,
        &public::catalog_driver(p, settings),
        settings,
        project_id,
    )
}

pub(crate) fn instance_allowed_for_project(
    instance: &str,
    driver: &str,
    settings: &Value,
    project_id: &str,
) -> bool {
    if !valid_instance_id(instance) || !driver_allowed(settings, driver) {
        return false;
    }
    if !project_id.is_empty()
        && let Some(ov) = settings["projectSettingsOverrides"][project_id]["providerInstances"]
            [instance]["enabled"]
            .as_bool()
    {
        return ov;
    }
    if let Some(cfg) = settings["providerInstances"]
        .get(instance)
        .filter(|v| v.is_object())
    {
        return cfg["enabled"]
            .as_bool()
            .or_else(|| cfg["config"]["enabled"].as_bool())
            .unwrap_or(true);
    }
    let elsewhere = settings["projectSettingsOverrides"]
        .as_object()
        .is_some_and(|map| {
            map.iter().any(|(pid, ov)| {
                pid.as_str() != project_id && ov["providerInstances"][instance]["enabled"] == true
            })
        });
    !elsewhere
        || matches!(driver, "codex" | "claudeAgent")
        || matches!(instance, "codex" | "claudeAgent")
}

fn model_slug(entry: &Value) -> Option<&str> {
    entry["slug"]
        .as_str()
        .or_else(|| entry["id"].as_str())
        .or_else(|| entry.as_str())
        .filter(|s| !s.contains(char::is_control))
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
}

fn is_hidden_model(settings: &Value, instance: &str, slug: &str) -> bool {
    settings["providerModelPreferences"][instance]["hiddenModels"]
        .as_array()
        .is_some_and(|hidden| hidden.iter().any(|h| h.as_str() == Some(slug)))
}

fn custom_model_slugs<'a>(settings: &'a Value, instance: &str) -> Vec<&'a str> {
    settings["providerInstances"][instance]["config"]["customModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(model_slug)
        .collect()
}

fn driver_default_model(driver: &str) -> Option<&'static str> {
    match driver {
        "codex" | "claudeAgent" | "cursor" | "grok" | "antigravity" | "kiro" | "opencode"
        | "pi" | "muse" | "fx" => Some(crate::workspace_roots::default_model_for_provider(driver)),
        "acpRegistry" => Some("default"),
        _ => None,
    }
}

pub(crate) fn model_available(
    p: &Value,
    settings: &Value,
    instance: &str,
    requested: &str,
) -> bool {
    if is_hidden_model(settings, instance, requested) {
        return false;
    }
    if custom_model_slugs(settings, instance).contains(&requested) {
        return true;
    }
    // The sanitizer has already resolved aliases. Re-matching a name here could
    // select a different entry whose display label happens to equal this slug.
    let catalog = p["models"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    catalog.iter().any(|row| model_slug(row) == Some(requested))
        || (catalog.is_empty()
            && driver_default_model(&public::catalog_driver(p, settings)) == Some(requested))
}

pub(crate) fn pick_provider_model(
    p: &Value,
    settings: &Value,
    instance: &str,
    driver: &str,
) -> Option<String> {
    let catalog = p["models"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut visible: Vec<(&str, bool, bool)> = catalog
        .iter()
        .filter_map(|m| {
            let slug = model_slug(m)?;
            (!is_hidden_model(settings, instance, slug)).then_some((
                slug,
                m["isDefault"] == true,
                m["isLegacy"] == true,
            ))
        })
        .collect();
    for slug in custom_model_slugs(settings, instance) {
        if !is_hidden_model(settings, instance, slug) && !visible.iter().any(|(s, _, _)| *s == slug)
        {
            visible.push((slug, false, false));
        }
    }
    if let Some(order) = settings["providerModelPreferences"][instance]["modelOrder"].as_array() {
        visible.sort_by_key(|(slug, _, _)| {
            order
                .iter()
                .position(|s| s.as_str() == Some(*slug))
                .unwrap_or(order.len())
        });
    }
    let default = driver_default_model(driver);
    visible
        .iter()
        .find(|(_, is_default, _)| *is_default)
        .or_else(|| visible.iter().find(|(s, _, _)| Some(*s) == default))
        .or_else(|| visible.iter().find(|(_, _, is_legacy)| !*is_legacy))
        .or_else(|| visible.first())
        .map(|(slug, _, _)| (*slug).to_owned())
        .or_else(|| {
            catalog.is_empty().then_some(())?;
            default
                .filter(|slug| !is_hidden_model(settings, instance, slug))
                .map(str::to_owned)
        })
}

fn sanitize_and_check_delegation(
    shell: &ShellStore,
    settings: &Value,
    providers: &[Value],
    mut sel: Value,
) -> Option<Value> {
    sanitize_selection_with_providers(settings, providers, &mut sel, None, false, true).ok()?;
    let instance = sel["instanceId"].as_str()?;
    let provider = providers.iter().find(|p| p["instanceId"] == instance)?;
    if !model_available(provider, settings, instance, sel["model"].as_str()?) {
        return None;
    }
    shell.check_delegation(&sel).ok()?;
    Some(sel)
}

fn try_configured_default(
    shell: &ShellStore,
    settings: &Value,
    providers: &[Value],
    project_id: &str,
    raw: &Value,
) -> Option<Value> {
    let (sel, _) = parse_selection(raw, false).ok()?;
    let instance = sel["instanceId"].as_str()?;
    let provider = providers.iter().find(|p| p["instanceId"] == instance)?;
    if !instance_online_for_project(provider, settings, project_id) {
        return None;
    }
    sanitize_and_check_delegation(shell, settings, providers, sel)
}

pub(super) fn resolve_preset_model(
    shell: &ShellStore,
    settings: &Value,
    project_id: &str,
    raw: &Value,
) -> ResultValue {
    let providers =
        crate::provider_hydration::build_providers_snapshot_for_home(shell.home_dir(), settings);
    try_configured_default(shell, settings, &providers, project_id, raw).ok_or_else(|| {
        error("Preset model unavailable for this project. Check coop_list_capabilities.")
    })
}

pub(super) fn resolve_default_selection(
    shell: &ShellStore,
    settings: &Value,
    project: &Value,
    project_id: &str,
) -> ResultValue {
    let providers =
        crate::provider_hydration::build_providers_snapshot_for_home(shell.home_dir(), settings);
    let project_default = if let Some(ov) =
        settings["projectSettingsOverrides"][project_id].get("defaultModelSelection")
    {
        ov.is_object().then_some(ov)
    } else if settings["projectSettingsFolded"] == true {
        None
    } else {
        project
            .get("defaultModelSelection")
            .filter(|v| v.is_object())
    };
    for candidate in [
        project_default,
        settings
            .get("defaultModelSelection")
            .filter(|v| v.is_object()),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(resolved) =
            try_configured_default(shell, settings, &providers, project_id, candidate)
        {
            return Ok(resolved);
        }
    }
    for provider in &providers {
        if !instance_online_for_project(provider, settings, project_id) {
            continue;
        }
        let Some(instance) = provider["instanceId"].as_str() else {
            continue;
        };
        let driver = public::catalog_driver(provider, settings);
        let Some(model) = pick_provider_model(provider, settings, instance, &driver) else {
            continue;
        };
        let sel = json!({"instanceId": instance, "model": model, "options": []});
        if let Some(resolved) = sanitize_and_check_delegation(shell, settings, &providers, sel) {
            return Ok(resolved);
        }
    }
    Err(error(
        "No online, authenticated, delegatable provider instance with an available model is configured. Configure or sign in to a provider, or pass an explicit modelSelection.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_defaults_must_still_be_visible_and_available() {
        let provider = json!({"driver":"claudeAgent","models":[
            {"slug":"hidden","name":"current","isDefault":true,"aliases":["old-alias"]},
            {"slug":"current"}
        ]});
        let settings = json!({
            "providerModelPreferences":{"work":{"hiddenModels":["hidden"]}},
            "providerInstances":{"work":{"config":{"customModels":[{"slug":"private"}]}}}
        });
        for unavailable in ["removed", "hidden", "old-alias"] {
            assert!(!model_available(&provider, &settings, "work", unavailable));
        }
        assert!(model_available(&provider, &settings, "work", "private"));
        assert!(model_available(&provider, &settings, "work", "current"));
        assert_eq!(
            pick_provider_model(&provider, &settings, "work", "claudeAgent").as_deref(),
            Some("current")
        );
    }
}
