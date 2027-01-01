//! Per-driver ServerProvider capability, runtime mode, setup & native-session derivation
//! Pure metadata projection; zero CLI spawns

use serde_json::{Map, Value, json};

fn cached<'a>(cache: Option<&'a Value>, field: &str) -> Option<&'a Value> {
    let pointer = format!("/provider/{field}");
    cache.and_then(|c| c.get(field).or_else(|| c.pointer(&pointer)))
}

fn version_at_least(version: Option<&str>, min: (u64, u64, u64)) -> bool {
    let Some(raw) = version else {
        return false;
    };
    let core = raw
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    let mut parts = core.split('.');
    let major = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    (major, minor, patch) >= min
}

pub(super) fn supports_text_generation(driver: &str, cache: Option<&Value>) -> bool {
    if let Some(explicit) = cached(cache, "supportsTextGeneration").and_then(Value::as_bool) {
        return explicit;
    }
    !matches!(driver, "fx" | "acpRegistry")
}

pub(super) fn supports_conversation_rollback(can_rollback: bool, cache: Option<&Value>) -> bool {
    can_rollback
        && cached(cache, "supportsConversationRollback").and_then(Value::as_bool) != Some(false)
}

pub(super) fn supported_runtime_modes(
    driver: &str,
    version: &Value,
    cache: Option<&Value>,
) -> Value {
    if let Some(arr) = cached(cache, "supportedRuntimeModes")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        return Value::Array(arr.clone());
    }
    match driver {
        "muse" | "kiro" => json!(["approval-required", "full-access"]),
        "grok" => json!(["approval-required", "auto", "full-access"]),
        "fx" => {
            if version_at_least(version.as_str(), (0, 0, 14)) {
                json!(["approval-required", "auto", "full-access"])
            } else {
                json!(["approval-required", "auto"])
            }
        }
        "pi" => json!(["approval-required", "auto-accept-edits", "full-access"]),
        _ => json!([
            "approval-required",
            "auto-accept-edits",
            "auto",
            "full-access"
        ]),
    }
}

pub(super) fn provider_setup(
    driver: &str,
    managed_codex: bool,
    config: &Value,
    cache: Option<&Value>,
) -> Value {
    let cached_setup = cached(cache, "setup").and_then(Value::as_object);
    // Only advertise actions dispatched by provider_rpc. A registry binary is
    // prepared separately, outside provider.install.*.
    let (auth, install, default_doc) = match driver {
        "codex" => (managed_codex, managed_codex, None),
        "antigravity" => (
            true,
            config["binaryPath"].is_null()
                || config["binaryPath"]
                    .as_str()
                    .is_some_and(|v| v.trim().is_empty()),
            Some("https://antigravity.google/docs"),
        ),
        "cursor" => (false, false, Some("https://docs.cursor.com")),
        "acpRegistry" => (true, false, Some("https://agentclientprotocol.com")),
        _ => (false, false, None),
    };
    let can_auth =
        auth && cached_setup.and_then(|s| s.get("canAuthenticate")) != Some(&Value::Bool(false));
    let can_install =
        install && cached_setup.and_then(|s| s.get("canInstall")) != Some(&Value::Bool(false));
    let mut obj = Map::new();
    obj.insert(String::from("canAuthenticate"), Value::Bool(can_auth));
    obj.insert(String::from("canInstall"), Value::Bool(can_install));
    if let Some(url) = cached_setup
        .and_then(|s| s.get("documentationUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or(default_doc)
    {
        obj.insert(
            String::from("documentationUrl"),
            Value::String(url.to_owned()),
        );
    }
    Value::Object(obj)
}

pub(super) fn native_sessions(driver: &str, can_resume: bool, cache: Option<&Value>) -> Value {
    if let Some(obj) = cached(cache, "nativeSessions").and_then(Value::as_object) {
        let mut merged = obj.clone();
        merged
            .entry(String::from("canList"))
            .or_insert(Value::Bool(driver == "acpRegistry"));
        merged
            .entry(String::from("canLoad"))
            .or_insert(Value::Bool(driver == "acpRegistry"));
        merged
            .entry(String::from("canResume"))
            .or_insert(Value::Bool(driver == "acpRegistry" || can_resume));
        if driver == "acpRegistry" {
            merged
                .entry(String::from("canDelete"))
                .or_insert(Value::Bool(true));
        }
        return Value::Object(merged);
    }
    if driver == "acpRegistry" {
        return json!({"canList": true, "canLoad": true, "canResume": true, "canDelete": true});
    }
    json!({"canList": false, "canLoad": false, "canResume": can_resume, "canDelete": false})
}

pub(super) fn configurable_providers(driver: &str, cache: Option<&Value>) -> Option<bool> {
    cached(cache, "configurableProviders")
        .and_then(Value::as_bool)
        .or_else(|| (driver == "acpRegistry").then_some(true))
}

pub(super) fn advertises_compact(driver: &str) -> bool {
    matches!(
        driver,
        "opencode" | "claudeAgent" | "codex" | "pi" | "muse" | "kiro" | "cursor"
    )
}

pub(super) fn copy_optional_cache_fields(obj: &mut Map<String, Value>, cache: Option<&Value>) {
    for key in [
        "accentColor",
        "iconUrl",
        "badgeLabel",
        "installedVersion",
        "availability",
        "unavailableReason",
        "modelsRetained",
        "updateRequiredModels",
        "workspaceSnapshots",
        "usageLimits",
        "versionAdvisory",
        "compatibilityAdvisory",
        "updateState",
        "installState",
        "catalogDigest",
    ] {
        if let Some(val) = cached(cache, key).filter(|v| !v.is_null()) {
            obj.insert(String::from(key), val.clone());
        }
    }
}
