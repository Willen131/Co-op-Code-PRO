//! Resolve provider options for inherited and explicit model selections.
//! Explicit errors leave the selection unchanged. Model metadata can only narrow driver support.
mod antigravity;
mod model_resolution;
#[cfg(test)]
mod model_tests;
pub(crate) mod public;
pub(crate) use coop_primitives::model_id::diagnostic_id;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use coop_server_runtime::provider_execution::{
    driver_option_schema, validate_driver_option, validate_driver_options,
};
use serde_json::{Value, json};

use crate::provider_hydration::build_providers_snapshot_for_home;
use crate::workspace_roots::resolve_driver_kind;

type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let metadata = path.symlink_metadata().ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

// Bound retained data across isolated shells. File I/O and hydration never run
// while holding the cache mutex or the shell mutation lock.
type SettingsEntry = (PathBuf, Stamp, Arc<Value>);
pub(crate) fn selection_settings(home: &Path) -> Arc<Value> {
    static CACHE: Mutex<VecDeque<SettingsEntry>> = Mutex::new(VecDeque::new());
    let path = home.join("userdata/settings.json");
    let modified = stamp(&path);
    if let Some((_, _, settings)) = CACHE
        .lock()
        .iter()
        .find(|(p, time, _)| p == &path && *time == modified)
    {
        return Arc::clone(settings);
    }
    let settings = Arc::new(crate::ws_rpc_settings::SettingsStore::open(home).snapshot());
    if stamp(&path) == modified {
        let mut cache = CACHE.lock();
        cache.retain(|(p, _, _)| p != &path);
        cache.truncate(3);
        cache.push_front((path, modified, Arc::clone(&settings)));
    }
    settings
}

#[derive(PartialEq, Eq)]
struct CatalogKey {
    home: PathBuf,
    instance: String,
    config: [u8; 32],
    files: [Stamp; 4],
}

pub(crate) fn instance_catalog(home: &Path, settings: &Value, instance: &str) -> Arc<Value> {
    static CACHE: Mutex<VecDeque<(CatalogKey, Arc<Value>)>> = Mutex::new(VecDeque::new());
    if instance.len() > 64
        || !instance
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        || !instance
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Arc::new(Value::Null);
    }
    let cfg = &settings["providerInstances"][instance];
    let driver = resolve_driver_kind(settings, instance);
    let config = &cfg["config"];
    // Same identity as provider_execution::programs::acp_models::cache_path.
    let identity = json!([driver, instance, config["homePath"], config["setupMode"]]);
    let acp = format!("{:x}.json", Sha256::digest(identity.to_string()));
    let files = || {
        [
            stamp(&home.join("userdata/settings.json")),
            stamp(&home.join("caches").join(format!("{instance}.json"))),
            stamp(
                &home
                    .join("userdata/provider-caches")
                    .join(format!("{instance}.json")),
            ),
            stamp(&home.join("acp-models").join(&acp)),
        ]
    };
    let key = CatalogKey {
        home: home.to_owned(),
        instance: instance.to_owned(),
        config: Sha256::digest(cfg.to_string()).into(),
        files: files(),
    };
    if let Some((_, value)) = CACHE.lock().iter().find(|(saved, _)| *saved == key) {
        return Arc::clone(value);
    }
    let mut row = build_providers_snapshot_for_home(home, settings)
        .into_iter()
        .find(|p| p["instanceId"] == instance)
        .unwrap_or_default();
    if let Some(fields) = row.as_object_mut() {
        fields.retain(|k, _| {
            matches!(
                k.as_str(),
                "instanceId" | "driver" | "models" | "supportsConversationRollback"
            )
        });
    }
    let row = Arc::new(row);
    if files() == key.files {
        let mut cache = CACHE.lock();
        cache.retain(|(k, _)| k.home != home || k.instance != instance);
        cache.truncate(15);
        cache.push_front((key, Arc::clone(&row)));
    }
    row
}

pub fn sanitize_selection(
    home: &Path,
    settings: &Value,
    selection: &mut Value,
    target_model: Option<&str>,
    explicit_options: bool,
    explicit_model: bool,
) -> Result<(), String> {
    let catalog = selection["instanceId"]
        .as_str()
        .map(|instance| instance_catalog(home, settings, instance));
    sanitize_selection_with_providers(
        settings,
        catalog
            .as_deref()
            .map(std::slice::from_ref)
            .unwrap_or_default(),
        selection,
        target_model,
        explicit_options,
        explicit_model,
    )
}

fn changed(selection: &Value, target: Option<&str>, explicit: bool) -> bool {
    !explicit && target.is_some_and(|model| selection["model"] != model.trim())
}

struct Descriptors<'a> {
    list: &'a [Value],
    unprobed: bool,
}

impl Descriptors<'_> {
    fn supports(&self, driver: &str, id: &str, value: &Value) -> bool {
        let mut matching = self.list.iter().filter(|d| d["id"] == id).peekable();
        // An unprobed ACP row can advertise a session-level agent before learning
        // its model-specific reasoning choices. The session handshake checks these.
        if self.unprobed
            && matching.peek().is_none()
            && matches!(
                driver,
                "antigravity" | "kiro" | "fx" | "grok" | "acpRegistry"
            )
            && matches!(id, "thought_level" | "effort" | "reasoningEffort")
        {
            return validate_driver_option(driver, id, value);
        }
        matching.any(|d| {
            if free_select(d) {
                return value.is_string()
                    && !prompt_only(d, value)
                    && validate_driver_option(driver, id, value);
            }
            candidates(d, driver).contains(value)
        })
    }

    fn allowed(&self, driver: &str) -> String {
        let valid = self
            .list
            .iter()
            .filter_map(|d| {
                let public = public_option_descriptor(driver, d)?;
                let key = diagnostic_id(public["id"].as_str()?);
                let choices = public["values"].as_array()?;
                if choices.is_empty() {
                    return Some(format!("{key} (string)"));
                }
                let values = choices
                    .iter()
                    .take(32)
                    .map(|v| v.as_str().map_or_else(|| v.to_string(), diagnostic_id))
                    .collect::<Vec<_>>();
                Some(format!("{key} ({})", values.join(", ")))
            })
            .take(16)
            .collect::<Vec<_>>();
        if valid.is_empty() {
            "none".to_owned()
        } else {
            valid.join(", ")
        }
    }
}

pub fn sanitize_selection_with_providers(
    settings: &Value,
    providers: &[Value],
    selection: &mut Value,
    target_model: Option<&str>,
    explicit_options: bool,
    explicit_model: bool,
) -> Result<(), String> {
    let instance = selection["instanceId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.contains(char::is_control))
        .ok_or("Missing or invalid provider instanceId.")?;
    let model = target_model
        .or_else(|| selection["model"].as_str())
        .filter(|s| !s.contains(char::is_control))
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
        .ok_or("Missing model in model selection.")?;
    let driver = resolve_driver_kind(settings, instance);
    let (canonical, tier) = model_resolution::resolve(
        settings,
        providers,
        instance,
        &driver,
        model,
        explicit_model,
    )?;
    let model = canonical.as_str();
    let descriptors = model_descriptors(settings, providers, instance, model);
    let mut options = match &selection["options"] {
        _ if changed(selection, target_model.map(|_| model), explicit_options) => Vec::new(),
        Value::Null => Vec::new(),
        Value::Object(map) => map
            .iter()
            .map(|(id, value)| json!({"id":id,"value":value}))
            .collect(),
        Value::Array(items) if explicit_options => items.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let id = item["id"].as_str()?;
                let value = item
                    .get("value")
                    .filter(|v| v.is_boolean() || v.is_string())?;
                Some(json!({"id":id,"value":value}))
            })
            .collect(),
        _ if explicit_options => {
            return Err("Invalid model options: expected an array or object.".into());
        }
        _ => Vec::new(),
    };
    if driver == "antigravity" {
        antigravity::normalize(&mut options, descriptors.as_ref(), tier, explicit_options)?;
    }
    if explicit_options {
        let mut ids = HashSet::new();
        for id in options.iter().filter_map(|opt| opt["id"].as_str()) {
            if !ids.insert(id) {
                return Err(format!("Duplicate option `{}`.", diagnostic_id(id)));
            }
        }
    }
    if driver == "claudeAgent" {
        migrate_ultracode(
            &mut options,
            descriptors.as_ref().map(|d| d.list).unwrap_or_default(),
        );
    }
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for (index, mut entry) in options.into_iter().enumerate() {
        if !explicit_options
            && let Some(raw) = entry["value"].as_str()
            && !raw.contains(char::is_control)
            && raw.len() <= 128
            && raw != raw.trim()
        {
            entry["value"] = json!(raw.trim());
        }
        let id = entry["id"].as_str().unwrap_or_default();
        let value = &entry["value"];
        if let Some(descriptors) = &descriptors
            && !descriptors.supports(&driver, id, value)
        {
            if explicit_options || (tier.is_some() && antigravity::reasoning(&entry)) {
                let driver_hint = if driver_option_schema(&driver, id).is_none() {
                    format!(
                        "unsupported {} option `{}` at index {index}. ",
                        diagnostic_id(&driver),
                        diagnostic_id(id)
                    )
                } else {
                    String::new()
                };
                return Err(format!(
                    "{driver_hint}Invalid option `{}` for {}/{}. Valid options: {}.",
                    diagnostic_id(id),
                    diagnostic_id(instance),
                    diagnostic_id(model),
                    descriptors.allowed(&driver)
                ));
            }
            continue;
        }
        if !explicit_options
            && (!validate_driver_option(&driver, id, value) || !seen.insert(id.to_owned()))
        {
            continue;
        }
        kept.push(entry);
    }
    let options = Value::Array(kept);
    validate_driver_options(&driver, &options).map_err(|error| match &descriptors {
        Some(d) => format!(
            "{error} Supported options for {}/{}: {}.",
            diagnostic_id(instance),
            diagnostic_id(model),
            d.allowed(&driver)
        ),
        None => error,
    })?;
    selection["model"] = json!(model);
    selection["options"] = options;
    Ok(())
}

fn free_select(descriptor: &Value) -> bool {
    descriptor["type"] == "select" && descriptor["options"].as_array().is_some_and(Vec::is_empty)
}

fn prompt_only(descriptor: &Value, value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    descriptor["promptInjectedValues"]
        .as_array()
        .is_some_and(|a| {
            a.iter()
                .any(|v| v.as_str().map(str::trim) == Some(text.trim()))
        })
}

fn candidates(descriptor: &Value, driver: &str) -> Vec<Value> {
    let id = descriptor["id"].as_str().unwrap_or_default();
    let mut choices = match descriptor["type"].as_str() {
        Some("boolean") => vec![json!(false), json!(true)],
        Some("select") if free_select(descriptor) => driver_option_schema(driver, id)
            .and_then(|schema| schema["enum"].as_array().cloned())
            .unwrap_or_default(),
        Some("select") | None => descriptor["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| {
                o.get("id")
                    .or_else(|| o.get("value"))
                    .or_else(|| o.is_string().then_some(o))
            })
            .filter(|v| descriptor["type"] != "select" || v.is_string())
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    choices.retain(|v| !prompt_only(descriptor, v) && validate_driver_option(driver, id, v));
    choices
}

pub(crate) fn public_option_descriptor(driver: &str, descriptor: &Value) -> Option<Value> {
    let id = descriptor["id"].as_str()?;
    let values = candidates(descriptor, driver);
    if values.is_empty() {
        if free_select(descriptor) && driver_option_schema(driver, id)?["type"] == "string" {
            return Some(json!({"id":id,"values":[]}));
        }
        return None;
    }
    let default = descriptor
        .get("default")
        .filter(|value| values.contains(value))
        .or_else(|| {
            descriptor["options"].as_array()?.iter().find_map(|choice| {
                let id = choice.get("id")?;
                (choice["isDefault"] == true && values.contains(id)).then_some(id)
            })
        })
        .or_else(|| {
            descriptor
                .get("currentValue")
                .filter(|value| values.contains(value))
        })
        .cloned();
    let mut item = json!({"id": id, "values": values});
    if let Some(def) = default {
        item["default"] = def;
    }
    Some(item)
}

fn model_descriptors<'a>(
    settings: &'a Value,
    providers: &'a [Value],
    instance: &str,
    model: &str,
) -> Option<Descriptors<'a>> {
    let catalog = providers
        .iter()
        .find(|p| p["instanceId"] == instance)
        .and_then(|p| p["models"].as_array())
        .into_iter()
        .flatten();
    let custom = settings["providerInstances"][instance]["config"]["customModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m["capabilities"]["optionDescriptors"]
                .as_array()
                .is_some_and(|options| !options.is_empty())
        });
    let mut models = custom.map(|m| (m, true)).chain(catalog.map(|m| (m, false)));
    let (entry, custom) =
        models.find(|(m, _)| m["slug"] == model || (m["slug"].is_null() && m["id"] == model))?;
    let list = entry["capabilities"]["optionDescriptors"].as_array()?;
    // Empty custom descriptors carry no extra restrictions. Driver validation
    // still applies, unlike a probed built-in model advertising no options.
    let unprobed = !custom && entry["isCustom"] != true && entry["capabilitiesProbed"] == false;
    if list.is_empty() && (unprobed || entry["isCustom"] == true) {
        return None;
    }
    Some(Descriptors { list, unprobed })
}

fn migrate_ultracode(options: &mut Vec<Value>, descriptors: &[Value]) {
    let legacy =
        |v: &Value| v["id"] == "effort" && v["value"].as_str().map(str::trim) == Some("ultracode");
    if !options.iter().any(legacy) {
        return;
    }
    let supports_toggle = descriptors
        .iter()
        .any(|d| d["id"] == "ultracode" && d["type"] == "boolean");
    // An old saved level is never a valid wire value. Let the model choose its
    // default when the catalog does not advertise the equivalent effort.
    let supports_effort = descriptors
        .iter()
        .any(|d| d["id"] == "effort" && candidates(d, "claudeAgent").iter().any(|v| v == "xhigh"));
    options.retain_mut(|option| {
        if !legacy(option) {
            return true;
        }
        option["value"] = json!("xhigh");
        supports_effort
    });
    if supports_toggle && !options.iter().any(|v| v["id"] == "ultracode") {
        options.push(json!({"id":"ultracode","value":true}));
    }
}
