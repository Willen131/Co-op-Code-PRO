use super::*;
use coop_server_runtime::coop_sandbox::ManagedSkills;
use sha2::{Digest, Sha256};
use std::{fs, process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

pub(crate) const VERSION: &str = "0.166.0";
const TARGET: &str = "x86_64-pc-windows-msvc";
const SIZE: u64 = 202589789;
const SHA: &str = "d559bb88e74d471265857b93b7f19bc250dae527673b9191b33534478093f6bc";
const URL: &str = "https://github.com/openai/codex/releases/download/rust-v0.166.0/codex-package-x86_64-pc-windows-msvc.tar.gz";

pub(super) struct Installation {
    root: PathBuf,
    pub(super) state: watch::Sender<Value>,
    pub(super) active: Mutex<Option<(String, CancellationToken)>>,
}

fn fail() -> GatewayError {
    unavailable("Managed Codex package unavailable or invalid.")
}
pub(crate) fn plain(path: &Path, dir: bool) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        !m.is_symlink()
            && if dir {
                m.is_dir()
            } else {
                m.is_file() && m.len() > 0
            }
    })
}
pub(super) fn record(path: &Path) -> Result<Value> {
    if !plain(path, false) || fs::metadata(path).map_err(|_| fail())?.len() > 8192 {
        return Err(fail());
    }
    serde_json::from_slice(&fs::read(path).map_err(|_| fail())?).map_err(|_| fail())
}
fn package(dir: &Path) -> Result<PathBuf> {
    let manifest = record(&dir.join("codex-package.json"))?;
    if !plain(dir, true)
        || manifest["target"] != TARGET
        || manifest["version"] != VERSION
        || manifest["layoutVersion"] != 1
        || manifest["entrypoint"] != "bin/codex.exe"
        || !["bin", "codex-path"]
            .iter()
            .all(|d| plain(&dir.join(d), true))
        || ![
            "bin/codex.exe",
            "bin/codex-code-mode-host.exe",
            "codex-path/rg.exe",
        ]
        .iter()
        .all(|p| plain(&dir.join(p), false))
    {
        return Err(fail());
    }
    Ok(dir.join("bin/codex.exe"))
}
fn completed(root: &Path) -> Result<PathBuf> {
    let dir = root.join(VERSION);
    let marker = record(&dir.join(".install-complete.json"))?;
    if marker["version"] != VERSION || marker["target"] != TARGET || marker["sha256"] != SHA {
        return Err(fail());
    }
    package(&dir)
}
pub(crate) fn executable(home: &Path) -> Option<PathBuf> {
    let root = home.join("tools/codex");
    if !plain(&home.join("tools"), true)
        || !plain(&root, true)
        || record(&root.join("active.json")).ok()?["version"] != VERSION
    {
        return None;
    }
    completed(&root).ok()
}

fn idle(home: &Path) -> Value {
    let path = executable(home);
    let installed = path.as_ref().map(|_| VERSION);
    json!({"driver":"codex","operationId":null,"phase":"idle","version":VERSION,"installedVersion":installed,
        "source":installed.map(|_|"managed"),"downloadedBytes":0,"totalBytes":SIZE,"executablePath":path,
        "canRemove":installed.is_some(),"message":null})
}

#[cfg(test)]
pub(in crate::provider_rpc) mod removal_tests;

#[cfg(test)]
fn write_test_package(home: &Path) -> std::io::Result<PathBuf> {
    let tools = home.join("tools/codex");
    let dir = tools.join(VERSION);
    fs::create_dir_all(dir.join("bin"))?;
    fs::create_dir_all(dir.join("codex-path"))?;
    for relative in [
        "bin/codex.exe",
        "bin/codex-code-mode-host.exe",
        "codex-path/rg.exe",
    ] {
        fs::write(dir.join(relative), "non-executable synthetic fixture")?;
    }
    fs::write(
        tools.join("active.json"),
        json!({"version":VERSION}).to_string(),
    )?;
    fs::write(
        dir.join("codex-package.json"),
        json!({"version":VERSION,"layoutVersion":1,"target":TARGET,"entrypoint":"bin/codex.exe"})
            .to_string(),
    )?;
    Ok(dir)
}

#[cfg(all(test, windows, target_arch = "x86_64"))]
#[test]
fn managed_runtime_needs_an_explicit_profile_and_complete_marker()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::provider_hydration::managed_codex_runtime;
    let home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("managed-fixture-{}", crate::random_hex(12)));
    let profile = home.join("userdata/providers/codex/codex/shadow");
    fs::create_dir_all(&profile)?;
    let dir = write_test_package(&home)?;
    let mut settings = json!({"providerInstances":{"codex":{"driver":"codex","enabled":true,"config":{"setupMode":"managed"}}}});
    assert!(managed_codex_runtime(&home, &settings).is_none());
    fs::write(
        dir.join(".install-complete.json"),
        json!({"version":VERSION,"target":TARGET,"sha256":SHA}).to_string(),
    )?;
    assert!(managed_codex_runtime(&home, &settings).is_none());
    fs::write(profile.join("auth.json"), "{}")?;
    assert!(managed_codex_runtime(&home, &settings).is_none());
    fs::write(
        profile.join("auth.json"),
        json!({"tokens":{"access_token":"synthetic-fixture"}}).to_string(),
    )?;
    assert_eq!(
        managed_codex_runtime(&home, &settings),
        Some((dir.join("bin/codex.exe"), profile))
    );
    settings["providerInstances"]["codex"]["enabled"] = json!(false);
    assert!(managed_codex_runtime(&home, &settings).is_none());
    assert!(managed_codex_runtime(&home, &json!({})).is_none());
    fs::remove_dir_all(home)?;
    Ok(())
}

impl Installation {
    pub(super) fn new(home: &Path) -> Self {
        Self {
            root: home.join("tools/codex"),
            state: watch::channel(idle(home)).0,
            active: Mutex::new(None),
        }
    }
    pub(super) fn cancel(&self, id: &str) -> Result<Value> {
        let guard = self.active.lock();
        let (_, cancel) = guard
            .as_ref()
            .filter(|(key, _)| key == id)
            .ok_or_else(|| bad("Unknown installation operation."))?;
        cancel.cancel();
        Ok(self.state.borrow().clone())
    }
    pub(super) fn remove(&self) -> Result<Value> {
        let guard = self.active.lock();
        if guard.is_some() {
            return Err(bad("Installation in progress."));
        }
        let home = self.root.parent().and_then(Path::parent).ok_or_else(fail)?;
        executable(home).ok_or_else(fail)?;
        let dir = self.root.join(VERSION);
        let real = dir.canonicalize().map_err(|_| fail())?;
        if real.parent() != Some(self.root.canonicalize().map_err(|_| fail())?.as_path()) {
            return Err(denied());
        }
        ManagedSkills::Codex
            .detach_all(home)
            .map_err(|_| unavailable("Could not detach managed Codex skills."))?;
        fs::remove_dir_all(&real).map_err(|_| fail())?;
        fs::remove_file(self.root.join("active.json")).map_err(|_| fail())?;
        let result = idle(home);
        self.state.send_replace(result.clone());
        Ok(result)
    }
    pub(super) fn start(
        self: &Arc<Self>,
        settings: Arc<SettingsStore>,
        config: broadcast::Sender<Value>,
        shell: Arc<crate::ws_rpc_shell_store::ShellStore>,
    ) -> Result<(Value, watch::Receiver<Value>)> {
        if !cfg!(all(windows, target_arch = "x86_64")) {
            return Err(unavailable("Managed release unavailable on this platform."));
        }
        let mut active = self.active.lock();
        if active.is_some() {
            return Err(bad("Installation already running."));
        }
        let id = crate::random_hex(16);
        let token = CancellationToken::new();
        *active = Some((id.clone(), token.clone()));
        let mut initial = self.state.borrow().clone();
        initial["operationId"] = json!(id);
        initial["phase"] = json!("downloading");
        initial["downloadedBytes"] = json!(0);
        initial["message"] = Value::Null;
        self.state.send_replace(initial.clone());
        let rx = self.state.subscribe();
        let job = self.clone();
        tokio::spawn(async move {
            let stage = job.root.join(format!(".stage-{id}"));
            let result = tokio::select! {
                biased;
                _=token.cancelled()=>Err(bad("cancelled")),
                result=tokio::time::timeout(Duration::from_secs(600),job.prepare(&stage))=>result.unwrap_or_else(|_|Err(fail()))
            };
            {
                let mut guard = job.active.lock();
                let cancelled = token.is_cancelled();
                let installed = !cancelled && result.is_ok() && job.activate(&stage).is_ok();
                job.state.send_modify(|v| {
                    v["phase"] = json!(if installed {
                        "succeeded"
                    } else if cancelled {
                        "cancelled"
                    } else {
                        "failed"
                    });
                    if installed {
                        v["installedVersion"] = json!(VERSION);
                        v["source"] = json!("managed");
                        v["executablePath"] = json!(job.root.join(VERSION).join("bin/codex.exe"));
                        v["canRemove"] = json!(true);
                    } else if !cancelled {
                        v["message"] = json!("Codex installation or verification failed.");
                    }
                });
                *guard = None;
            }
            if let (Ok(actual), Ok(root)) = (stage.canonicalize(), job.root.canonicalize())
                && actual.parent() == Some(root.as_path())
                && actual.file_name() == stage.file_name()
                && plain(&stage, true)
            {
                let _ = tokio::fs::remove_dir_all(actual).await;
            }
            if let Some(home) = job.root.parent().and_then(Path::parent) {
                shell.refresh_providers_from_settings(&settings.snapshot());
                let _=config.send(json!({"version":1,"type":"providerStatuses","payload":snapshot(home,&settings)}));
            }
        });
        Ok((initial, rx))
    }
    fn activate(&self, stage: &Path) -> Result<()> {
        if stage.join("runtime").exists() {
            fs::rename(stage.join("runtime"), self.root.join(VERSION)).map_err(|_| fail())?;
        }
        completed(&self.root)?;
        fs::write(
            stage.join("active.json"),
            json!({"version":VERSION}).to_string(),
        )
        .map_err(|_| fail())?;
        fs::rename(stage.join("active.json"), self.root.join("active.json")).map_err(|_| fail())
    }
    async fn prepare(&self, stage: &Path) -> Result<()> {
        for d in [self.root.parent().ok_or_else(fail)?, &self.root] {
            if !d.exists() {
                fs::create_dir(d).map_err(|_| fail())?;
            }
            if !plain(d, true) {
                return Err(denied());
            }
        }
        fs::create_dir(stage).map_err(|_| fail())?;
        if self.root.join(VERSION).exists() {
            self.state.send_modify(|v| v["phase"] = json!("verifying"));
            return verify(&completed(&self.root)?).await;
        }
        let archive = stage.join("package.tar.gz");
        let mut out = tokio::fs::File::create_new(&archive)
            .await
            .map_err(|_| fail())?;
        let mut response = reqwest::get(URL)
            .await
            .map_err(|_| fail())?
            .error_for_status()
            .map_err(|_| fail())?;
        let mut hash = Sha256::new();
        let mut size = 0u64;
        while let Some(chunk) = response.chunk().await.map_err(|_| fail())? {
            let before = size;
            size += chunk.len() as u64;
            if size > SIZE {
                return Err(fail());
            }
            hash.update(&chunk);
            out.write_all(&chunk).await.map_err(|_| fail())?;
            if before / 524288 != size / 524288 || size == SIZE {
                self.state
                    .send_modify(|v| v["downloadedBytes"] = json!(size));
            }
        }
        out.flush().await.map_err(|_| fail())?;
        drop(out);
        if size != SIZE || format!("{:x}", hash.finalize()) != SHA {
            return Err(fail());
        }
        self.state.send_modify(|v| v["phase"] = json!("extracting"));
        let tar = tar_executable()?;
        let runtime = stage.join("runtime");
        fs::create_dir(&runtime).map_err(|_| fail())?;
        // Single tar pass after SHA-256 verification, followed by strict no-symlink tree validation.
        command(&tar, stage, &["-xzf", "package.tar.gz", "-C", "runtime"]).await?;
        validate_extracted_tree(&runtime)?;
        self.state.send_modify(|v| v["phase"] = json!("verifying"));
        verify(&package(&runtime)?).await?;
        fs::write(
            runtime.join(".install-complete.json"),
            json!({"version":VERSION,"target":TARGET,"sha256":SHA}).to_string(),
        )
        .map_err(|_| fail())
    }
}
fn tar_executable() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        Ok(
            PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(fail)?)
                .join("System32/tar.exe"),
        )
    }
    #[cfg(not(windows))]
    {
        Ok(PathBuf::from("tar"))
    }
}

fn is_safe_entry_path(path: &str) -> bool {
    !path.contains(['\\', ':', '\0'])
        && path
            .trim_end_matches('/')
            .split('/')
            .all(|p| !p.is_empty() && !p.ends_with([' ', '.']))
}

fn validate_extracted_tree(runtime: &Path) -> Result<()> {
    let canonical_root = runtime.canonicalize().map_err(|_| fail())?;
    let mut stack = vec![runtime.to_path_buf()];
    let mut count = 0usize;
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|_| fail())? {
            let entry = entry.map_err(|_| fail())?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|_| fail())?;
            let is_dir = meta.is_dir();
            if !plain(&path, is_dir) {
                return Err(fail());
            }
            let rel = path.strip_prefix(runtime).map_err(|_| fail())?;
            let rel_posix = rel.to_string_lossy().replace('\\', "/");
            if !is_safe_entry_path(&rel_posix) {
                return Err(fail());
            }
            if !path
                .canonicalize()
                .map_err(|_| fail())?
                .starts_with(&canonical_root)
            {
                return Err(fail());
            }
            count += 1;
            if count > 10_000 {
                return Err(fail());
            }
            if is_dir {
                stack.push(path);
            }
        }
    }
    if count == 0 {
        return Err(fail());
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn safe_archive(entries: &str, types: &str) -> bool {
    let count = entries.lines().count();
    (1..=10000).contains(&count)
        && count == types.lines().count()
        && types.lines().all(|s| s.starts_with(['-', 'd']))
        && entries.lines().all(is_safe_entry_path)
}
async fn command(binary: &Path, dir: &Path, args: &[&str]) -> Result<String> {
    let output = coop_process_guard::silent_tokio_command(binary)
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|_| fail())?;
    if !output.status.success() {
        return Err(fail());
    }
    String::from_utf8(output.stdout).map_err(|_| fail())
}
async fn verify(path: &Path) -> Result<()> {
    let version = command(path, path.parent().ok_or_else(fail)?, &["--version"]).await?;
    if !version.split_whitespace().any(|w| w == VERSION) {
        return Err(fail());
    }
    Ok(())
}
