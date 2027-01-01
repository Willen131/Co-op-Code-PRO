use super::{McpError, ResultValue, ShellStore, Value, invalid, json, required};
use crate::external_mcp::provider_selection::{
    instance_allowed_for_project, instance_online_for_project, model_available, pick_provider_model,
};
use crate::provider_option_sanitizer::{
    diagnostic_id, instance_catalog, sanitize_selection_with_providers,
};

fn instance_for_driver(
    shell: &ShellStore,
    settings: &Value,
    project_id: &str,
    driver: &str,
) -> Result<String, McpError> {
    let providers =
        crate::provider_hydration::build_providers_snapshot_for_home(shell.home_dir(), settings);
    let mut candidates = Vec::new();
    for provider in &providers {
        if provider["driver"] != driver
            || !instance_online_for_project(provider, settings, project_id)
        {
            continue;
        }
        let instance = required(provider, "instanceId")?;
        if instance == driver {
            return Ok(instance.to_owned());
        }
        candidates.push(instance);
    }
    if let [only] = candidates.as_slice() {
        return Ok((*only).to_owned());
    }
    if candidates.is_empty() {
        return Err(invalid(
            "No online provider instance matches driverKind. Check orchestrator_capabilities and choose an available providerInstanceId.",
        ));
    }
    let choices = candidates
        .into_iter()
        .take(16)
        .map(diagnostic_id)
        .collect::<Vec<_>>();
    Err(invalid(&format!(
        "Multiple online instances match driverKind. Set target.providerInstanceId to one of {}.",
        choices.join(", ")
    )))
}

fn default_selection(
    provider: &Value,
    settings: &Value,
    project_id: &str,
    instance: &str,
    driver: &str,
) -> ResultValue {
    for preference in [
        &settings["projectSettingsOverrides"][project_id]["defaultModelSelection"],
        &settings["defaultModelSelection"],
    ] {
        if preference["instanceId"] != instance {
            continue;
        }
        let mut preferred = preference.clone();
        if sanitize_selection_with_providers(
            settings,
            std::slice::from_ref(provider),
            &mut preferred,
            None,
            false,
            true,
        )
        .is_ok()
            && let Some(model) = preferred["model"].as_str()
            && model_available(provider, settings, instance, model)
        {
            let mut selection = json!({"instanceId":instance,"model":model});
            // A saved agy default may encode its level in the model ID. Preserve
            // the validated level unless target.options explicitly replaces it.
            if driver == "antigravity" {
                selection["options"] = preferred["options"].take();
            }
            return Ok(selection);
        }
    }
    pick_provider_model(provider, settings, instance, driver)
        .map(|model| json!({"instanceId":instance,"model":model}))
        .ok_or_else(|| invalid("No usable default model for this provider. Check orchestrator_capabilities and set target.model."))
}

pub(super) fn target_selection(
    shell: &ShellStore,
    settings: &Value,
    project_id: &str,
    inherited: &Value,
    preset_model: bool,
    target: &Value,
) -> ResultValue {
    let target_model = target
        .get("model")
        .map(|_| required(target, "model"))
        .transpose()?;
    let requested = if target.get("providerInstanceId").is_some() {
        required(target, "providerInstanceId")?.to_owned()
    } else if target.get("driverKind").is_some() {
        instance_for_driver(shell, settings, project_id, required(target, "driverKind")?)?
    } else {
        required(inherited, "instanceId")?.to_owned()
    };
    let driver = crate::workspace_roots::resolve_driver_kind(settings, &requested);
    if !instance_allowed_for_project(&requested, &driver, settings, project_id) {
        return Err(invalid(
            "Provider instance unavailable for this project. Check orchestrator_capabilities and choose another providerInstanceId.",
        ));
    }
    if target.get("driverKind").is_some_and(|dk| dk != &driver) {
        return Err(invalid("Provider and driver must match."));
    }
    let switched = inherited["instanceId"] != requested;
    let mut selection = if switched {
        if target_model.is_none() {
            let provider = instance_catalog(shell.home_dir(), settings, &requested);
            default_selection(&provider, settings, project_id, &requested, &driver)?
        } else {
            json!({"instanceId":requested})
        }
    } else {
        inherited.clone()
    };
    if target_model
        .or_else(|| selection["model"].as_str())
        .is_some_and(|s| s.contains(char::is_control))
    {
        return Err(invalid("Invalid target model."));
    }
    let options = target.get("options");
    if let Some(raw) = options {
        let object = raw
            .as_object()
            .ok_or_else(|| invalid("Invalid provider options."))?;
        if object
            .values()
            .any(|value| !value.is_boolean() && !value.is_string())
        {
            return Err(invalid("Invalid provider options."));
        }
        let fields = selection
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid model selection."))?;
        fields.insert(
            "options".into(),
            Value::Array(
                object
                    .iter()
                    .map(|(id, value)| json!({"id":id,"value":value}))
                    .collect(),
            ),
        );
    }
    crate::provider_option_sanitizer::sanitize_selection(
        shell.home_dir(),
        settings,
        &mut selection,
        target_model,
        options.is_some(),
        target_model.is_some() || (preset_model && !switched),
    )
    .map_err(|msg| invalid(&msg))?;
    Ok(selection)
}
