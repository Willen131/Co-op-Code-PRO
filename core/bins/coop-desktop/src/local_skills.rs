//! Resolve skill operations, ownership and reversible changes for the desktop IPC bridge.
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    path::Path,
};

#[path = "../../../crates/coop-server-gateway/src/provider_skills_paths.rs"]
mod paths;
#[path = "local_skills_shell.rs"]
mod shell;

const CHANGED: &str = "The skill file changed. Refresh and try again.";
const MAX_PREVIEW_BYTES: u64 = 256 * 1024;
const MAX_BUNDLE_ENTRIES: usize = 500;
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

fn read_preview(state: &paths::State) -> Option<String> {
    let path = state.real_dir.join(state.actual.file_name()?);
    let before = fs::symlink_metadata(&path).ok()?;
    if !before.is_file() || paths::link(&before) || before.len() > MAX_PREVIEW_BYTES {
        return None;
    }
    let file = fs::File::open(&path).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file()
        || !paths::same(&paths::real(&path)?, &path)
        || before.len() != info.len()
        || before.modified().ok() != info.modified().ok()
        || before.created().ok() != info.created().ok()
    {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != info.dev() || before.ino() != info.ino() {
            return None;
        }
    }
    let mut raw = String::new();
    file.take(info.len() + 1).read_to_string(&mut raw).ok()?;
    (raw.len() as u64 == info.len() && !raw.contains('\0')).then_some(raw)
}

fn bundled(root: &Path) -> Vec<String> {
    let mut pending = vec![(root.to_owned(), String::new(), 0)];
    let mut files = Vec::new();
    let mut remaining = MAX_BUNDLE_ENTRIES;
    while let Some((dir, prefix, depth)) = pending.pop() {
        if remaining == 0 {
            break;
        }
        if !paths::real(&dir).is_some_and(|p| paths::same(&p, &dir)) {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.take(remaining) {
            remaining -= 1;
            let Ok(e) = entry else { continue };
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
            if m.is_dir() && depth < 8 {
                pending.push((e.path(), format!("{rel}/"), depth + 1));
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
    files.sort();
    files.truncate(50);
    files
}

fn description<'a>(skill: &'a Value, fallback: &'a str) -> &'a str {
    ["shortDescription", "description"]
        .iter()
        .find_map(|k| skill[*k].as_str().filter(|s| !s.is_empty()))
        .unwrap_or(fallback)
}

fn describe(payload: &Value, skill: &Value, state: &paths::State) -> Value {
    let Some(raw) = read_preview(state) else {
        return Value::Null;
    };
    let Some(dir) = state.actual.parent() else {
        return Value::Null;
    };
    let (body, _, desc) = paths::markdown(&raw);
    let files = bundled(&state.real_dir);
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
    roots: &[coop_server_runtime::skill_roots::Collection],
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
        let mutable = paths::inspect(Path::new(file), roots);
        let writable = mutable.is_some() && !paths::protected(s);
        let Some(state) = mutable.or_else(|| paths::inspect_plugin(Path::new(file), roots)) else {
            continue;
        };
        if registered && (!state.disabled || state.active) {
            continue;
        }
        if !state.active && !state.disabled {
            continue;
        }
        let manageable = writable && state.active != state.disabled;
        let disabled = state.disabled;
        let enabled = !disabled && s["enabled"] != false;
        let scope = if paths::protected(s) {
            s["scope"].as_str().unwrap_or(state.scope)
        } else {
            state.scope
        };
        let mut row = json!({
            "name":name,"path":file,"description":description(s,""),"enabled":enabled,
            "scope":scope,"manageable":manageable,
            "canToggle":manageable && (enabled || disabled),
        });
        if let Some(ms) = paths::updated(&state.actual) {
            row["updatedAtMs"] = ms.into();
        }
        let key = paths::path_key(file);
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
    paths::append_discovered(&mut rows, roots);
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
    let id = payload["provider"].as_str().unwrap_or("codex");
    let settings = paths::settings(home).map_err(|e| e.to_string())?;
    let roots = paths::instance_roots(home, &settings, id, user, Some(cwd))
        .ok_or("Invalid provider profile")?;
    let registry = paths::registry(home);
    if action == "list" {
        let entries = paths::records(&registry).map_err(|e| e.to_string())?;
        return Ok(list(payload, &roots, &entries));
    }
    let skill = &payload["skill"];
    let file = skill["path"].as_str().unwrap_or_default();
    let path = Path::new(paths::normalize(file));
    let state = paths::inspect(path, &roots)
        .or_else(|| match action {
            "detail" | "reveal" => paths::inspect_plugin(path, &roots),
            _ => None,
        })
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

#[test]
fn configured_profiles_recheck_ownership_before_mutation() -> Result<(), Box<dyn std::error::Error>>
{
    struct Home(std::path::PathBuf);
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let root = std::env::temp_dir().join(format!("skill-owner-{}", rand::random::<u64>()));
    fs::create_dir(&root)?;
    let home = Home(root);
    let root = &home.0;
    let project = root.join("project");
    fs::create_dir_all(project.join(".git"))?;
    fs::create_dir(root.join("userdata"))?;
    let mut settings = json!({});
    for id in ["work", "personal"] {
        let profile = root.join(id);
        let dir = profile.join("skills/demo");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("SKILL.md"), id)?;
        settings["providerInstances"][id] = json!({"driver":"pi","config":{"homePath":profile}});
    }
    fs::write(
        root.join("userdata/settings.json"),
        serde_json::to_vec(&settings)?,
    )?;
    let call = |request: &Value| run(root, Some(root), request, shell::confirm, shell::trash);
    let mut req = json!({"action":"list","provider":"work","cwd":project});
    let list = call(&req)?;
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    req["skill"] = list[0].clone();
    req["action"] = "disable".into();
    req["provider"] = "personal".into();
    assert!(call(&req).is_err());
    req["provider"] = "work".into();
    assert_eq!(call(&req)?, true);
    assert!(
        root.join("work/skills/demo/SKILL.md.coop-disabled")
            .is_file()
    );
    assert_eq!(
        fs::read_to_string(root.join("personal/skills/demo/SKILL.md"))?,
        "personal"
    );
    req["action"] = "enable".into();
    assert_eq!(call(&req)?, true);
    assert_eq!(
        fs::read_to_string(root.join("work/skills/demo/SKILL.md"))?,
        "work"
    );
    Ok(())
}
