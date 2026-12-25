//! @layer L3
//! @purpose ServerSecretStore (0o600 atomic write/hardlink, 32-byte signing key) & 1Password CLI batch injector
//! @invariants No encryption at rest; OS 0o600/0o700 ACLs; `op --cache=false` with 45s timeout and temp cleanup
//! @public-surface SERVER_SIGNING_KEY_NAME, SERVER_SIGNING_KEY_BYTES, OP_COMMAND_TIMEOUT_SECS, ServerSecretStore, OpCommandOutput, OpCommandRunner, TokioOpCommandRunner, OnePasswordSecretInjector, is_op_reference

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use coop_primitives::SecretBytes;
use parking_lot::Mutex;
use rand::RngCore as _;

use crate::RuntimeError;

pub const SERVER_SIGNING_KEY_NAME: &str = "server-signing-key";
pub const SERVER_SIGNING_KEY_BYTES: usize = 32;
pub const OP_COMMAND_TIMEOUT_SECS: u64 = 45;

/// Strict secret filename validation matching `/^[A-Za-z0-9._-]+$/` excluding `.` and `..`.
pub fn validate_secret_name(name: &str) -> Result<(), RuntimeError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(RuntimeError::Secret {
            reason: format!("invalid secret name `{name}`"),
        });
    }
    Ok(())
}

/// Checks whether a string is a 1Password CLI reference (`op://vault/item/field`).
pub fn is_op_reference(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("op://") else {
        return false;
    };
    let mut segments = rest.split('/').filter(|s| !s.is_empty());
    segments.next().is_some() && segments.next().is_some() && segments.next().is_some()
}

/// Filesystem-backed raw secret store using 0o700 directory and 0o600 atomic files.
pub struct ServerSecretStore {
    dir: PathBuf,
    init_lock: Mutex<()>,
}

impl ServerSecretStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self, RuntimeError> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|err| secret_io("create secrets dir", err))?;
        apply_dir_mode_0700(&dir)?;
        Ok(Self {
            dir,
            init_lock: Mutex::new(()),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn secret_path(&self, name: &str) -> Result<PathBuf, RuntimeError> {
        validate_secret_name(name)?;
        Ok(self.dir.join(format!("{name}.bin")))
    }

    /// Reads raw bytes if present, returning `Ok(None)` when the file does not exist.
    pub fn get(&self, name: &str) -> Result<Option<SecretBytes>, RuntimeError> {
        let path = self.secret_path(name)?;
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(SecretBytes::from(bytes))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(secret_io("read secret", err)),
        }
    }

    /// Atomically writes `<name>.bin` via temp file (`0o600`) -> `sync_all` -> `rename`.
    pub fn set(&self, name: &str, value: &[u8]) -> Result<(), RuntimeError> {
        let target = self.secret_path(name)?;
        let temp = self.write_temp_file(&target, value)?;
        let rename_res = replace_file_atomic(&temp, &target);
        if let Err(err) = rename_res {
            let _ = fs::remove_file(&temp);
            return Err(secret_io("rename secret", err));
        }
        apply_file_mode_0600(&target)?;
        Ok(())
    }

    /// Atomically creates `<name>.bin` exclusively via temp (`0o600`) + `hard_link`.
    /// Fails with `RuntimeError::SecretAlreadyExists` if target already exists.
    pub fn create(&self, name: &str, value: &[u8]) -> Result<(), RuntimeError> {
        let target = self.secret_path(name)?;
        let temp = self.write_temp_file(&target, value)?;
        let link_res = fs::hard_link(&temp, &target);
        let _ = fs::remove_file(&temp);
        match link_res {
            Ok(()) => {
                apply_file_mode_0600(&target)?;
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                Err(RuntimeError::SecretAlreadyExists {
                    name: name.to_owned(),
                })
            }
            Err(err) => Err(secret_io("hard_link secret", err)),
        }
    }

    /// Reads existing non-empty secret or generates `len` random bytes exclusively.
    /// Repairs legacy 0-byte files under `init_lock`.
    pub fn get_or_create_random(&self, name: &str, len: usize) -> Result<SecretBytes, RuntimeError> {
        if len == 0 {
            return Err(RuntimeError::Secret {
                reason: String::from("random secret length must be positive"),
            });
        }
        let _guard = self.init_lock.lock();
        if let Some(existing) = self.get(name)? {
            if !existing.is_empty() {
                return Ok(existing);
            }
            // Repair legacy 0-byte file atomically.
            let mut buf = vec![0u8; len];
            rand::thread_rng().fill_bytes(&mut buf);
            self.set(name, &buf)?;
            return Ok(SecretBytes::from(buf));
        }
        let mut buf = vec![0u8; len];
        rand::thread_rng().fill_bytes(&mut buf);
        match self.create(name, &buf) {
            Ok(()) => Ok(SecretBytes::from(buf)),
            Err(RuntimeError::SecretAlreadyExists { .. }) => {
                self.get(name)?.ok_or_else(|| RuntimeError::Secret {
                    reason: format!("secret `{name}` disappeared after concurrent create"),
                })
            }
            Err(err) => Err(err),
        }
    }

    /// Bootstraps `server-signing-key.bin` (32 random bytes).
    pub fn bootstrap_signing_key(&self) -> Result<SecretBytes, RuntimeError> {
        self.get_or_create_random(SERVER_SIGNING_KEY_NAME, SERVER_SIGNING_KEY_BYTES)
    }

    /// Deletes `<name>.bin`, returning `true` if removed or `false` if absent.
    pub fn delete(&self, name: &str) -> Result<bool, RuntimeError> {
        let path = self.secret_path(name)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(secret_io("delete secret", err)),
        }
    }

    fn write_temp_file(&self, target: &Path, value: &[u8]) -> Result<PathBuf, RuntimeError> {
        let suffix = random_hex(12);
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("secret");
        let temp = self.dir.join(format!(".{name}.{suffix}.tmp"));
        let mut file = open_new_mode_0600(&temp)?;
        if let Err(err) = file.write_all(value).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&temp);
            return Err(secret_io("write temp secret", err));
        }
        drop(file);
        apply_file_mode_0600(&temp)?;
        Ok(temp)
    }
}

/// Output from a 1Password CLI (`op`) invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpCommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub type BoxOpFuture<'a> =
    Pin<Box<dyn Future<Output = Result<OpCommandOutput, RuntimeError>> + Send + 'a>>;

/// Abstraction over spawning `op --cache=false` for deterministic unit testing.
pub trait OpCommandRunner: Send + Sync {
    fn run<'a>(&'a self, args: &'a [String], timeout: Duration) -> BoxOpFuture<'a>;
}

/// Production runner executing `op` with `tokio::process::Command` and timeout.
#[derive(Debug, Default, Clone)]
pub struct TokioOpCommandRunner {
    binary: String,
}

impl TokioOpCommandRunner {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
        }
    }
}

impl OpCommandRunner for TokioOpCommandRunner {
    fn run<'a>(&'a self, args: &'a [String], timeout: Duration) -> BoxOpFuture<'a> {
        Box::pin(async move {
            let bin = if self.binary.is_empty() {
                "op"
            } else {
                self.binary.as_str()
            };
            let mut cmd = tokio::process::Command::new(bin);
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let fut = cmd.args(args).kill_on_drop(true).output();
            let output = tokio::time::timeout(timeout, fut)
                .await
                .map_err(|_| RuntimeError::Secret {
                    reason: format!("1Password CLI timed out after {}s", timeout.as_secs()),
                })?
                .map_err(|err| secret_io("spawn op", err))?;
            Ok(OpCommandOutput {
                exit_code: output.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        })
    }
}

/// Batch 1Password CLI secret injector (`op --cache=false inject` with sequential `op read` fallback).
pub struct OnePasswordSecretInjector {
    runner: Arc<dyn OpCommandRunner>,
    temp_dir: PathBuf,
    account: Option<String>,
    timeout: Duration,
}

impl OnePasswordSecretInjector {
    pub fn new(temp_dir: impl Into<PathBuf>, account: Option<String>) -> Self {
        Self::with_runner(
            Arc::new(TokioOpCommandRunner::default()),
            temp_dir,
            account,
            Duration::from_secs(OP_COMMAND_TIMEOUT_SECS),
        )
    }

    pub fn with_runner(
        runner: Arc<dyn OpCommandRunner>,
        temp_dir: impl Into<PathBuf>,
        account: Option<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            runner,
            temp_dir: temp_dir.into(),
            account,
            timeout,
        }
    }

    /// Resolves a batch of `op://...` references in a single `op --cache=false inject` call,
    /// falling back to sequential `op --cache=false read --no-newline` if batch inject fails.
    pub async fn resolve_batch(
        &self,
        references: &[String],
    ) -> Result<BTreeMap<String, SecretBytes>, RuntimeError> {
        if references.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut unique: Vec<String> = Vec::with_capacity(references.len());
        for r in references {
            if !is_op_reference(r) {
                return Err(RuntimeError::Secret {
                    reason: format!("invalid 1Password reference `{r}`"),
                });
            }
            if !unique.contains(r) {
                unique.push(r.clone());
            }
        }
        if unique.len() == 1 {
            let val = self.read_single(&unique[0]).await?;
            let mut map = BTreeMap::new();
            map.insert(unique[0].clone(), val);
            return Ok(map);
        }
        if let Ok(resolved) = self.inject_batch(&unique).await {
            return Ok(resolved);
        }
        let mut resolved = BTreeMap::new();
        for reference in unique {
            let val = self.read_single(&reference).await?;
            resolved.insert(reference, val);
        }
        Ok(resolved)
    }

    async fn inject_batch(
        &self,
        refs: &[String],
    ) -> Result<BTreeMap<String, SecretBytes>, RuntimeError> {
        fs::create_dir_all(&self.temp_dir).map_err(|err| secret_io("create op temp dir", err))?;
        let sep = format!("__coop-secret-{}__", random_hex(16));
        let template_path = self.temp_dir.join(format!(".op-inject-{}.tpl", random_hex(12)));
        let _guard = TempFileGuard(template_path.clone());
        let mut body = String::new();
        for (idx, r) in refs.iter().enumerate() {
            if idx > 0 {
                body.push_str(&sep);
            }
            body.push_str("{{ ");
            body.push_str(r);
            body.push_str(" }}");
        }
        let mut file = open_new_mode_0600(&template_path)?;
        file.write_all(body.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|err| secret_io("write op template", err))?;
        drop(file);

        let mut args = vec![String::from("--cache=false"), String::from("inject")];
        if let Some(acct) = self.account.as_deref().filter(|s| !s.is_empty()) {
            args.push(format!("--account={acct}"));
        }
        args.push(String::from("-i"));
        args.push(template_path.to_string_lossy().into_owned());

        let out = self.runner.run(&args, self.timeout).await?;
        if out.exit_code != 0 {
            return Err(RuntimeError::Secret {
                reason: format!("op inject failed (exit {}): {}", out.exit_code, out.stderr.trim()),
            });
        }
        let parts: Vec<&str> = out.stdout.split(&sep).collect();
        if parts.len() != refs.len() {
            return Err(RuntimeError::Secret {
                reason: format!(
                    "op inject returned {} parts for {} references",
                    parts.len(),
                    refs.len()
                ),
            });
        }
        let mut map = BTreeMap::new();
        for (r, value) in refs.iter().zip(parts) {
            if value.is_empty() {
                return Err(RuntimeError::Secret {
                    reason: format!("1Password reference `{r}` resolved to empty value"),
                });
            }
            map.insert(r.clone(), SecretBytes::from_slice(value.as_bytes()));
        }
        Ok(map)
    }

    async fn read_single(&self, reference: &str) -> Result<SecretBytes, RuntimeError> {
        let mut args = vec![
            String::from("--cache=false"),
            String::from("read"),
            String::from("--no-newline"),
        ];
        if let Some(acct) = self.account.as_deref().filter(|s| !s.is_empty()) {
            args.push(format!("--account={acct}"));
        }
        args.push(reference.to_owned());
        let out = self.runner.run(&args, self.timeout).await?;
        if out.exit_code != 0 || out.stdout.is_empty() {
            return Err(RuntimeError::Secret {
                reason: format!(
                    "op read failed for `{reference}` (exit {}): {}",
                    out.exit_code,
                    out.stderr.trim()
                ),
            });
        }
        Ok(SecretBytes::from_slice(out.stdout.as_bytes()))
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn secret_io(op: &str, err: io::Error) -> RuntimeError {
    RuntimeError::Secret {
        reason: format!("{op}: {err}"),
    }
}

fn random_hex(num_bytes: usize) -> String {
    let mut raw = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut raw);
    let mut out = String::with_capacity(num_bytes * 2);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn open_new_mode_0600(path: &Path) -> Result<fs::File, RuntimeError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|err| secret_io("create temp file", err))
}

fn apply_file_mode_0600(path: &Path) -> Result<(), RuntimeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|err| secret_io("chmod 0o600", err))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn apply_dir_mode_0700(path: &Path) -> Result<(), RuntimeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|err| secret_io("chmod 0o700", err))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn replace_file_atomic(temp: &Path, target: &Path) -> io::Result<()> {
    match fs::rename(temp, target) {
        Ok(()) => Ok(()),
        Err(err) if cfg!(windows) && target.exists() => {
            // Windows fs::rename can fail with AlreadyExists/PermissionDenied when replacing.
            let backup = temp.with_extension("old");
            let _ = fs::remove_file(&backup);
            if fs::rename(target, &backup).is_ok() {
                match fs::rename(temp, target) {
                    Ok(()) => {
                        let _ = fs::remove_file(&backup);
                        Ok(())
                    }
                    Err(rename_err) => {
                        let _ = fs::rename(&backup, target);
                        Err(rename_err)
                    }
                }
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}
