//! Resolve workspace and provider skill roots.
use serde_json::{Map, Value};
use std::{
    fs, io,
    io::Read,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[path = "provider_skills_scan.rs"]
mod scan;
pub(super) use scan::{append_discovered, logical_path, markdown, path_key};

use coop_server_runtime::skill_roots::{Collection, collections};

pub(super) fn user_home() -> Option<PathBuf> {
    std::env::home_dir().filter(|p| valid(p))
}

pub(super) fn registry(home: &Path) -> PathBuf {
    home.join("userdata/coop-managed-skills.json")
}

pub(super) fn records(path: &Path) -> io::Result<Map<String, Value>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e),
        Ok(m) if !m.is_file() || link(&m) => {
            return Err(io::Error::other("Invalid skill registry file"));
        }
        Ok(_) => {}
    }
    let entries: Map<String, Value> = serde_json::from_slice(&fs::read(path)?)?;
    if entries.values().any(|r| !r["skill"]["name"].is_string()) {
        return Err(io::Error::other("Invalid skill registry"));
    }
    Ok(entries)
}

pub(super) fn protected(s: &Value) -> bool {
    let scope = s["scope"].as_str().unwrap_or_default();
    ["system", "plugin", "app", "builtin", "admin", "managed"]
        .iter()
        .any(|v| scope.eq_ignore_ascii_case(v))
}

pub(super) fn updated(path: &Path) -> Option<u64> {
    let date = fs::symlink_metadata(path).ok()?.modified().ok()?;
    millis(date)
}

fn millis(date: SystemTime) -> Option<u64> {
    Some(date.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

// Provider snapshots can carry file-URL drive paths or verbatim Win32 names.
// Only strip a prefix before an absolute drive. UNC and device paths stay non-local.
pub(super) fn normalize(raw: &str) -> &str {
    if cfg!(windows) {
        let drive = raw
            .strip_prefix(r"\\?\")
            .or_else(|| raw.strip_prefix("//?/"))
            .or_else(|| raw.strip_prefix('/'))
            .unwrap_or(raw);
        if matches!(
            drive.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
        ) {
            return drive;
        }
    }
    raw
}

fn normalized(path: &Path) -> &Path {
    path.to_str().map_or(path, |s| Path::new(normalize(s)))
}

pub(super) fn valid(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    path.is_absolute()
        && !raw.contains('\0')
        && !raw
            .as_bytes()
            .iter()
            .take(2)
            .all(|c| matches!(c, b'/' | b'\\'))
        && !raw.split(['/', '\\']).any(|c| c == "..")
        && (!cfg!(windows)
            || !raw
                .get(2..)
                .unwrap_or_default()
                .split(['/', '\\'])
                .any(|c| c.contains(':') || c.ends_with(['.', ' '])))
}

pub(super) fn same(a: &Path, b: &Path) -> bool {
    let (a, b) = (normalized(a), normalized(b));
    a == b
        || (cfg!(windows)
            && a.components().count() == b.components().count()
            && a.components()
                .zip(b.components())
                .all(|(x, y)| x.as_os_str().eq_ignore_ascii_case(y.as_os_str())))
}

pub(super) fn descendant(path: &Path, root: &Path) -> bool {
    let mut parts = normalized(path).components();
    normalized(root).components().all(|parent| {
        parts.next().is_some_and(|child| {
            parent == child
                || cfg!(windows) && parent.as_os_str().eq_ignore_ascii_case(child.as_os_str())
        })
    }) && parts.next().is_some()
}

pub(super) fn real(path: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(path).ok()?;
    let local = normalized(&canonical);
    valid(local).then(|| local.to_owned())
}

pub(super) fn settings(home: &Path) -> io::Result<Value> {
    match fs::read(home.join("userdata/settings.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(e),
    }
}

pub(super) fn instance_roots(
    home: &Path,
    settings: &Value,
    id: &str,
    user: Option<&Path>,
    cwd: Option<&str>,
) -> Option<Vec<Collection>> {
    if id.len() > 64
        || !id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return None;
    }
    let entry = &settings["providerInstances"][id];
    let driver = entry["driver"].as_str().unwrap_or(id);
    let builtins = coop_server_runtime::BUILT_IN_USAGE_DRIVER_KINDS;
    if !builtins.contains(&driver) || (id != driver && builtins.contains(&id)) {
        return None;
    }
    let config = &entry["config"];
    if driver == "opencode"
        && config["serverUrl"]
            .as_str()
            .map(str::trim)
            .is_some_and(|url| url.starts_with("http://") || url.starts_with("https://"))
    {
        // Remote OpenCode paths are not local filesystem capabilities.
        return Some(Vec::new());
    }
    use coop_server_runtime::coop_sandbox::ManagedSkills;
    use coop_server_runtime::provider_execution::programs::{
        antigravity_executable, uses_managed_antigravity,
    };
    use coop_server_runtime::skill_roots::{instance_profile, plain_collections};

    let managed_codex = driver == "codex"
        && config["setupMode"] == "managed"
        && config["binaryPath"]
            .as_str()
            .is_none_or(|v| v.is_empty() || v == "codex");
    let shadow = managed_codex.then(|| {
        home.join("userdata/providers/codex")
            .join(id)
            .join("shadow")
    });
    let managed_agy = driver == "antigravity"
        && antigravity_executable(home, config)
            .is_some_and(|path| uses_managed_antigravity(home, config, &path));
    let profile = instance_profile(
        driver,
        id,
        entry,
        Some(home),
        user,
        shadow.as_deref(),
        managed_agy,
    )?;
    let instance = profile.home.as_deref();
    if instance.is_some_and(|p| !valid(p)) {
        return None;
    }
    // A custom instance with no profile must never inherit another instance's home.
    let user = user.filter(|_| id == driver || instance.is_some());
    let cwd = cwd
        .map(normalize)
        .filter(|s| valid(Path::new(s)))
        .map(Path::new);
    // Only the built-in profile exposes editable sources. Custom profiles can
    // list their verified, read-only mirrors after the first projection.
    if id != driver && profile.managed.is_some() {
        return Some(collections(driver, instance, user, cwd));
    }
    let mut selected = plain_collections(driver, instance, user, cwd);
    if let Some(user) = user {
        let sources: &[&str] = match profile.managed {
            Some(ManagedSkills::Codex) => &[".codex/skills"],
            Some(ManagedSkills::Antigravity) => &[
                ".gemini/config/skills",
                ".gemini/antigravity-cli/skills",
                ".agents/skills",
            ],
            None => &[],
        };
        for sub in sources {
            let path = user.join(sub);
            if coop_server_runtime::skill_roots::plain_directory(&path)
                && !selected.iter().any(|c| same(&c.path, &path))
            {
                selected.push(Collection {
                    path,
                    scope: "user",
                    namespace: None,
                });
            }
        }
    }
    Some(selected)
}

fn visible_folder(name: &str) -> bool {
    !name.starts_with('.') && !name.trim().is_empty() && !name.eq_ignore_ascii_case("node_modules")
}

pub(super) fn inspect_plugin(file: &Path, roots: &[Collection]) -> Option<State> {
    inspect_kind(file, roots, true)
}

pub(super) fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    m.is_symlink()
}

fn stat(path: &Path) -> Option<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => Some(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

fn disabled(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".coop-disabled");
    s.into()
}

type DocumentStamp = (u64, Option<SystemTime>, Option<SystemTime>);

#[derive(PartialEq, Eq)]
pub(super) struct State {
    pub scope: &'static str,
    pub active: bool,
    pub disabled: bool,
    pub actual: PathBuf,
    pub from: PathBuf,
    pub to: PathBuf,
    pub(super) real_dir: PathBuf,
    document: Option<DocumentStamp>,
}

pub(super) fn inspect(file: &Path, roots: &[Collection]) -> Option<State> {
    inspect_kind(file, roots, false)
}

fn inspect_kind(file: &Path, roots: &[Collection], readonly: bool) -> Option<State> {
    let file = normalized(file);
    let root = file.parent()?.parent()?;
    let selected = roots.iter().find(|c| same(&c.path, root))?;
    if matches!(selected.scope, "plugin" | "builtin") != readonly {
        return None;
    }
    inspect_in_root(file, selected, roots)
}

fn trusted_target(path: &Path, roots: &[Collection]) -> bool {
    roots
        .iter()
        .any(|c| descendant(path, &c.path) && real(&c.path).is_some_and(|p| same(&p, &c.path)))
}

fn inspect_in_root(file: &Path, selected: &Collection, roots: &[Collection]) -> Option<State> {
    let root = &selected.path;
    let name = file.file_name()?;
    let dir = file.parent()?;
    if !valid(file)
        || !name.eq_ignore_ascii_case("skill.md")
        || !visible_folder(dir.file_name()?.to_str()?)
        || !same(dir.parent()?, root)
    {
        return None;
    }
    let real_root = real(root)?;
    if !same(&real_root, root) {
        return None;
    }
    let a = stat(dir)?;
    let b = stat(&disabled(dir))?;
    let linked = a.as_ref().is_some_and(link) || b.as_ref().is_some_and(link);
    let target = if linked { dir } else { file };
    let off = disabled(target);
    let (a, b) = if linked {
        (a, b)
    } else {
        (stat(file)?, stat(&off)?)
    };
    if a.iter().chain(&b).any(|m| {
        if linked {
            !m.is_symlink()
        } else {
            !m.is_file() || link(m)
        }
    }) {
        return None;
    }
    let active = a.is_some();
    let disabled = b.is_some();
    let (from, to) = if active {
        (target.to_owned(), off)
    } else {
        (off, target.to_owned())
    };
    let real_dir = real(if linked { &from } else { dir })?;
    if !(descendant(&real_dir, &real_root) || linked && trusted_target(&real_dir, roots)) {
        return None;
    }
    let actual = if linked {
        real_dir.join(name)
    } else {
        from.clone()
    };
    let document = if active || disabled {
        let meta = fs::symlink_metadata(&actual).ok()?;
        if link(&meta) || !meta.is_file() || !same(real(&actual)?.parent()?, &real_dir) {
            return None;
        }
        Some((meta.len(), meta.created().ok(), meta.modified().ok()))
    } else {
        None
    };
    Some(State {
        scope: selected.scope,
        active,
        disabled,
        actual,
        from,
        to,
        real_dir,
        document,
    })
}

#[cfg(test)]
mod profile_tests {
    use super::*;
    use coop_server_runtime::provider_execution::programs::discover_with_meta;
    use serde_json::json;

    struct Home(PathBuf);

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn instance_environment_and_explicit_home_match_launch()
    -> Result<(), Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("skill-profile-{:032x}", rand::random::<u128>()));
        fs::create_dir(&root)?;
        let home = Home(root);
        let bin = std::env::current_exe()?;
        let mut entries = json!({});
        for driver in coop_server_runtime::built_in_provider_drivers() {
            entries[driver.metadata().driver_kind] = json!({"enabled":false});
        }
        let env_home = home.0.join("env");
        let explicit = home.0.join("explicit");
        let shadow = home.0.join("userdata/providers/codex/codex/shadow");
        for base in [&env_home, &explicit, &shadow] {
            fs::create_dir_all(base.join("skills"))?;
        }
        entries["work"] = json!({"driver":"kiro","config":{"binaryPath":bin},
            "environment":[{"name":"KIRO_HOME","value":explicit},{"name":"kiro_home","value":env_home}]});
        entries["personal"] = json!({"driver":"grok","config":{"binaryPath":bin,"homePath":explicit},
            "environment":[{"name":"GROK_HOME","value":env_home}]});
        entries["codex"] =
            json!({"driver":"codex","config":{"setupMode":"managed","homePath":explicit}});
        let settings = json!({"providerInstances":entries});
        let (programs, meta) = discover_with_meta(&settings, None, Some(&home.0));
        for (id, key, expected) in [
            ("work", "KIRO_HOME", &env_home),
            ("personal", "GROK_HOME", &explicit),
        ] {
            let roots = instance_roots(&home.0, &settings, id, Some(&home.0), None)
                .ok_or("missing roots")?;
            assert_eq!(roots.len(), 1);
            assert_eq!(roots[0].path, expected.join("skills"));
            assert_eq!(meta[id].home_path.as_ref(), Some(expected));
            assert!(
                programs[id]
                    .environment
                    .iter()
                    .any(|(k, v)| k == key && Path::new(v) == expected)
            );
        }
        let roots = instance_roots(&home.0, &settings, "codex", Some(&home.0), None)
            .ok_or("missing shadow")?;
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].path, shadow.join("skills"));
        Ok(())
    }
}
