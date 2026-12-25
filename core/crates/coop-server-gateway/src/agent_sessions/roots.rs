//! Resolve supported provider history directories for onboarding.
use super::*;

pub(super) fn expand(raw: &str, profile: &Path) -> PathBuf {
    let path = Path::new(raw.trim());
    match path.strip_prefix("~") {
        Ok(rest) => profile.join(rest),
        Err(_) => plain_disk_path(path).to_owned(),
    }
}

fn variable(instance: &Value, key: &str, env: &Environment<'_>) -> Option<String> {
    let entry = instance["environment"]
        .as_array()
        .and_then(|entries| entries.iter().rev().find(|e| e["name"] == key));
    let value = match entry {
        Some(e) => e["value"].as_str()?.to_owned(),
        None => env(key)?.into_string().ok()?,
    };
    (!value.trim().is_empty()).then_some(value)
}

fn gemini(id: &str, config: &Value) -> bool {
    id == "gemini-cli"
        || config["agentId"] == "gemini"
        || std::iter::once(&config["commandPath"])
            .chain(config["commandArgs"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .any(|v| {
                let path = v.replace('\\', "/").to_ascii_lowercase();
                matches!(
                    path.rsplit('/').next(),
                    Some("gemini" | "gemini.exe" | "gemini.cmd" | "gemini.bat")
                ) || path.ends_with("@google/gemini-cli")
                    || path.contains("@google/gemini-cli/")
            })
}

type InstanceRoots = (&'static str, Vec<(String, PathBuf)>);

pub(super) fn configured(
    data: &Path,
    profile: &Path,
    env: &Environment<'_>,
) -> Result<Vec<InstanceRoots>, GatewayError> {
    let settings_error = || GatewayError::ServiceUnavailable {
        reason: "Could not read agent session settings".into(),
    };
    let text =
        bounded_text(&data.join("settings.json"), 2 * 1024 * 1024).map_err(|_| settings_error())?;
    let mut settings: serde_json::Map<String, Value> =
        serde_json::from_str(text.as_deref().unwrap_or("{}")).map_err(|_| settings_error())?;
    let mut instances = match settings.remove("providerInstances") {
        None => serde_json::Map::new(),
        Some(Value::Object(map)) => map,
        _ => return Err(settings_error()),
    };
    for source in ["claudeAgent", "codex"] {
        instances
            .entry(source)
            .or_insert_with(|| json!({"driver":source}));
    }
    let mut sources = Vec::new();
    for source in ["claudeAgent", "codex", "pi", "gemini"] {
        let mut directories = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for (id, instance) in &instances {
            let config = &instance["config"];
            let driver = instance["driver"].as_str().ok_or_else(settings_error)?;
            if instance["enabled"] == false
                || config["enabled"] == false
                || (driver == "pi" && instance["enabled"] != true && config["enabled"] != true)
            {
                continue;
            }
            let var = |key| variable(instance, key, env).map(|value| expand(&value, profile));
            let home = || {
                config["homePath"]
                    .as_str()
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| expand(p, profile))
            };
            let root = match (source, driver) {
                ("claudeAgent", "claudeAgent") => home()
                    .or_else(|| var("CLAUDE_CONFIG_DIR"))
                    .unwrap_or_else(|| profile.join(".claude"))
                    .join("projects"),
                ("codex", "codex") => home()
                    .or_else(|| var("CODEX_HOME"))
                    .unwrap_or_else(|| profile.join(".codex"))
                    .join("sessions"),
                ("pi", "pi") => var("PI_CODING_AGENT_SESSION_DIR").unwrap_or_else(|| {
                    var("PI_CODING_AGENT_DIR")
                        .unwrap_or_else(|| profile.join(".pi/agent"))
                        .join("sessions")
                }),
                ("gemini", "acpRegistry") if gemini(id, config) => profile.join(".gemini/tmp"),
                _ => continue,
            };
            if !local(&root) || directories.len() >= 32 {
                return Err(settings_error());
            }
            if seen.insert(path_key(&root)) {
                directories.push((id.to_owned(), root))
            }
        }
        if !directories.is_empty() {
            sources.push((source, directories))
        }
    }
    Ok(sources)
}
