//! One selection order for ACP launches, model observations, setup and version probes.
use super::{expand_home_path, resolve, resolve_candidate};
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn antigravity_executable(home: &Path, config: &Value) -> Option<PathBuf> {
    resolve_for_home(Some(home), config)
}

pub(super) fn resolve_for_home(home: Option<&Path>, config: &Value) -> Option<PathBuf> {
    if !config["homePath"].is_null() {
        let raw = config["homePath"].as_str()?.trim();
        if !raw.is_empty() {
            expand_home_path(raw)?;
        }
    }
    if !config["binaryPath"].is_null() {
        let name = config["binaryPath"].as_str()?.trim();
        if !name.is_empty() {
            // A broken explicit override must not silently run another installation.
            return resolve(name).filter(|p| executable(p));
        }
    }
    automatic(home, || resolve("agy"))
}

fn automatic(
    home: Option<&Path>,
    search_path: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    home.and_then(managed)
        .or_else(|| search_path().filter(|p| executable(p)))
        .or_else(|| {
            let root = home?.join("userdata/providers/antigravity");
            ["bin/agy", "agy"]
                .into_iter()
                .find_map(|name| resolve_candidate(root.join(name)).filter(|p| executable(p)))
        })
}

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return false;
            }
        }
        meta.is_file() && meta.len() > 0
    })
}

fn plain(path: &Path, directory: bool) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        }
    })
}

fn record(path: &Path) -> Option<Value> {
    if !plain(path, false) {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(8193)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 8192 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn platform() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    format!("{os}-{}", std::env::consts::ARCH)
}

fn managed(home: &Path) -> Option<PathBuf> {
    let tools = home.join("tools");
    let root = tools.join("antigravity-acp");
    if !home.is_absolute() || !plain(&tools, true) || !plain(&root, true) {
        return None;
    }
    let active = record(&root.join("active.json"))?;
    let version = active["version"].as_str()?;
    if version.len() > 64 || !version.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let mut parts = version.split('.').map(str::parse::<u32>);
    let major = parts.next()?.ok()?;
    let minor = parts.next()?.ok()?;
    parts.next()?.ok()?;
    if (major, minor) < (1, 5) || parts.next().is_some() {
        return None;
    }
    let platform = platform();
    let release = root.join(version);
    let dir = release.join(&platform);
    if !plain(&release, true) || !plain(&dir, true) {
        return None;
    }
    let marker = record(&dir.join(".install-complete.json"))?;
    // The digest identifies the downloaded archive, not the extracted executable.
    let sha = marker["sha256"].as_str()?;
    if marker["version"] != version
        || marker["platform"] != platform
        || marker["agentId"] != "antigravity-acp"
        || sha.len() != 64
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let name = if cfg!(windows) { "agy.exe" } else { "agy" };
    let path = dir.join(name);
    (marker["entrypoint"] == name && plain(&path, false) && executable(&path)).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_execution::programs::discover_with_meta;
    use serde_json::json;
    use std::io;

    struct Home(PathBuf);
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn release(home: &Path, version: &str) -> io::Result<PathBuf> {
        let root = home.join("tools/antigravity-acp");
        let dir = root.join(version).join(platform());
        fs::create_dir_all(&dir)?;
        let name = if cfg!(windows) { "agy.exe" } else { "agy" };
        let path = dir.join(name);
        fs::write(&path, b"synthetic executable")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
        fs::write(
            root.join("active.json"),
            json!({"version":version}).to_string(),
        )?;
        fs::write(
            dir.join(".install-complete.json"),
            json!({
                "version":version, "platform":platform(), "agentId":"antigravity-acp",
                "entrypoint":name, "sha256":"a".repeat(64)
            })
            .to_string(),
        )?;
        Ok(path)
    }

    #[test]
    fn selected_program_tracks_active_release_and_explicit_overrides() -> io::Result<()> {
        let home = Home(std::env::temp_dir().join(format!("agy-{:032x}", rand::random::<u128>())));
        let first = release(&home.0, "1.5.1")?;
        let second = release(&home.0, "1.10.0")?;
        let explicit = std::env::current_exe()?;
        let mut entries = json!({});
        for d in crate::built_in_provider_drivers() {
            entries[d.metadata().driver_kind] = json!({"enabled":false});
        }
        entries["work"] = json!({"driver":"antigravity","config":{"setupMode":"managed"}});
        entries["work"]["config"]["authMethod"] = json!("oauth-business");
        entries["other"] =
            json!({"driver":"antigravity","config":{"binaryPath":explicit,"setupMode":"managed"}});
        let settings = json!({"providerInstances":entries});
        let discover = || discover_with_meta(&settings, None, Some(&home.0));
        let (programs, meta) = discover();
        assert_eq!(programs["work"].path, second);
        assert_eq!(
            programs["work"].auth_method.as_deref(),
            Some("oauth-business")
        );
        assert_eq!(programs["other"].path, explicit);
        assert_ne!(meta["work"].home_path, meta["other"].home_path);
        let missing = json!({"binaryPath":home.0.join("missing.exe")});
        assert_eq!(antigravity_executable(&home.0, &missing), None);
        fs::write(
            home.0.join("tools/antigravity-acp/active.json"),
            br#"{"version":"1.5.1"}"#,
        )?;
        assert_eq!(discover().0["work"].path, first);
        Ok(())
    }

    #[test]
    fn automatic_prefers_complete_release_then_path_then_legacy() -> io::Result<()> {
        let home = Home(std::env::temp_dir().join(format!("agy-{:032x}", rand::random::<u128>())));
        let path = release(&home.0, "1.5.2")?;
        let legacy_dir = home.0.join("userdata/providers/antigravity/bin");
        fs::create_dir_all(&legacy_dir)?;
        let legacy = legacy_dir.join(if cfg!(windows) { "agy.exe" } else { "agy" });
        fs::copy(&path, &legacy)?;
        let system = std::env::current_exe()?;
        let select = || automatic(Some(&home.0), || Some(system.clone()));
        assert_eq!(select().as_ref(), Some(&path));
        fs::remove_file(path.with_file_name(".install-complete.json"))?;
        assert_eq!(select(), Some(system));
        assert_eq!(automatic(Some(&home.0), || None), Some(legacy));
        Ok(())
    }

    #[test]
    fn managed_requires_a_matching_plain_complete_release() -> io::Result<()> {
        let home = Home(std::env::temp_dir().join(format!("agy-{:032x}", rand::random::<u128>())));
        let path = release(&home.0, "1.5.2")?;
        let marker = path.with_file_name(".install-complete.json");
        let expected: Value = serde_json::from_slice(&fs::read(&marker)?)?;
        assert_eq!(managed(&home.0).as_ref(), Some(&path));
        for (key, value) in [
            ("agentId", "other"),
            ("platform", "other"),
            ("version", "1.5.3"),
            ("entrypoint", "../agy"),
            ("sha256", "1234"),
        ] {
            let mut broken = expected.clone();
            broken[key] = json!(value);
            fs::write(&marker, broken.to_string())?;
            assert_eq!(managed(&home.0), None, "{key}");
        }
        fs::write(&marker, expected.to_string())?;
        fs::write(&path, [])?;
        assert_eq!(managed(&home.0), None);
        #[cfg(unix)]
        {
            fs::remove_file(&path)?;
            std::os::unix::fs::symlink(std::env::current_exe()?, &path)?;
            assert_eq!(managed(&home.0), None);
        }
        Ok(())
    }
}
