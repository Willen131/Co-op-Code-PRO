//! Resolve skill operations, ownership and reversible changes for the desktop IPC bridge.
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::Path,
};

#[path = "../../../crates/coop-server-gateway/src/provider_skills_paths.rs"]
mod paths;
#[path = "local_skills_shell.rs"]
mod shell;

const CHANGED: &str = "The skill file changed. Refresh and try again.";
static MANAGER: Mutex<()> = Mutex::new(());

fn save(path: &Path, entries: &serde_json::Map<String, Value>) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Invalid registry path"))?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!("coop-managed-skills.{}.tmp", rand::random::<u64>()));
    let mut output = fs::File::create_new(&temp)?;
    let result = (|| {
        output.write_all(&serde_json::to_vec(entries)?)?;
        output.sync_all()?;
        drop(output);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn bundled(dir: &Path, prefix: &str, depth: u8, files: &mut Vec<String>) {
    if depth > 8 || files.len() >= 500 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if files.len() >= 500 {
            break;
        }
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case("node_modules") {
            continue;
        }
        let Ok(m) = fs::symlink_metadata(e.path()) else {
            continue;
        };
        if paths::link(&m) {
            continue;
        }
        let rel = format!("{prefix}{name}");
        if m.is_dir() {
            bundled(&e.path(), &format!("{rel}/"), depth + 1, files);
        } else if m.is_file()
            && !(depth == 0
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    "skill.md" | "skill.md.coop-disabled"
                ))
        {
            files.push(rel);
        }
    }
}

fn description<'a>(skill: &'a Value, fallback: &'a str) -> &'a str {
    ["shortDescription", "description"]
        .iter()
        .find_map(|k| skill[*k].as_str().filter(|s| !s.is_empty()))
        .unwrap_or(fallback)
}

fn describe(payload: &Value, skill: &Value, state: &paths::State) -> Value {
    let Ok(raw) = fs::read_to_string(&state.actual) else {
        return Value::Null;
    };
    let Some(dir) = state.actual.parent() else {
        return Value::Null;
    };
    let (body, _, desc) = paths::markdown(&raw);
    let mut files = Vec::new();
    bundled(dir, "", 0, &mut files);
    files.sort();
    files.truncate(50);
    let mut result = json!({
        "name":skill["name"], "description":description(skill,desc),
        "enabled":!state.disabled && skill["enabled"]!=false, "rawContent":raw,
        "bodyMarkdown":body,"skillDirPath":dir,"bundledFiles":files,
    });
    if let Some(ms) = paths::updated(&state.actual) {
        result["updatedAtMs"] = ms.into();
    }
    if let Some(id) = payload["provider"].as_str().filter(|s| !s.is_empty()) {
        result["agentId"] = id.into();
    }
    if let Some(scope) = skill["scope"].as_str().filter(|s| !s.is_empty()) {
        result["scopeLabel"] = scope.into();
    }
    result
}

fn list(
    payload: &Value,
    roots: &[std::path::PathBuf],
    user: Option<&Path>,
    records: &serde_json::Map<String, Value>,
) -> Value {
    let mut rows = Vec::new();
    let mut indexes = HashMap::new();
    let skills = payload["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .take(1500)
        .map(|s| (s["path"].as_str().unwrap_or_default(), s, false));
    for (file, s, registered) in skills.chain(
        records
            .iter()
            .map(|(file, r)| (file.as_str(), &r["skill"], true)),
    ) {
        let file = paths::logical_path(file);
        let Some(name) = s["name"].as_str() else {
            continue;
        };
        let state = if paths::protected(s) {
            None
        } else {
            paths::inspect(Path::new(file), roots)
        };
        if registered && !state.as_ref().is_some_and(|v| v.disabled && !v.active) {
            continue;
        }
        if state.as_ref().is_some_and(|v| !v.active && !v.disabled) {
            continue;
        }
        let manageable = state.as_ref().is_some_and(|v| v.active != v.disabled);
        let disabled = state.as_ref().is_some_and(|v| v.disabled);
        let enabled = !disabled && s["enabled"] != false;
        let mut row = json!({
            "name":name,"path":file,"description":description(s,""),"enabled":enabled,
            "scope":s["scope"].as_str().unwrap_or_default(),"manageable":manageable,
            "canToggle":manageable && (enabled || disabled),
        });
        if let Some(ms) = state.and_then(|v| paths::updated(&v.actual)) {
            row["updatedAtMs"] = ms.into();
        }
        let key = if file.is_empty() {
            name.to_owned()
        } else {
            paths::path_key(file)
        };
        if let Some(&i) = indexes.get(&key) {
            if registered {
                continue;
            }
            rows[i] = row;
        } else {
            indexes.insert(key, rows.len());
            rows.push(row);
        }
    }
    paths::append_discovered(&mut rows, roots, user);
    Value::Array(rows)
}

pub fn manage(home: &Path, environment_id: &str, payload: &Value) -> Result<Value, String> {
    if environment_id.is_empty() || payload["environmentId"].as_str() != Some(environment_id) {
        return Ok(Value::Null);
    }
    let _guard = MANAGER.lock();
    run(
        home,
        paths::user_home().as_deref(),
        payload,
        shell::confirm,
        shell::trash,
    )
}

fn run(
    home: &Path,
    user: Option<&Path>,
    payload: &Value,
    confirm: impl FnOnce(&Path) -> Result<bool, String>,
    trash: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Value, String> {
    let action = payload["action"].as_str().ok_or("Missing skill action")?;
    let cwd = payload["cwd"].as_str().ok_or("Missing skill cwd")?;
    let roots = paths::roots(user, Some(cwd));
    let registry = paths::registry(home);
    if action == "list" {
        let entries = paths::records(&registry).map_err(|e| e.to_string())?;
        return Ok(list(payload, &roots, user, &entries));
    }
    let skill = &payload["skill"];
    let file = skill["path"].as_str().unwrap_or_default();
    let path = Path::new(file);
    let state = paths::inspect(path, &roots)
        .filter(|s| s.active || s.disabled)
        .filter(|_| skill["name"].is_string());
    match action {
        "detail" => {
            return Ok(state
                .as_ref()
                .map_or(Value::Null, |s| describe(payload, skill, s)));
        }
        "reveal" => return Ok(Value::Bool(state.is_some_and(|s| shell::reveal(&s.actual)))),
        "enable" | "disable" | "trash" => {}
        _ => return Err("Invalid skill action".into()),
    }
    let state = state
        .filter(|s| s.active != s.disabled && !paths::protected(skill))
        .ok_or(CHANGED)?;
    let mut entries = paths::records(&registry).map_err(|e| e.to_string())?;
    let key = paths::path_key(file);
    entries.retain(|existing, _| paths::path_key(paths::logical_path(existing)) != key);
    if action == "trash" {
        if !confirm(&state.from)? {
            return Ok(false.into());
        }
        if paths::inspect(path, &roots).as_ref() != Some(&state) {
            return Err(CHANGED.into());
        }
        trash(&state.from)?;
        if !matches!(fs::symlink_metadata(&state.from), Err(e) if e.kind()==io::ErrorKind::NotFound)
        {
            return Err("Skill was not moved to the recycle bin".into());
        }
        save(&registry, &entries)
            .map_err(|e| format!("Skill moved to trash but registry update failed: {e}"))?;
    } else {
        if (action == "disable") != state.active {
            return Err(CHANGED.into());
        }
        if state.active {
            entries.insert(
                file.to_owned(),
                json!({"provider":payload["provider"],"skill":skill}),
            );
        }
        if paths::inspect(path, &roots).as_ref() != Some(&state) {
            return Err(CHANGED.into());
        }
        fs::rename(&state.from, &state.to).map_err(|e| e.to_string())?;
        if let Err(e) = save(&registry, &entries) {
            fs::rename(&state.to, &state.from).map_err(|rollback| {
                format!("Registry update failed: {e}. Rollback failed: {rollback}")
            })?;
            return Err(e.to_string());
        }
    }
    Ok(true.into())
}

#[cfg(test)]
#[path = "local_skills_tests.rs"]
mod tests;
