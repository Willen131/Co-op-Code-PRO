//! Resolve profile paths and OpenCode credentials for one configured instance.
use super::*;

pub(super) fn inject_home(kind: &str, home: &Path, env: &mut Vec<(String, String)>) {
    let mut set = |key: &str, path: &Path| {
        env.retain(|(name, _)| !name.eq_ignore_ascii_case(key));
        env.push((key.into(), path.to_string_lossy().into_owned()));
    };
    match kind {
        "codex" => return set("CODEX_HOME", home),
        "claudeAgent" => return set("CLAUDE_CONFIG_DIR", home),
        "antigravity" => return set("ANTIGRAVITY_PROFILE_DIR", home),
        "pi" => {
            set("PI_CODING_AGENT_DIR", home);
            set("PI_CODING_AGENT_SESSION_DIR", &home.join("sessions"));
        }
        "opencode" => set("OPENCODE_CONFIG_DIR", home),
        "cursor" => set("CURSOR_CONFIG_DIR", home),
        "muse" => set("MUSE_HOME", home),
        "grok" => set("GROK_HOME", home),
        "kiro" => set("KIRO_HOME", home),
        "fx" => set("FX_HOME", home),
        "acpRegistry" => {}
        _ => return,
    }
    // These CLIs also use platform defaults for state and credential files.
    set("HOME", home);
    set("USERPROFILE", home);
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = home.components().next() {
        let drive = prefix.as_os_str();
        let full = home.to_string_lossy();
        if let Some(rest) = full.strip_prefix(drive.to_string_lossy().as_ref()) {
            set("HOMEDRIVE", Path::new(drive));
            set("HOMEPATH", Path::new(rest));
        }
    }
    set("XDG_CONFIG_HOME", &home.join(".config"));
    set("XDG_DATA_HOME", &home.join(".local/share"));
    set("XDG_CACHE_HOME", &home.join(".cache"));
    set("XDG_STATE_HOME", &home.join(".local/state"));
    set("APPDATA", &home.join("AppData/Roaming"));
    set("LOCALAPPDATA", &home.join("AppData/Local"));
}

pub(super) fn external_password(
    id: &str,
    config: &Value,
    secrets: Option<&crate::ServerSecretStore>,
    environment: &mut Vec<(String, String)>,
) -> Option<()> {
    let Some(field) = config.get("serverPassword") else {
        return Some(());
    };
    let raw = field.as_str()?;
    // Mirrors the gateway's provider_config_slot(id, "opencode", "serverPassword", None).
    let password = if raw.is_empty() || raw == "••••••" {
        let slot = format!(
            "provider-config-{}-{}-{}",
            URL_SAFE_NO_PAD.encode(id),
            URL_SAFE_NO_PAD.encode("opencode"),
            URL_SAFE_NO_PAD.encode("serverPassword"),
        );
        let saved = match secrets {
            Some(store) => store.get(&slot).ok()?,
            None => None,
        };
        let Some(saved) = saved else {
            return raw.is_empty().then_some(());
        };
        std::str::from_utf8(saved.expose_secret()).ok()?.to_owned()
    } else {
        raw.to_owned()
    };
    if password.is_empty() || password.contains('\0') {
        return None;
    }
    environment.push((
        coop_provider_rpc_http::OPENCODE_PASSWORD_ENV.into(),
        password,
    ));
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_execution::tests::{Fixture, TestResult};
    use serde_json::json;

    #[test]
    fn profiles_are_instance_local_across_the_entire_driver_registry() -> TestResult {
        let bin = std::env::current_exe()?;
        let mut entries = json!({});
        let keys = [
            ("codex", "CODEX_HOME"),
            ("claudeAgent", "CLAUDE_CONFIG_DIR"),
            ("cursor", "CURSOR_CONFIG_DIR"),
            ("grok", "GROK_HOME"),
            ("fx", "FX_HOME"),
            ("opencode", "OPENCODE_CONFIG_DIR"),
            ("antigravity", "ANTIGRAVITY_PROFILE_DIR"),
            ("kiro", "KIRO_HOME"),
            ("pi", "PI_CODING_AGENT_DIR"),
            ("muse", "MUSE_HOME"),
            ("acpRegistry", "HOME"),
        ];
        assert_eq!(keys.len(), crate::BUILT_IN_DRIVER_COUNT);
        for (driver, key) in keys {
            entries[driver] = json!({"enabled":false});
            for suffix in ["a", "b"] {
                let id = format!("{driver}-{suffix}");
                entries[&id] = json!({
                    "driver":driver,
                    "config":{"binaryPath":bin,"commandPath":bin,"homePath":bin.with_file_name(&id)},
                    "environment":[{"name":key.to_ascii_lowercase(),"value":"other-profile"}],
                });
            }
        }
        let programs = discover(&json!({"providerInstances":entries}));
        assert_eq!(programs.len(), keys.len() * 2);
        for (driver, key) in keys {
            for suffix in ["a", "b"] {
                let id = format!("{driver}-{suffix}");
                let env = &programs.get(&id).ok_or("missing instance")?.environment;
                let values: Vec<_> = env
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case(key))
                    .map(|(_, v)| PathBuf::from(v))
                    .collect();
                let home = bin.with_file_name(id);
                assert_eq!(values.as_slice(), std::slice::from_ref(&home));
                #[cfg(windows)]
                if driver == "acpRegistry" {
                    let value = |key: &str| {
                        env.iter()
                            .find(|(name, _)| name == key)
                            .map(|(_, v)| v.as_str())
                    };
                    let drive = value("HOMEDRIVE").ok_or("missing drive")?;
                    let path = value("HOMEPATH").ok_or("missing path")?;
                    assert_eq!(PathBuf::from(format!("{drive}{path}")), home);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn only_the_configured_external_server_gets_its_stored_password() -> TestResult {
        let dir =
            Fixture(std::env::temp_dir().join(format!("opencode-{:032x}", rand::random::<u128>())));
        let store = crate::ServerSecretStore::new(&dir.0)?;
        store.set(
            "provider-config-d29yaw-b3BlbmNvZGU-c2VydmVyUGFzc3dvcmQ",
            b"work-only",
        )?;
        let mut entries = json!({});
        for driver in crate::built_in_provider_drivers() {
            entries[driver.metadata().driver_kind] = json!({"enabled":false});
        }
        for id in ["work", "personal"] {
            entries[id] = json!({"driver":"opencode","config":{
                "serverUrl":"http://127.0.0.1:4096","serverPassword":"","binaryPath":std::env::current_exe()?
            }});
        }
        let settings = json!({"providerInstances":entries});
        let (programs, _) = discover_with_meta(&settings, Some(&store), None);
        assert_eq!(
            programs["work"].environment,
            [("OPENCODE_PASSWORD".into(), "work-only".into())]
        );
        assert!(programs["personal"].environment.is_empty());
        let mut local = settings;
        local["providerInstances"]["work"]["config"]["serverUrl"] = json!("");
        let (programs, _) = discover_with_meta(&local, Some(&store), None);
        assert!(programs["work"].environment.is_empty());
        Ok(())
    }
}
