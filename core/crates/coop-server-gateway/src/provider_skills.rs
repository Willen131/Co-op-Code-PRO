//! Collect skills from provider caches, disabled records and local skill directories.
use crate::GatewayError;
use serde_json::{Value, json};
use std::{fs, io, path::Path};

#[path = "provider_skills_preview.rs"]
mod details;
#[path = "provider_skills_paths.rs"]
mod paths;
use details::preview;

pub(crate) fn detail(home: &Path, payload: &Value, bundle: bool) -> Result<Value, GatewayError> {
    preview(home, paths::user_home().as_deref(), payload, bundle)
}

fn read_optional(path: &Path) -> Result<Value, GatewayError> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| GatewayError::Internal {
            reason: format!("Invalid provider data: {e}"),
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(GatewayError::Internal {
            reason: e.to_string(),
        }),
    }
}

pub fn list(home: &Path, payload: &Value) -> Result<Value, GatewayError> {
    catalog(home, paths::user_home().as_deref(), payload)
}

fn catalog(home: &Path, user: Option<&Path>, payload: &Value) -> Result<Value, GatewayError> {
    let id = payload["instanceId"]
        .as_str()
        .filter(|s| {
            s.len() <= 64
                && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        .ok_or_else(|| GatewayError::BadRequest {
            reason: "Invalid instanceId".into(),
        })?;
    let cwd = match payload.get("cwd") {
        Some(Value::String(s)) if !s.is_empty() && s.trim() == s => Some(s.as_str()),
        None => None,
        _ => {
            return Err(GatewayError::BadRequest {
                reason: "Invalid cwd".into(),
            });
        }
    };
    if !coop_server_runtime::built_in_provider_drivers()
        .iter()
        .any(|p| p.metadata().driver_kind == id)
        && !read_optional(&home.join("userdata/settings.json"))?["providerInstances"][id]
            .is_object()
    {
        return Err(GatewayError::Forbidden {
            reason: "Unknown provider instance".into(),
        });
    }
    // Only the requested catalog is needed. Hydrating all providers also probes authentication.
    let cache = read_optional(&home.join("caches").join(format!("{id}.json")))?;
    let snapshots = cache
        .get("workspaceSnapshots")
        .or_else(|| cache.pointer("/provider/workspaceSnapshots"));
    let skills = snapshots
        .and_then(Value::as_array)
        .and_then(|items| items.iter().find(|v| v["cwd"].as_str() == cwd))
        .and_then(|s| s["skills"].as_array())
        .or_else(|| cache["skills"].as_array())
        .or_else(|| cache["provider"]["skills"].as_array());
    let roots = paths::roots(user, cwd);
    let records = paths::records(&paths::registry(home)).map_err(|e| GatewayError::Internal {
        reason: e.to_string(),
    })?;
    let mut entries = std::collections::BTreeMap::new();
    for (file, r) in &records {
        let file = paths::logical_path(file);
        entries.insert(paths::path_key(file), (file, &r["skill"], false));
    }
    for s in skills.into_iter().flatten() {
        if let Some(file) = s["path"].as_str() {
            let file = paths::logical_path(file);
            entries.insert(paths::path_key(file), (file, s, true));
        }
    }
    let mut rows = Vec::new();
    for (file, skill, registered) in entries.into_values() {
        let Some(name) = skill["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if file.is_empty() || file.trim() != file {
            continue;
        }
        let path = Path::new(file);
        let state = paths::inspect(path, &roots);
        let protected = paths::protected(skill);
        if !registered && (protected || !state.as_ref().is_some_and(|s| s.disabled && !s.active)) {
            continue;
        }
        if state.as_ref().is_some_and(|s| !s.active && !s.disabled) {
            continue;
        }
        let manageable = !protected && state.as_ref().is_some_and(|s| s.active != s.disabled);
        let disabled = state.as_ref().is_some_and(|s| s.disabled);
        let enabled = !disabled && skill["enabled"] != false;
        let toggle = manageable && (enabled || disabled);
        let actual = state.as_ref().map_or(path, |s| s.actual.as_path());
        let updated = if paths::valid(actual) {
            paths::updated(actual)
        } else {
            None
        };
        let mut row = json!({
            "key":file,"path":file,"name":name,
            "scope":skill["scope"].as_str().map(str::trim).filter(|s|!s.is_empty()).unwrap_or("user"),
            "enabled":enabled,"manageable":manageable,"canToggle":toggle,"canTrash":manageable,
            "canReveal":state.is_some(),"updatedAtMs":updated,
        });
        for key in ["displayName", "description", "shortDescription"] {
            if let Some(text) = skill[key].as_str() {
                if key == "displayName" && (text.is_empty() || text.trim() != text) {
                    continue;
                }
                row[key] = text.into();
            }
        }
        if !toggle {
            row["disabledReason"] = if manageable {
                "disabled_by_provider"
            } else {
                "read_only"
            }
            .into();
        }
        rows.push(row);
    }
    let cached = rows.len();
    paths::append_discovered(&mut rows, &roots, user);
    for row in &mut rows[cached..] {
        row["key"] = row["path"].clone();
        row["canTrash"] = row["manageable"].clone();
        row["canReveal"] = true.into();
        if row["manageable"] == false {
            row["disabledReason"] = "read_only".into();
        }
    }
    rows.sort_by_cached_key(|v| {
        (
            v["name"].as_str().unwrap_or_default().to_lowercase(),
            v["path"].as_str().unwrap_or_default().to_owned(),
        )
    });
    Ok(json!({"skills":rows}))
}

#[cfg(test)]
#[path = "provider_skills_tests.rs"]
mod tests;
