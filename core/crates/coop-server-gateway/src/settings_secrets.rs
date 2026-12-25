//! @layer L3
//! @purpose Legacy `settingsSecrets.ts` slot formulas, client-view redaction, write protection & crash-safe atomic JSON writes
//! @invariants Zero unwrap/expect/todo; never overwrites existing `.bin` secrets on redacted roundtrip; never deletes original file on write error
//! @public-surface SECRET_REDACTED, provider_env_slot, provider_config_slot, provider_auth_slot, text_generator_slot, usage_monitor_slot, redact_settings_for_client, extract_and_persist_secrets, persist_json_atomic_safe

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use coop_server_runtime::ServerSecretStore;
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

use crate::GatewayError;
use crate::auth::random_hex;

pub const SECRET_REDACTED: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

const PROVIDER_CONFIG_SECRET_FIELDS: &[(&str, &[&str])] = &[
    ("antigravity", &["apiKey", "geminiApiKey", "googleApiKey"]),
    ("opencode", &["serverPassword"]),
    ("codex", &["apiKey"]),
    ("claudeAgent", &["apiKey"]),
    ("cursor", &["apiKey"]),
    ("grok", &["apiKey"]),
    ("kiro", &["apiKey"]),
    ("pi", &["apiKey"]),
    ("muse", &["apiKey"]),
    ("acpRegistry", &["apiKey"]),
];
const TEXT_GENERATOR_SECRET_FIELDS: &[&str] = &["apiKey"];
const USAGE_LIMIT_SECRET_FIELDS: &[&str] = &["managementKey", "apiKey"];
const VOICE_SECRET_FIELDS: &[&str] = &["openai", "xai", "openrouter"];

fn b64url(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(value.as_bytes())
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn provider_env_slot(instance_id: &str, var_name: &str) -> String {
    format!("provider-env-{}-{}", b64url(instance_id), b64url(var_name))
}

pub fn provider_config_slot(
    instance_id: &str,
    driver: &str,
    field: &str,
    server_host: Option<&str>,
) -> String {
    let base = format!(
        "provider-config-{}-{}-{}",
        b64url(instance_id),
        b64url(driver),
        b64url(field)
    );
    match server_host {
        Some(host) if !host.is_empty() => format!("{base}-{}", b64url(host)),
        _ => base,
    }
}

pub fn provider_auth_slot(namespace: &str, binding_id: &str) -> String {
    let payload = format!("{}:{}{}", namespace.len(), namespace, binding_id);
    format!("provider-auth-{}", sha256_hex(&payload))
}

pub fn text_generator_slot(id: &str, field: &str, server_host: Option<&str>) -> String {
    let base = format!("text-generator-{}-{}", b64url(id), b64url(field));
    match server_host {
        Some(host) if !host.is_empty() => format!("{base}-{}", b64url(host)),
        _ => base,
    }
}

pub fn usage_monitor_slot(provider: &str) -> String {
    format!("usage-monitor-{provider}")
}

pub fn usage_limit_source_slot(id: &str, field: &str, server_host: Option<&str>) -> String {
    if field == "managementKey" && server_host.is_none() {
        return format!("usage-limit-source-{}", b64url(id));
    }
    let base = format!("usage-limit-source-{}-{}", b64url(id), b64url(field));
    match server_host {
        Some(host) if !host.is_empty() => format!("{base}-{}", b64url(host)),
        _ => base,
    }
}

pub fn voice_cloud_slot(provider: &str) -> String {
    format!("voice-cloud-{provider}")
}

pub fn secret_slot_exists(secrets_dir: &Path, slot_name: &str) -> bool {
    let path = secrets_dir.join(format!("{slot_name}.bin"));
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

pub(crate) fn is_secret_reference(value: &Value) -> bool {
    value.as_object().is_some_and(|obj| {
        obj.len() == 2
            && obj.get("provider").and_then(Value::as_str).is_some()
            && obj.get("reference").and_then(Value::as_str).is_some()
    })
}

fn secret_fields_for_driver(driver: &str) -> &'static [&'static str] {
    PROVIDER_CONFIG_SECRET_FIELDS
        .iter()
        .find(|(d, _)| *d == driver)
        .map_or(&[], |(_, fields)| *fields)
}

fn visit_fields(
    object: &mut Value,
    fields: &[&str],
    slot: impl Fn(&str, Option<&str>) -> String,
    visit: &mut impl FnMut(String, &mut Value),
) {
    for &field in fields {
        let Some(value) = object.get_mut(field) else {
            continue;
        };
        if !is_secret_reference(value)
            && let Some(map) = value.as_object_mut()
        {
            for (host, mut entry) in std::mem::take(map) {
                let host = host.trim().to_lowercase();
                visit(slot(field, Some(&host)), &mut entry);
                map.insert(host, entry);
            }
        } else {
            visit(slot(field, None), value);
        }
    }
}

fn visit_secrets(settings: &mut Value, mut visit: impl FnMut(String, &mut Value)) {
    if let Some(instances) = settings
        .get_mut("providerInstances")
        .and_then(Value::as_object_mut)
    {
        for (id, instance) in instances {
            let driver = instance["driver"].as_str().unwrap_or(id).to_owned();
            if let Some(config) = instance.get_mut("config") {
                visit_fields(
                    config,
                    secret_fields_for_driver(&driver),
                    |field, host| provider_config_slot(id, &driver, field, host),
                    &mut visit,
                );
            }
            if let Some(environment) = instance
                .get_mut("environment")
                .and_then(Value::as_array_mut)
            {
                for var in environment.iter_mut().filter_map(Value::as_object_mut) {
                    let name = var.get("name").and_then(Value::as_str).unwrap_or_default();
                    let slot = provider_env_slot(id, name);
                    let is_redacted = var.remove("valueRedacted") == Some(Value::Bool(true));
                    let reference = var
                        .get("secret")
                        .or_else(|| var.get("value"))
                        .filter(|v| is_secret_reference(v))
                        .cloned();
                    if reference.is_none()
                        && !is_redacted
                        && var.get("sensitive") != Some(&Value::Bool(true))
                    {
                        continue;
                    }
                    let mut value = reference.unwrap_or_else(|| {
                        if is_redacted {
                            Value::from(SECRET_REDACTED)
                        } else {
                            var.remove("value").unwrap_or_else(|| Value::from(""))
                        }
                    });
                    visit(slot, &mut value);
                    var.remove("secret");
                    if is_secret_reference(&value) {
                        var.insert("secret".into(), value);
                        var.insert("sensitive".into(), Value::Bool(true));
                        value = Value::from("");
                    } else if value == SECRET_REDACTED {
                        var.insert("valueRedacted".into(), Value::Bool(true));
                        value = Value::from("");
                    }
                    var.insert("value".into(), value);
                }
            }
        }
    }
    if let Some(hosts) = settings
        .get_mut("sourceControlHosts")
        .and_then(Value::as_object_mut)
    {
        for (kind, config) in hosts {
            visit_fields(
                config,
                &["tokens", "signIns", "token", "accessToken", "apiToken"],
                |field, host| {
                    let base = format!("source-control-{}-{}", b64url(kind), b64url(field));
                    match host {
                        Some(host) => format!("{base}-{}", b64url(host)),
                        None => base,
                    }
                },
                &mut visit,
            );
        }
    }
    for (key, prefix, field) in [
        ("easDeviceHosts", "device-host", "accessToken"),
        ("simlockDeviceHosts", "simlock-device-host", "agentToken"),
    ] {
        if let Some(hosts) = settings.get_mut(key).and_then(Value::as_array_mut) {
            for host in hosts {
                let id = b64url(host["id"].as_str().unwrap_or_default());
                if let Some(value) = host.get_mut(field) {
                    visit(format!("{prefix}-{id}-{}", b64url(field)), value);
                }
            }
        }
    }
    if let Some(gens) = settings
        .get_mut("textGenerators")
        .and_then(Value::as_object_mut)
    {
        for (id, config) in gens {
            visit_fields(
                config,
                TEXT_GENERATOR_SECRET_FIELDS,
                |f, h| text_generator_slot(id, f, h),
                &mut visit,
            );
        }
    }
    if let Some(sources) = settings
        .get_mut("usageLimitSources")
        .and_then(Value::as_object_mut)
    {
        for (id, config) in sources {
            visit_fields(
                config,
                USAGE_LIMIT_SECRET_FIELDS,
                |f, h| usage_limit_source_slot(id, f, h),
                &mut visit,
            );
        }
    }
    if let Some(api) = settings
        .pointer_mut("/usageMonitoring/api")
        .and_then(Value::as_object_mut)
    {
        for (provider, config) in api {
            if let Some(value) = config.get_mut("apiKey") {
                visit(usage_monitor_slot(provider), value);
            }
        }
    }
    if let Some(voice) = settings.get_mut("cloudSpeechCredentials") {
        visit_fields(
            voice,
            VOICE_SECRET_FIELDS,
            |field, _| voice_cloud_slot(field),
            &mut visit,
        );
    }
}

pub fn redact_settings_for_client(settings: &Value, secrets_dir: &Path) -> Value {
    let mut cloned = settings.clone();
    visit_secrets(&mut cloned, |slot, value| {
        if !is_secret_reference(value) && (value != "" || secret_slot_exists(secrets_dir, &slot)) {
            *value = Value::from(SECRET_REDACTED);
        }
    });
    if let Some(providers) = cloned
        .get_mut("secretProviders")
        .and_then(Value::as_object_mut)
    {
        for provider in providers.values_mut() {
            if provider["kind"] != "one_password"
                && let Some(obj) = provider.as_object_mut()
            {
                obj.remove("config");
            }
        }
    }
    cloned
}

fn clear_redirected_tokens(current: &Value, next: &mut Value) {
    let Some(saved) = current["simlockDeviceHosts"].as_array() else {
        return;
    };
    let Some(hosts) = next
        .get_mut("simlockDeviceHosts")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    let origin = |host: &Value| {
        host["gatewayUrl"].as_str().map(|s| {
            reqwest::Url::parse(s)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_else(|_| s.to_owned())
        })
    };
    for host in hosts {
        if let Some(old) = saved.iter().find(|v| v["id"] == host["id"])
            && origin(old) != origin(host)
            && (host["agentToken"] == SECRET_REDACTED
                || (is_secret_reference(&host["agentToken"])
                    && host["agentToken"] == old["agentToken"]))
        {
            host["agentToken"] = Value::from("");
        }
    }
}

pub fn extract_and_persist_secrets(
    incoming: &Value,
    secrets_dir: &Path,
) -> Result<Value, GatewayError> {
    let mut next = incoming.clone();
    commit_secrets(&Value::Null, &mut next, secrets_dir, |_| Ok(()))?;
    Ok(next)
}

pub(crate) fn persist_settings(
    current: &Value,
    next: &mut Value,
    secrets_dir: &Path,
    path: &Path,
) -> Result<(), GatewayError> {
    commit_secrets(current, next, secrets_dir, |value| {
        persist_json_atomic_safe(path, value)
    })
}

fn commit_secrets(
    current: &Value,
    next: &mut Value,
    secrets_dir: &Path,
    save: impl FnOnce(&Value) -> Result<(), GatewayError>,
) -> Result<(), GatewayError> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut previous = BTreeMap::new();
    visit_secrets(&mut current.clone(), |slot, value| {
        previous.insert(slot, value.take());
    });
    let removed: BTreeSet<_> = current["secretProviders"]
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .filter(|id| next["secretProviders"].get(*id).is_none())
        .map(String::as_str)
        .collect();
    let removed_ref = |value: &Value| {
        is_secret_reference(value)
            && value["provider"]
                .as_str()
                .is_some_and(|id| removed.contains(id))
    };
    if !removed.is_empty()
        && let Some(instances) = next
            .get_mut("providerInstances")
            .and_then(Value::as_object_mut)
    {
        for instance in instances.values_mut() {
            if let Some(vars) = instance
                .get_mut("environment")
                .and_then(Value::as_array_mut)
            {
                vars.retain(|var| !removed_ref(&var["secret"]) && !removed_ref(&var["value"]));
            }
        }
    }
    clear_redirected_tokens(current, next);
    let mut changes = BTreeMap::new();
    let mut kept = BTreeSet::new();
    let mut invalid = false;
    visit_secrets(next, |slot, value| {
        if *value == SECRET_REDACTED {
            match previous.get(&slot) {
                Some(old)
                    if is_secret_reference(old)
                        || old
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s != SECRET_REDACTED) =>
                {
                    *value = old.clone()
                }
                _ => {
                    kept.insert(slot);
                    return;
                }
            }
        }
        if removed_ref(value) {
            *value = Value::from("");
        }
        if is_secret_reference(value) {
            return;
        }
        match value.as_str() {
            Some("") => {
                changes.entry(slot).or_insert(None);
            }
            Some(s) => {
                changes.insert(slot, Some(s.to_owned()));
                *value = Value::from(SECRET_REDACTED);
            }
            None => invalid = true,
        }
    });
    if invalid {
        return Err(GatewayError::BadRequest {
            reason: "invalid secret value".into(),
        });
    }
    for (slot, old) in previous {
        if !is_secret_reference(&old) && old != "" {
            changes.entry(slot).or_insert(None);
        }
    }
    changes.retain(|slot, v| v.is_some() || !kept.contains(slot));
    let error = |err: coop_server_runtime::RuntimeError| GatewayError::Internal {
        reason: format!("persist settings secrets: {err}"),
    };
    let store = ServerSecretStore::new(secrets_dir).map_err(error)?;
    let write = |slot: &str, bytes: Option<&[u8]>| match bytes {
        Some(data) => store.set(slot, data),
        None => store.delete(slot).map(|_| ()),
    };
    let mut undo = Vec::new();
    let result = (|| {
        for (slot, change) in &changes {
            let before = store.get(slot).map_err(error)?;
            let bytes = change.as_ref().map(String::as_bytes);
            if before.as_ref().map(|s| s.expose_secret()) == bytes {
                continue;
            }
            undo.push((slot, before));
            write(slot, bytes).map_err(error)?;
        }
        save(next)
    })();
    if result.is_err() {
        let mut failed = false;
        for (slot, before) in undo.into_iter().rev() {
            failed |= write(slot, before.as_ref().map(|s| s.expose_secret())).is_err();
        }
        if failed {
            return Err(GatewayError::Internal {
                reason: "failed to restore settings secrets".into(),
            });
        }
    }
    result
}

/// Atomic temp-file + sync + replace write that NEVER deletes the original file on error.
pub fn persist_json_atomic_safe(path: &Path, value: &Value) -> Result<(), GatewayError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| GatewayError::Internal {
            reason: format!("create settings directory: {err}"),
        })?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|err| GatewayError::Internal {
        reason: format!("serialize json: {err}"),
    })?;
    let suffix = random_hex(8);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data.json");
    let tmp = path.with_file_name(format!(".{file_name}.{suffix}.tmp"));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(GatewayError::Internal {
            reason: format!("write temp json file: {err}"),
        });
    }
    if fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    // Windows rename-over-existing fallback: move original to backup, commit tmp, restore on error.
    let backup = path.with_file_name(format!(".{file_name}.{suffix}.bak"));
    if path.is_file() {
        if let Err(err) = fs::rename(path, &backup) {
            let _ = fs::remove_file(&tmp);
            return Err(GatewayError::Internal {
                reason: format!("stage original json backup: {err}"),
            });
        }
        match fs::rename(&tmp, path) {
            Ok(()) => {
                let _ = fs::remove_file(&backup);
                Ok(())
            }
            Err(err) => {
                let _ = fs::rename(&backup, path);
                let _ = fs::remove_file(&tmp);
                Err(GatewayError::Internal {
                    reason: format!("commit json file: {err}"),
                })
            }
        }
    } else {
        let _ = fs::remove_file(&tmp);
        Err(GatewayError::Internal {
            reason: String::from("failed to rename temp json file into place"),
        })
    }
}
