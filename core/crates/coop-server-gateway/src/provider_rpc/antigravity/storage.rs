use super::*;
use coop_server_runtime::coop_sandbox::ManagedSkills;
use install::plain;
use std::fs;

#[cfg(test)]
mod removal_tests;

pub(super) const NAME: &str = if cfg!(windows) { "agy.exe" } else { "agy" };
const MARKER: &str = ".install-complete.json";

fn root(home: &Path) -> PathBuf {
    home.join("tools/antigravity-acp")
}

fn checked_root(home: &Path) -> Result<PathBuf> {
    let root = root(home);
    if !home.is_absolute() || !plain(&home.join("tools"), true) || !plain(&root, true) {
        return Err(denied());
    }
    Ok(root)
}

pub(super) fn managed(home: &Path, path: &Path) -> bool {
    current(home).as_deref() == Some(path)
}

pub(super) fn current(home: &Path) -> Option<PathBuf> {
    let root = checked_root(home).ok()?;
    let path = antigravity_executable(home, &Value::Null)?;
    let dir = path.parent()?;
    let release = dir.parent()?;
    let version = release.file_name()?.to_str()?;
    if release.parent() != Some(root.as_path())
        || !plain(release, true)
        || !plain(dir, true)
        || path != release.join(acp_catalog::target()).join(NAME)
        || !plain(&path, false)
    {
        return None;
    }
    let active = install::record(&root.join("active.json")).ok()?;
    let marker = install::record(&dir.join(MARKER)).ok()?;
    (active["version"] == version
        && marker["version"] == version
        && marker["platform"] == acp_catalog::target()
        && marker["entrypoint"] == NAME
        && marker["agentId"] == "antigravity-acp"
        && marker["sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())))
    .then_some(path)
}

// Called only for the validated previous active release after an atomic switch.
pub(super) fn retire(home: &Path, path: &Path) {
    if let Some(active) = current(home)
        && path != active
        && let Some(dir) = path.parent()
        && let Some(release) = dir.parent()
        && release.parent() == Some(root(home).as_path())
        && plain(release, true)
        && clean_layout(dir).is_ok()
        && fs::remove_file(path).is_ok()
    {
        let _ = fs::remove_file(dir.join(MARKER));
        let _ = fs::remove_dir(dir);
        let _ = fs::remove_dir(release);
    }
}

pub(super) fn check_references(home: &Path, settings: &Value) -> Result<()> {
    let root = checked_root(home)?.canonicalize().map_err(|_| invalid())?;
    for entry in settings["providerInstances"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        let config = &entry["config"];
        if entry["driver"] == "acpRegistry"
            && config["agentId"] == "antigravity-acp"
            && config["source"] != "local"
        {
            return Err(bad("The ACP registry provider uses this runtime."));
        }
        for key in ["binaryPath", "commandPath", "homePath"] {
            if let Some(value) = config[key]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let resolved = acp_catalog::resolve(value).unwrap_or_else(|| PathBuf::from(value));
                if resolved.canonicalize().is_ok_and(|p| p.starts_with(&root))
                    || (custom(config)
                        && antigravity_executable(home, config)
                            .and_then(|p| p.canonicalize().ok())
                            .is_some_and(|p| p.starts_with(&root)))
                {
                    return Err(bad(
                        "A provider uses a custom path inside managed Antigravity.",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn ensure_dir(path: &Path) -> Result<()> {
    if let Err(err) = fs::create_dir(path)
        && err.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(invalid());
    }
    if !plain(path, true) {
        return Err(denied());
    }
    Ok(())
}

fn clean_layout(dir: &Path) -> Result<()> {
    if !plain(dir, true)
        || !plain(&dir.join(NAME), false)
        || !plain(&dir.join(MARKER), false)
        || fs::read_dir(dir).map_err(|_| invalid())?.count() != 2
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn remove(home: &Path) -> Result<()> {
    let root = checked_root(home)?;
    let path = current(home).ok_or_else(invalid)?;
    let dir = path.parent().ok_or_else(invalid)?;
    clean_layout(dir)?;
    let release = dir.parent().ok_or_else(invalid)?;
    if release.parent() != Some(root.as_path()) || !plain(release, true) {
        return Err(denied());
    }
    ManagedSkills::Antigravity
        .detach_all(home)
        .map_err(|_| unavailable("Could not detach managed Antigravity skills."))?;
    let trash = root.join(format!(".remove-{}", crate::random_hex(16)));
    fs::rename(dir, &trash).map_err(|_| invalid())?;
    if fs::remove_file(root.join("active.json")).is_err() {
        let _ = fs::rename(&trash, dir);
        return Err(invalid());
    }
    fs::remove_dir_all(trash).map_err(|_| invalid())?;
    let _ = fs::remove_dir(release);
    Ok(())
}

pub(super) struct Stage {
    pub(super) path: PathBuf,
    home: PathBuf,
    pub(super) release: package::Release,
}

impl Stage {
    pub(super) fn new(home: &Path, release: package::Release) -> Result<Self> {
        if !home.is_absolute() {
            return Err(denied());
        }
        ensure_dir(&home.join("tools"))?;
        ensure_dir(&root(home))?;
        let path = root(home).join(format!(".stage-{}", crate::random_hex(16)));
        fs::create_dir(&path).map_err(|_| invalid())?;
        let stage = Self {
            path,
            home: home.to_owned(),
            release,
        };
        fs::create_dir(stage.runtime()).map_err(|_| invalid())?;
        Ok(stage)
    }
    pub(super) fn runtime(&self) -> PathBuf {
        self.path.join("runtime")
    }

    pub(super) fn seal(&self) -> Result<()> {
        let release = &self.release;
        let marker = json!({"platform":acp_catalog::target(),"version":release.version,
            "entrypoint":NAME,"sha256":release.sha,"agentId":"antigravity-acp"});
        let write = |path: PathBuf, data: Value| {
            use std::io::Write;
            fs::File::create_new(path)
                .and_then(|mut f| f.write_all(data.to_string().as_bytes()))
                .map_err(|_| invalid())
        };
        write(self.runtime().join(MARKER), marker)?;
        write(
            self.path.join("active.json"),
            json!({"version":release.version}),
        )
    }

    pub(super) fn activate(self, settings: &Value, id: &str) -> Result<()> {
        let root = checked_root(&self.home)?;
        let entry = &settings["providerInstances"][id];
        if custom(&entry["config"]) || entry["driver"].as_str().unwrap_or(id) != "antigravity" {
            return Err(denied());
        }
        if !plain(&self.path, true) || !plain(&self.path.join("active.json"), false) {
            return Err(denied());
        }
        clean_layout(&self.runtime())?;
        let active = root.join("active.json");
        if fs::symlink_metadata(&active).is_ok() && !plain(&active, false) {
            return Err(denied());
        }
        let release = root.join(&self.release.version);
        ensure_dir(&release)?;
        let dir = release.join(acp_catalog::target());
        // Never replace an unknown or in-use directory, including registry installations.
        if dir.try_exists().map_err(|_| invalid())? {
            clean_layout(&dir)?;
            if !same_file(&dir.join(MARKER), &self.runtime().join(MARKER))?
                || !same_file(&dir.join(NAME), &self.runtime().join(NAME))?
            {
                return Err(invalid());
            }
            return fs::rename(self.path.join("active.json"), active).map_err(|_| invalid());
        }
        if fs::rename(self.runtime(), &dir).is_err() {
            let _ = fs::remove_dir(release);
            return Err(invalid());
        }
        if fs::rename(self.path.join("active.json"), active).is_err() {
            let _ = fs::rename(&dir, self.runtime());
            let _ = fs::remove_dir(release);
            return Err(invalid());
        }
        Ok(())
    }
}

fn same_file(a: &Path, b: &Path) -> Result<bool> {
    use std::io::Read;
    let mut a = fs::File::open(a).map_err(|_| invalid())?;
    let mut b = fs::File::open(b).map_err(|_| invalid())?;
    if a.metadata().map_err(|_| invalid())?.len() != b.metadata().map_err(|_| invalid())?.len() {
        return Ok(false);
    }
    let mut left = [0u8; 32768];
    let mut right = [0u8; 32768];
    loop {
        let n = a.read(&mut left).map_err(|_| invalid())?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..n]).map_err(|_| invalid())?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Ok(root) = checked_root(&self.home)
            && self.path.parent() == Some(root.as_path())
            && plain(&self.path, true)
        {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
