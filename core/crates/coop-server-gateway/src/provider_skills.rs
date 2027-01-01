//! Collect skills from provider caches, disabled records and local skill directories.
use crate::GatewayError;
use serde_json::{Value, json};
use std::{fs, io, path::Path};

mod usage;

#[path = "provider_skills_preview.rs"]
mod details;
#[path = "provider_skills_paths.rs"]
mod paths;
use details::preview;

pub(crate) struct Snapshot<'a> {
    home: &'a Path,
    settings: &'a Value,
    user: Option<std::path::PathBuf>,
    records: serde_json::Map<String, Value>,
}

impl<'a> Snapshot<'a> {
    pub(crate) fn new(home: &'a Path, settings: &'a Value) -> Self {
        Self {
            home,
            settings,
            user: paths::user_home(),
            records: paths::records(&paths::registry(home)).unwrap_or_default(),
        }
    }

    fn skills(&self, id: &str, cache: &Value, cwd: Option<&str>) -> Value {
        let Some(roots) =
            paths::instance_roots(self.home, self.settings, id, self.user.as_deref(), cwd)
        else {
            return json!([]);
        };
        let mut rows = collect(&roots, cache, cwd, &self.records);
        for row in &mut rows {
            if let Some(object) = row.as_object_mut() {
                object.retain(|key, value| match key.as_str() {
                    "name" | "path" | "scope" | "description" | "shortDescription"
                    | "displayName" => value
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.trim() == s),
                    "enabled" | "userInvocationOnly" | "userInvocable" => true,
                    _ => false,
                });
            }
        }
        Value::Array(rows)
    }

    pub(crate) fn hydrate(&self, entry: &mut Value, cache: &Value, request: &Value) {
        let Some(id) = entry["instanceId"].as_str().map(str::to_owned) else {
            return;
        };
        entry["skills"] = self.skills(&id, cache, None);
        let requested = request["instanceId"].as_str() == Some(&id);
        let cwd = request["cwd"]
            .as_str()
            .filter(|p| requested && paths::valid(Path::new(paths::normalize(p))));
        let demand = request["workspaceSnapshotsOnDemand"] == true;
        let Some(obj) = entry.as_object_mut() else {
            return;
        };
        let snapshots = obj.remove("workspaceSnapshots");
        let mut workspaces = snapshots
            .and_then(|s| match s {
                Value::Array(items) => Some(items),
                _ => None,
            })
            .unwrap_or_default();
        if demand {
            workspaces.retain(|s| {
                cwd.zip(s["cwd"].as_str())
                    .is_some_and(|(a, b)| paths::same(Path::new(a), Path::new(b)))
            });
        }
        if let Some(cwd) = cwd {
            let index = workspaces.iter().position(|s| {
                s["cwd"]
                    .as_str()
                    .is_some_and(|p| paths::same(Path::new(p), Path::new(cwd)))
            });
            let mut snapshot = index
                .map(|i| workspaces.remove(i))
                .unwrap_or_else(|| json!({}));
            snapshot["cwd"] = cwd.into();
            snapshot["checkedAt"] = entry["checkedAt"].clone();
            if !snapshot["slashCommands"].is_array() {
                snapshot["slashCommands"] = entry["slashCommands"].clone();
            }
            snapshot["skills"] = self.skills(&id, cache, Some(cwd));
            workspaces.push(snapshot);
        }
        if !workspaces.is_empty() {
            entry["workspaceSnapshots"] = Value::Array(workspaces);
        }
    }
}

pub(crate) fn detail(home: &Path, payload: &Value, bundle: bool) -> Result<Value, GatewayError> {
    preview(home, paths::user_home().as_deref(), payload, bundle)
}

pub fn list(home: &Path, payload: &Value) -> Result<Value, GatewayError> {
    catalog(home, paths::user_home().as_deref(), payload)
}

pub(crate) fn list_with_usage(
    home: &Path,
    payload: &Value,
    db: &coop_sqlite::SqliteKernel,
) -> Result<Value, GatewayError> {
    let mut catalog = list(home, payload)?;
    let Some(rows) = catalog["skills"]
        .as_array_mut()
        .filter(|rows| !rows.is_empty())
    else {
        return Ok(catalog);
    };
    let instance = payload["instanceId"].as_str().unwrap_or_default();
    let index = usage::Index::new(rows);
    db.read(|conn| index.merge(conn, instance, rows).map_err(Into::into))
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })?;
    Ok(catalog)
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
    let settings = paths::settings(home).map_err(internal)?;
    let roots = paths::instance_roots(home, &settings, id, user, cwd).ok_or_else(|| {
        GatewayError::Forbidden {
            reason: "Unknown provider instance or invalid profile".into(),
        }
    })?;
    let cache = crate::provider_hydration::skill_cache(home, id).unwrap_or_default();
    let records = paths::records(&paths::registry(home)).map_err(internal)?;
    Ok(json!({"skills": collect(&roots, &cache, cwd, &records)}))
}

fn internal(e: io::Error) -> GatewayError {
    GatewayError::Internal {
        reason: e.to_string(),
    }
}

fn collect(
    roots: &[coop_server_runtime::skill_roots::Collection],
    cache: &Value,
    cwd: Option<&str>,
    records: &serde_json::Map<String, Value>,
) -> Vec<Value> {
    let snapshots = cache
        .get("workspaceSnapshots")
        .or_else(|| cache.pointer("/provider/workspaceSnapshots"));
    let skills = snapshots
        .and_then(Value::as_array)
        .and_then(|items| {
            items.iter().find(|v| match (v["cwd"].as_str(), cwd) {
                (Some(a), Some(b)) => paths::same(Path::new(a), Path::new(b)),
                (a, b) => a == b,
            })
        })
        .and_then(|s| s["skills"].as_array())
        .or_else(|| cache["skills"].as_array())
        .or_else(|| cache["provider"]["skills"].as_array());
    let mut entries = std::collections::BTreeMap::new();
    for (file, r) in records {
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
        let mutable = paths::inspect(path, roots);
        let readonly = mutable.is_none();
        let state = mutable.or_else(|| paths::inspect_plugin(path, roots));
        let protected = paths::protected(skill);
        // A provider may advertise virtual system entries. They grant no access
        // to the supplied path, even if it points to an existing file.
        if state.is_none()
            && !(registered
                && protected
                && skill["scope"] != "plugin"
                && skill["scope"] != "builtin")
        {
            continue;
        }
        if !registered && (protected || !state.as_ref().is_some_and(|s| s.disabled && !s.active)) {
            continue;
        }
        if state.as_ref().is_some_and(|s| !s.active && !s.disabled) {
            continue;
        }
        let manageable =
            !readonly && !protected && state.as_ref().is_some_and(|s| s.active != s.disabled);
        let disabled = state.as_ref().is_some_and(|s| s.disabled);
        let enabled = !disabled && skill["enabled"] != false;
        let toggle = manageable && (enabled || disabled);
        let updated = state.as_ref().and_then(|s| paths::updated(&s.actual));
        let scope = if protected {
            skill["scope"].as_str()
        } else {
            None
        }
        .or_else(|| state.as_ref().map(|s| s.scope))
        .unwrap_or("user");
        let mut row = json!({
            "key":file,"path":file,"name":name,
            "scope":scope,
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
        for key in ["userInvocationOnly", "userInvocable"] {
            if let Some(flag) = skill[key].as_bool() {
                row[key] = flag.into();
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
    paths::append_discovered(&mut rows, roots);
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
    rows
}

#[cfg(test)]
#[path = "provider_skills_tests.rs"]
mod tests;

#[cfg(test)]
mod regression;
