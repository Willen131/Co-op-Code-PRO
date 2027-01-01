//! Merge settings deltas and validate provider and model preference mutations.
use crate::GatewayError;
use coop_server_runtime::provider_execution::{driver_option_schema, validate_driver_option};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

fn invalid(field: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: format!("invalid settings field: {field}"),
    }
}

pub(super) fn merge(target: &mut Value, patch: &Value) {
    if let (Some(saved), Some(fields)) = (target.as_object_mut(), patch.as_object()) {
        for (key, value) in fields {
            merge(saved.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *target = patch.clone();
    }
}

fn entries(target: &mut Value, patch: &Value, key: &str) -> Result<(), GatewayError> {
    if target.is_null() {
        *target = json!({});
    }
    let saved = target.as_object_mut().ok_or_else(|| invalid(key))?;
    for (id, entry) in patch.as_object().ok_or_else(|| invalid(key))? {
        if entry.is_null() {
            saved.remove(id);
            continue;
        }
        let mut entry = entry.clone();
        if key == "projectSettingsOverrides" {
            if entry.get("providerInstances").is_none()
                && let Some(instances) = saved.get(id).and_then(|old| old.get("providerInstances"))
                && let Some(obj) = entry.as_object_mut()
            {
                obj.insert("providerInstances".into(), instances.clone());
            }
            if entry.as_object().is_some_and(Map::is_empty) {
                saved.remove(id);
                continue;
            }
        }
        if key == "secretProviders" {
            let account = entry["config"]["account"].as_str().unwrap_or_default();
            if entry["kind"] != "one_password"
                || account.len() > 253
                || !account
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                || !account
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err(invalid(key));
            }
            entry["config"] = json!({"account":account});
        }
        saved.insert(id.clone(), entry);
    }
    Ok(())
}

fn slug(value: &Value) -> Result<&str, GatewayError> {
    value
        .as_str()
        .filter(|s| {
            s.len() <= 64
                && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .ok_or_else(|| invalid("provider instance id or driver"))
}

fn model_text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.contains(char::is_control))
}

fn valid_descriptor(driver: &str, id: &str, descriptor: &Value) -> bool {
    let Some(schema) = driver_option_schema(driver, id) else {
        return false;
    };
    if model_text(&descriptor["label"]).is_none()
        || descriptor
            .get("description")
            .is_some_and(|v| model_text(v).is_none())
        || descriptor
            .get("promptInjectedValues")
            .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
    {
        return false;
    }
    let mut defaults = ["currentValue", "default"]
        .into_iter()
        .filter_map(|k| descriptor.get(k));
    if schema["type"] == "boolean" {
        return descriptor["type"] == "boolean"
            && descriptor.get("options").is_none()
            && descriptor.get("role").is_none()
            && defaults.all(Value::is_boolean);
    }
    let Some(choices) = descriptor["options"].as_array() else {
        return false;
    };
    if descriptor["type"] != "select"
        || choices.is_empty()
        || descriptor
            .get("role")
            .is_some_and(|role| role != "reasoning")
    {
        return false;
    }
    let mut seen = HashSet::new();
    let mut has_default = false;
    for choice in choices {
        let Some(value) = model_text(&choice["id"]) else {
            return false;
        };
        if !seen.insert(value)
            || !validate_driver_option(driver, id, &choice["id"])
            || (id == "effort" && value.eq_ignore_ascii_case("ultrathink"))
            || model_text(&choice["label"]).is_none()
            || choice
                .get("description")
                .is_some_and(|v| model_text(v).is_none())
            || choice.get("isDefault").is_some_and(|v| !v.is_boolean())
            || (choice["isDefault"] == true && has_default)
        {
            return false;
        }
        has_default |= choice["isDefault"] == true;
    }
    defaults.all(|v| v.as_str().is_some_and(|s| seen.contains(s)))
}

fn validate_custom_models(driver: &str, models: &Value) -> Result<(), GatewayError> {
    let error = || invalid("config.customModels");
    let mut slugs = HashSet::new();
    for model in models.as_array().ok_or_else(error)? {
        let name = model_text(if model.is_string() {
            model
        } else {
            &model["slug"]
        })
        .ok_or_else(error)?;
        if !slugs.insert(name)
            || name.starts_with('-')
            || model.get("name").is_some_and(|v| model_text(v).is_none())
            || ["maxContextTokens", "autoCompactThreshold"]
                .iter()
                .any(|k| {
                    model.get(*k).is_some_and(|v| {
                        !v.as_u64()
                            .is_some_and(|n| n > 0 && n <= 9_007_199_254_740_991)
                    })
                })
            || matches!((model["maxContextTokens"].as_u64(), model["autoCompactThreshold"].as_u64()),
                (Some(limit), Some(threshold)) if threshold >= limit)
        {
            return Err(error());
        }
        let caps = &model["capabilities"];
        if !caps.is_null() && !caps.is_object() {
            return Err(error());
        }
        let Some(descriptors) = caps.get("optionDescriptors") else {
            continue;
        };
        let mut ids = HashSet::new();
        for descriptor in descriptors.as_array().ok_or_else(error)? {
            let id = model_text(&descriptor["id"]).ok_or_else(error)?;
            if !ids.insert(id) || !valid_descriptor(driver, id, descriptor) {
                return Err(invalid(
                    "config.customModels.capabilities.optionDescriptors",
                ));
            }
        }
    }
    Ok(())
}

fn validate_instance(instance: &Value, previous: &Value) -> Result<(), GatewayError> {
    let driver = slug(&instance["driver"])?;
    if let Some(models) = instance["config"].get("customModels")
        && (previous["driver"] != driver || previous["config"].get("customModels") != Some(models))
    {
        validate_custom_models(driver, models)?;
    }
    if let Some(environment) = instance.get("environment") {
        for var in environment
            .as_array()
            .ok_or_else(|| invalid("environment"))?
        {
            let name = var["name"].as_str().unwrap_or_default();
            if name.len() > 128
                || !name
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || ["sensitive", "valueRedacted"]
                    .iter()
                    .any(|key| var.get(*key).is_some_and(|v| !v.is_boolean()))
                || var
                    .get("secret")
                    .is_some_and(|v| !crate::settings_secrets::is_secret_reference(v))
                || var.get("value").is_some_and(|v| {
                    !v.is_string() && !crate::settings_secrets::is_secret_reference(v)
                })
            {
                return Err(invalid("environment"));
            }
        }
    }
    Ok(())
}

fn mutate_instance(
    current: &Value,
    next: &mut Value,
    mutation: &Value,
) -> Result<(), GatewayError> {
    let id = slug(&mutation["instanceId"])?;
    let instances = next["providerInstances"]
        .as_object_mut()
        .ok_or_else(|| invalid("providerInstances"))?;
    match mutation["operation"].as_str() {
        Some("create") if current["providerInstances"].get(id).is_some() => {
            return Err(GatewayError::BadRequest {
                reason: format!("provider instance {id} already exists"),
            });
        }
        Some("create" | "upsert") => {
            let instance = &mutation["instance"];
            validate_instance(instance, &current["providerInstances"][id])?;
            instances.insert(id.into(), instance.clone());
        }
        Some("remove" | "delete") => {
            instances.remove(id);
        }
        _ => return Err(invalid("providerInstanceMutation")),
    }
    Ok(())
}

fn preferences<'a>(next: &'a mut Value, change: &Value) -> Result<&'a mut Value, GatewayError> {
    let provider = slug(&change["provider"])?;
    let prefs = &mut next["providerModelPreferences"];
    if prefs.is_null() {
        *prefs = json!({});
    }
    let entry = prefs
        .as_object_mut()
        .ok_or_else(|| invalid("providerModelPreferences"))?
        .entry(provider)
        .or_insert_with(|| json!({"hiddenModels":[],"modelOrder":[]}));
    if !entry.is_object() {
        return Err(invalid("providerModelPreferences"));
    }
    Ok(entry)
}

fn models(next: &mut Value, patch: &Value) -> Result<(), GatewayError> {
    for key in ["favorites", "providerModelPreferences"] {
        if !patch[key].is_null() {
            next[key] = patch[key].clone();
        } else if next[key].is_null() {
            next[key] = patch["migrateModelPreferences"][key].clone();
        }
    }
    if let Some(changes) = patch.get("setModelFavorites") {
        if next["favorites"].is_null() {
            next["favorites"] = json!([]);
        }
        let favorites = next["favorites"]
            .as_array_mut()
            .ok_or_else(|| invalid("favorites"))?;
        for change in changes
            .as_array()
            .ok_or_else(|| invalid("setModelFavorites"))?
        {
            let provider = slug(&change["provider"])?;
            let model = change["model"].as_str().ok_or_else(|| invalid("model"))?;
            let matches = |v: &Value| v["provider"] == provider && v["model"] == model;
            if change["favorite"]
                .as_bool()
                .ok_or_else(|| invalid("favorite"))?
            {
                if !favorites.iter().any(matches) {
                    favorites.push(json!({"provider":provider,"model":model}));
                }
            } else {
                favorites.retain(|v| !matches(v));
            }
        }
    }
    if let Some(changes) = patch.get("setModelsHidden") {
        for change in changes
            .as_array()
            .ok_or_else(|| invalid("setModelsHidden"))?
        {
            let hidden = &mut preferences(next, change)?["hiddenModels"];
            if hidden.is_null() {
                *hidden = json!([]);
            }
            let hidden = hidden
                .as_array_mut()
                .ok_or_else(|| invalid("hiddenModels"))?;
            let model = change["model"].as_str().ok_or_else(|| invalid("model"))?;
            hidden.retain(|v| v != model);
            if change["hidden"]
                .as_bool()
                .ok_or_else(|| invalid("hidden"))?
            {
                hidden.push(json!(model));
            }
        }
    }
    if let Some(change) = patch.get("setProviderModelOrder") {
        if !change["modelOrder"]
            .as_array()
            .is_some_and(|v| v.iter().all(Value::is_string))
        {
            return Err(invalid("modelOrder"));
        }
        preferences(next, change)?["modelOrder"] = change["modelOrder"].clone();
    }
    Ok(())
}

fn worktree_cleanup(next: &Value, patch: &Value) -> Value {
    if patch["mode"] != "custom" {
        return patch.clone();
    }
    let mut rules = json!({});
    for key in [
        "worktreeKeepWhen",
        "worktreeAfterDays",
        "worktreeSettledAfterDays",
        "worktreeOnMerge",
        "worktreeOnDelete",
        "worktreeUnchanged",
    ] {
        rules[key] = next["storageCleanup"][key].clone();
    }
    let old = &next["worktreeCleanup"];
    if old["mode"] == "custom" && old["rules"].is_object() {
        merge(&mut rules, &old["rules"]);
    }
    if patch["rules"].is_object() {
        merge(&mut rules, &patch["rules"]);
    }
    json!({"mode":"custom","rules":rules})
}

fn text_selection(current: &Value, patch: &Value) -> Result<Value, GatewayError> {
    let mut selection = current.clone();
    merge(&mut selection, patch);
    if patch.get("instanceId").is_some() || patch.get("model").is_some() {
        if patch.get("options").is_none()
            && let Some(obj) = selection.as_object_mut()
        {
            obj.remove("options");
        }
    } else if let Some(options) = patch.get("options").and_then(Value::as_array) {
        let obj = selection
            .as_object_mut()
            .ok_or_else(|| invalid("textGenerationModelSelection"))?;
        if options.is_empty() {
            obj.remove("options");
        } else {
            let mut merged = current["options"].as_array().cloned().unwrap_or_default();
            for option in options {
                if let Some(saved) = merged.iter_mut().find(|v| v["id"] == option["id"]) {
                    *saved = option.clone();
                } else {
                    merged.push(option.clone());
                }
            }
            obj.insert("options".into(), Value::Array(merged));
        }
    }
    Ok(selection)
}

fn host_settings(target: &mut Value, patch: &Value) -> Result<(), GatewayError> {
    for (kind, fields) in patch
        .as_object()
        .ok_or_else(|| invalid("sourceControlHosts"))?
    {
        if !target.is_object() {
            return Err(invalid("sourceControlHosts"));
        }
        let saved = &mut target[kind];
        if saved.is_null() {
            *saved = json!({});
        }
        if !saved.is_object() {
            return Err(invalid("sourceControlHosts"));
        }
        for (key, value) in fields
            .as_object()
            .ok_or_else(|| invalid("sourceControlHosts"))?
        {
            if key == "tokens" && value.as_object().is_some_and(|m| !m.is_empty()) {
                let mut merged = Map::new();
                for map in [&saved[key], value]
                    .into_iter()
                    .filter_map(Value::as_object)
                {
                    for (host, token) in map {
                        merged.insert(host.trim().to_lowercase(), token.clone());
                    }
                }
                saved[key] = Value::Object(merged);
            } else {
                saved[key] = value.clone();
            }
        }
    }
    Ok(())
}

pub(super) fn apply(
    current: &Value,
    patch: &Value,
    mutation: Option<&Value>,
) -> Result<Value, GatewayError> {
    let mut next = current.clone();
    for (key, value) in patch.as_object().ok_or_else(|| invalid("patch"))? {
        match key.as_str() {
            "providerInstanceMutation"
            | "migrateModelPreferences"
            | "favorites"
            | "providerModelPreferences"
            | "setModelFavorites"
            | "setModelsHidden"
            | "setProviderModelOrder"
            | "worktreeCleanup" => {}
            "usageLimitSources"
            | "textGenerators"
            | "secretProviders"
            | "usagePriceOverrides"
            | "usageModelAliases"
            | "projectMemoryEnabled"
            | "projectSettingsOverrides" => entries(&mut next[key], value, key)?,
            "sourceControlHosts" => host_settings(&mut next[key], value)?,
            "usageMonitoring" => {
                if !next[key].is_object() {
                    next[key] = json!({});
                }
                for (option, v) in value.as_object().ok_or_else(|| invalid(key))? {
                    if option == "dashboards" {
                        entries(&mut next[key][option], v, option)?;
                    } else if option == "api"
                        && let Some(flags) = v.as_object()
                        && let Some(existing) = next[key][option].as_object_mut()
                    {
                        for (provider, flag) in flags {
                            let entry = existing.entry(provider.as_str()).or_insert(Value::Null);
                            if entry.is_object() && flag.is_boolean() {
                                entry["enabled"] = flag.clone();
                            } else {
                                merge(entry, flag);
                            }
                        }
                    } else {
                        merge(&mut next[key][option], v);
                    }
                }
            }
            "backgroundActivity" => {
                merge(&mut next[key], value);
                if let Some(overrides) = value.get("overrides") {
                    next[key]["overrides"] = overrides.clone();
                }
            }
            "textGenerationModelSelection" => next[key] = text_selection(&current[key], value)?,
            "providerInstances" => {
                for (id, instance) in value.as_object().ok_or_else(|| invalid(key))? {
                    slug(&Value::from(id.as_str()))?;
                    validate_instance(instance, &current["providerInstances"][id])?;
                }
                next[key] = value.clone();
            }
            "worktreesDirectory" => {
                let next_dir = value.as_str().ok_or_else(|| invalid(key))?;
                let prev_dir = current["worktreesDirectory"].as_str().unwrap_or("");
                next[key] = Value::String(next_dir.to_owned());
                if next_dir != prev_dir {
                    let mut history: Vec<String> = current["previousWorktreesDirectories"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter(|dir| *dir != next_dir)
                        .map(str::to_owned)
                        .collect();
                    if !prev_dir.is_empty() && !history.iter().any(|dir| dir == prev_dir) {
                        history.push(prev_dir.to_owned());
                    }
                    next["previousWorktreesDirectories"] = json!(history);
                }
            }
            "defaultModelSelection"
            | "fallbackModelSelection"
            | "speechPostProcessingModelSelection"
            | "sourceControlWriterModelSelection"
            | "reviewGuideModelSelection" => next[key] = value.clone(),
            _ => merge(&mut next[key], value),
        }
    }
    if let Some(cleanup) = patch.get("worktreeCleanup") {
        next["worktreeCleanup"] = worktree_cleanup(&next, cleanup);
    }
    models(&mut next, patch)?;
    if let Some(mutation) = mutation.or_else(|| patch.get("providerInstanceMutation")) {
        mutate_instance(current, &mut next, mutation)?;
    }
    Ok(next)
}
