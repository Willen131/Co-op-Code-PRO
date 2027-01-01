//! Only explicit setup actions start a process. Snapshot hydration reads a bounded
//! sidecar so refreshing a version never rewrites model, workspace or auth caches.
use super::{auth, install};
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_server_runtime::provider_execution::programs::antigravity_executable;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;

const LIMIT: u64 = 8192;

fn cache_path(home: &Path, id: &str) -> PathBuf {
    home.join("antigravity-versions")
        .join(format!("{:x}.json", Sha256::digest(id)))
}

// Adopt the old default profile until the first explicit probe, even if PATH
// happens to contain agy. Never resurrect that snapshot after a switch/removal.
pub(super) fn legacy(home: &Path, id: &str, config: &Value, cache: Option<&Value>) -> bool {
    id == "antigravity"
        && cache.is_some_and(|c| {
            c.get("installed")
                .or_else(|| c.pointer("/provider/installed"))
                .and_then(Value::as_bool)
                == Some(true)
        })
        && ["homePath", "binaryPath"].iter().all(|&key| {
            config[key].is_null() || config[key].as_str().is_some_and(|v| v.trim().is_empty())
        })
        && !home.join("tools/antigravity-acp").exists()
        && !cache_path(home, id).exists()
        && auth::antigravity_profile(home, id, config)
            .join("antigravity-acp")
            .is_dir()
}

pub(super) struct Selection {
    program: PathBuf,
    profile: PathBuf,
    cache: PathBuf,
    fingerprint: String,
}

impl Selection {
    pub(super) fn resolve(home: &Path, id: &str, config: &Value) -> Option<Self> {
        if !auth::valid_instance_id(id) {
            return None;
        }
        let program = antigravity_executable(home, config)?;
        let profile = auth::antigravity_profile(home, id, config);
        let meta = program.metadata().ok()?;
        let identity =
            serde_json::to_vec(&(&program, &profile, meta.len(), meta.modified().ok()?)).ok()?;
        Some(Self {
            program,
            profile,
            cache: cache_path(home, id),
            fingerprint: format!("{:x}", Sha256::digest(identity)),
        })
    }

    pub(super) fn cached(&self) -> Option<String> {
        if !install::plain(self.cache.parent()?, true) || !install::plain(&self.cache, false) {
            return None;
        }
        let mut data = Vec::new();
        fs::File::open(&self.cache)
            .ok()?
            .take(LIMIT + 1)
            .read_to_end(&mut data)
            .ok()?;
        if data.len() as u64 > LIMIT {
            return None;
        }
        let value: Value = serde_json::from_slice(&data).ok()?;
        if value["fingerprint"] != self.fingerprint {
            return None;
        }
        Some(version_token(value["version"].as_str()?)?.to_owned())
    }

    fn save(&self, version: Option<&str>) {
        let Some(dir) = self.cache.parent() else {
            return;
        };
        if !dir.exists() {
            let _ = fs::create_dir(dir);
        }
        if !install::plain(dir, true)
            || (fs::symlink_metadata(&self.cache).is_ok() && !install::plain(&self.cache, false))
        {
            return;
        }
        let value = json!({"fingerprint":self.fingerprint, "version":version});
        let _ = crate::settings_secrets::persist_json_atomic_safe(&self.cache, &value);
    }

    async fn probe(&self) -> Option<String> {
        let mut envs: Vec<_> = [
            "PATH",
            "PATHEXT",
            "SystemRoot",
            "ComSpec",
            "WINDIR",
            "TEMP",
            "TMP",
            "LANG",
            "LC_ALL",
        ]
        .into_iter()
        .filter_map(|k| std::env::var_os(k).map(|v| (k.into(), v)))
        .collect();
        for key in ["ANTIGRAVITY_PROFILE_DIR", "HOME", "USERPROFILE"] {
            envs.push((key.into(), self.profile.clone().into_os_string()));
        }
        let mut child = GuardedChild::spawn(SpawnSpec {
            program: self.program.clone(),
            args: vec!["--version".into()],
            cwd: Some(self.program.parent()?.to_owned()),
            env_clear: true,
            envs,
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        })
        .ok()?;
        let mut stdout = child.take_stdout()?.take(LIMIT + 1);
        let mut stderr = child.take_stderr()?.take(LIMIT + 1);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let (status, stdout_read, stderr_read) = tokio::join!(
            child.wait(),
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err),
        );
        if !status.ok()?.success()
            || stdout_read.ok()? as u64 > LIMIT
            || stderr_read.ok()? as u64 > LIMIT
        {
            return None;
        }
        let output = if out.iter().all(u8::is_ascii_whitespace) {
            err
        } else {
            out
        };
        std::str::from_utf8(&output)
            .ok()?
            .split_whitespace()
            .find_map(version_token)
            .map(str::to_owned)
    }
}

fn version_token(token: &str) -> Option<&str> {
    let token = token.strip_prefix('v').unwrap_or(token);
    if token.len() > 128
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    {
        return None;
    }
    if token
        .strip_prefix("agy_acp_server_")
        .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
    {
        return Some(token);
    }
    let mut parts = token.split(['-', '+']).next()?.split('.');
    for _ in 0..3 {
        parts.next()?.parse::<u32>().ok()?;
    }
    parts.next().is_none().then_some(token)
}

pub(crate) async fn refresh_antigravity_version(
    home: &Path,
    id: &str,
    config: &Value,
) -> Option<String> {
    let selected = Selection::resolve(home, id, config)?;
    let version = tokio::time::timeout(Duration::from_secs(5), selected.probe())
        .await
        .ok()
        .flatten();
    // An install or profile change during the probe must not label the new binary.
    if Selection::resolve(home, id, config)?.fingerprint != selected.fingerprint {
        return None;
    }
    selected.save(version.as_deref());
    version
}
