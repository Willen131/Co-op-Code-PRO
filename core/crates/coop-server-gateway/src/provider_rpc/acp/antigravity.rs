use super::*;
use coop_server_runtime::coop_sandbox::ManagedSkills;
use coop_server_runtime::provider_execution::programs::{
    antigravity_executable, antigravity_profile, default_antigravity_profile,
    uses_managed_antigravity,
};

fn profile_dir(home: &Path, id: &str, config: &Value) -> Result<PathBuf> {
    // Match the built-in instance's hydration path when there is no runtime override.
    let profile = antigravity_profile(home, id, config)
        .unwrap_or_else(|| default_antigravity_profile(home, id));
    if !profile.is_absolute() {
        return Err(denied());
    }
    if let Ok(relative) = profile.strip_prefix(home) {
        let mut dir = home.to_owned();
        for part in relative.components() {
            if !matches!(part, std::path::Component::Normal(_)) {
                return Err(denied());
            }
            dir.push(part);
            if !dir.exists() {
                std::fs::create_dir_all(&dir).map_err(|_| fail())?;
            }
            if !install::plain(&dir, true) {
                return Err(denied());
            }
        }
    } else {
        std::fs::create_dir_all(&profile).map_err(|_| fail())?;
        if !install::plain(&profile, true) {
            return Err(denied());
        }
    }
    Ok(profile)
}

impl Agent {
    pub(in crate::provider_rpc) async fn antigravity(
        home: &Path,
        id: &str,
        config: &Value,
    ) -> Result<(Self, PathBuf)> {
        let program = antigravity_executable(home, config)
            .filter(|p| p.is_absolute())
            .ok_or_else(fail)?;
        let profile = if uses_managed_antigravity(home, config, &program) {
            let profile = antigravity_profile(home, id, config)
                .unwrap_or_else(|| default_antigravity_profile(home, id));
            ManagedSkills::Antigravity
                .prepare(&profile)
                .await
                .map_err(|_| denied())?;
            profile
        } else {
            profile_dir(home, id, config)?
        };
        // A management process must not pick up credentials from the host, another
        // profile, or an environment override of the profile selected by settings.
        let mut envs = Self::platform_env();
        for (key, path) in [
            ("ANTIGRAVITY_PROFILE_DIR", profile.clone()),
            ("HOME", profile.clone()),
            ("USERPROFILE", profile.clone()),
            ("APPDATA", profile.join("AppData/Roaming")),
            ("LOCALAPPDATA", profile.join("AppData/Local")),
            ("XDG_CONFIG_HOME", profile.join(".config")),
            ("XDG_DATA_HOME", profile.join(".local/share")),
            ("XDG_CACHE_HOME", profile.join(".cache")),
            ("XDG_STATE_HOME", profile.join(".local/state")),
        ] {
            envs.push((key.into(), path.into_os_string()));
        }
        for (key, setting) in [
            ("GOOGLE_CLOUD_PROJECT", "gcpProject"),
            ("GOOGLE_CLOUD_LOCATION", "gcpLocation"),
        ] {
            if let Some(value) = config[setting]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                envs.push((key.into(), value.into()));
            }
        }
        let agent = Self::connect(program, vec!["acp".into()], &profile, envs, true).await?;
        Ok((agent, profile))
    }
}

#[test]
fn builtin_login_creates_the_profile_used_by_subsequent_launches()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let home = crate::provider_rpc::tests::Fixture(
        std::env::temp_dir().join(format!("agy-profile-{}", crate::random_hex(12))),
    );
    std::fs::create_dir(&home.0)?;
    let id = "antigravity";
    let profile = profile_dir(&home.0, id, &Value::Null)?;
    assert!(profile.starts_with(home.0.join("userdata/providers/antigravity")));
    assert_eq!(
        antigravity_profile(&home.0, id, &Value::Null),
        Some(profile)
    );
    Ok(())
}
