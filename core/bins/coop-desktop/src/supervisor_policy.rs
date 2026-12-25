//! @layer L4
//! @purpose Owner lock, HMAC readiness/bootstrap proofs, heartbeat state machine & restart policy
//! @invariants Constant-time HMAC verification; single owner per state dir; zero unwrap/expect

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use coop_sqlite::owner_lock::{OwnerLockError, SqliteOwnerLock};
use hmac::{Hmac, Mac};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::{
    BOOTSTRAP_SECRET_BYTES, BOOTSTRAP_TOKEN_WINDOW_SECS, DESKTOP_HOST_SCOPE_FILE,
    DESKTOP_READINESS_HMAC_PREFIX, HEARTBEAT_INTERVAL_SECS, HEARTBEAT_MAX_CONSECUTIVE_MISSES,
    HEARTBEAT_RETRY_SECS, HEARTBEAT_SLEEP_WAKE_JUMP_SECS, HEARTBEAT_TIMEOUT_SECS, HOST_SCOPE_BYTES,
    RESTART_INITIAL_BACKOFF_MS, RESTART_MAX_BACKOFF_MS, RESTART_MAX_CRASHES,
    SERVER_EXIT_CODE_MANAGED_POLICY, SERVER_EXIT_CODE_STATE_DIR_OWNED, SERVER_OWNER_DB_FILE,
    SERVER_RUNTIME_JSON_FILE, SupervisorError, io_err,
};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRuntimeRecord {
    pub pid: u32,
    pub port: u16,
    pub host: String,
    #[serde(default)]
    pub started_at_ms: u64,
}

pub fn generate_random_hex(num_bytes: usize) -> String {
    let mut raw = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut raw);
    let mut hex = String::with_capacity(num_bytes * 2);
    for b in raw {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub fn generate_bootstrap_secret_hex() -> String {
    generate_random_hex(BOOTSTRAP_SECRET_BYTES)
}

pub fn decode_hex(input: &str) -> Result<Vec<u8>, SupervisorError> {
    if input.is_empty() || !input.len().is_multiple_of(2) {
        return Err(SupervisorError::InvalidKey {
            reason: String::from("hex payload must be non-empty with even length"),
        });
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    for &[hi, lo] in input.as_bytes().as_chunks::<2>().0 {
        out.push((hex_nibble(hi)? << 4) | hex_nibble(lo)?);
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Result<u8, SupervisorError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(SupervisorError::InvalidKey {
            reason: String::from("non-hex character in secret"),
        }),
    }
}

pub fn compute_desktop_bootstrap_token(secret_hex: &str, now_secs: u64) -> Result<String, SupervisorError> {
    let key = decode_hex(secret_hex)?;
    let window = now_secs / BOOTSTRAP_TOKEN_WINDOW_SECS;
    compute_hmac_hex(&key, format!("coop-desktop-bootstrap:{window}").as_bytes())
}

pub fn verify_desktop_bootstrap_token(secret_hex: &str, token_hex: &str, now_secs: u64) -> Result<bool, SupervisorError> {
    let key = decode_hex(secret_hex)?;
    let Ok(provided) = decode_hex(token_hex) else { return Ok(false); };
    let center = now_secs / BOOTSTRAP_TOKEN_WINDOW_SECS;
    for window in [center.saturating_sub(1), center, center.saturating_add(1)] {
        if verify_hmac_constant_time(&key, format!("coop-desktop-bootstrap:{window}").as_bytes(), &provided)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn compute_readiness_hmac(secret: &str, challenge: &str) -> Result<String, SupervisorError> {
    if secret.is_empty() {
        return Err(SupervisorError::InvalidKey {
            reason: String::from("readiness secret must be non-empty"),
        });
    }
    compute_hmac_hex(
        secret.as_bytes(),
        format!("{DESKTOP_READINESS_HMAC_PREFIX}{challenge}").as_bytes(),
    )
}

pub fn verify_readiness_hmac(secret: &str, challenge: &str, proof_hex: &str) -> Result<bool, SupervisorError> {
    if secret.is_empty() {
        return Err(SupervisorError::InvalidKey {
            reason: String::from("readiness secret must be non-empty"),
        });
    }
    let Ok(provided) = decode_hex(proof_hex) else { return Ok(false); };
    verify_hmac_constant_time(
        secret.as_bytes(),
        format!("{DESKTOP_READINESS_HMAC_PREFIX}{challenge}").as_bytes(),
        &provided,
    )
}

fn compute_hmac_hex(key: &[u8], message: &[u8]) -> Result<String, SupervisorError> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|_| SupervisorError::InvalidKey { reason: String::from("HMAC key rejected") })?;
    mac.update(message);
    let mut out = String::with_capacity(64);
    for b in mac.finalize().into_bytes() {
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn verify_hmac_constant_time(key: &[u8], message: &[u8], provided_mac: &[u8]) -> Result<bool, SupervisorError> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|_| SupervisorError::InvalidKey { reason: String::from("HMAC key rejected") })?;
    mac.update(message);
    Ok(mac.verify_slice(provided_mac).is_ok())
}

#[derive(Debug)]
pub struct ServerOwnerLock {
    _owner: SqliteOwnerLock,
    owner_db_path: PathBuf,
    runtime_json_path: PathBuf,
}

impl ServerOwnerLock {
    pub fn acquire(state_dir: &Path) -> Result<Self, SupervisorError> {
        let owner_db_path = state_dir.join(SERVER_OWNER_DB_FILE);
        let runtime_json_path = state_dir.join(SERVER_RUNTIME_JSON_FILE);
        let owner = SqliteOwnerLock::acquire(state_dir).map_err(|err| match err {
            OwnerLockError::AlreadyOwned { .. } => SupervisorError::AlreadyOwned {
                owner: read_runtime_record(&runtime_json_path).ok().flatten(),
            },
            other => io_err("lock server-owner.sqlite", io::Error::other(other)),
        })?;
        Ok(Self { _owner: owner, owner_db_path, runtime_json_path })
    }

    pub fn write_runtime_record(&self, record: &ServerRuntimeRecord) -> Result<(), SupervisorError> {
        // The server may have already published richer metadata for this generation.
        let mut payload = serde_json::to_value(record)?;
        if let Ok(bytes) = fs::read(&self.runtime_json_path)
            && let Ok(serde_json::Value::Object(mut existing)) = serde_json::from_slice(&bytes)
            && existing.get("pid").and_then(serde_json::Value::as_u64) == Some(u64::from(record.pid))
            && let serde_json::Value::Object(fields) = &mut payload
        {
            existing.append(fields);
            *fields = existing;
        }
        let json = serde_json::to_vec_pretty(&payload)?;
        let tmp = self.runtime_json_path.with_extension("json.tmp");
        fs::write(&tmp, &json).map_err(|e| io_err("write runtime temp", e))?;
        if fs::rename(&tmp, &self.runtime_json_path).is_err() {
            fs::write(&self.runtime_json_path, &json).map_err(|e| io_err("write server-runtime.json", e))?;
            let _ = fs::remove_file(&tmp);
        }
        Ok(())
    }

    pub(super) fn clear_if_owned(&self, pid: u32) -> Result<(), SupervisorError> {
        if read_runtime_record(&self.runtime_json_path)?.is_some_and(|record| record.pid == pid) {
            fs::remove_file(&self.runtime_json_path).map_err(|e| io_err("remove runtime record", e))?;
        }
        Ok(())
    }

    pub fn clear_runtime_record(&self) { let _ = fs::remove_file(&self.runtime_json_path); }
    pub fn owner_db_path(&self) -> &Path { &self.owner_db_path }
}

pub fn read_runtime_record(path: &Path) -> Result<Option<ServerRuntimeRecord>, SupervisorError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_err("read server-runtime.json", err)),
    }
}

pub fn load_or_create_host_scope(state_dir: &Path) -> Result<String, SupervisorError> {
    fs::create_dir_all(state_dir).map_err(|e| io_err("create state dir for host scope", e))?;
    let path = state_dir.join(DESKTOP_HOST_SCOPE_FILE);
    if let Ok(existing) = fs::read_to_string(&path)
        && let trimmed = existing.trim()
        && trimmed.len() == HOST_SCOPE_BYTES * 2
        && decode_hex(trimmed).is_ok()
    {
        return Ok(trimmed.to_owned());
    }
    let scope = generate_random_hex(HOST_SCOPE_BYTES);
    fs::write(&path, format!("{scope}\n")).map_err(|e| io_err("write desktop-host-scope", e))?;
    Ok(scope)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeartbeatConfig {
    pub interval_secs: u64,
    pub retry_secs: u64,
    pub timeout_secs: u64,
    pub max_consecutive_misses: u32,
    pub sleep_wake_jump_secs: u64,
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            interval_secs: HEARTBEAT_INTERVAL_SECS,
            retry_secs: HEARTBEAT_RETRY_SECS,
            timeout_secs: HEARTBEAT_TIMEOUT_SECS,
            max_consecutive_misses: HEARTBEAT_MAX_CONSECUTIVE_MISSES,
            sleep_wake_jump_secs: HEARTBEAT_SLEEP_WAKE_JUMP_SECS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeartbeatOutcome { Healthy, SleepWakeReset, Missed { consecutive: u32 }, Hung { consecutive: u32 } }

#[derive(Debug, Clone)]
pub struct HeartbeatMonitor {
    config: HeartbeatConfig,
    consecutive_misses: u32,
}

impl HeartbeatMonitor {
    pub const fn new(config: HeartbeatConfig) -> Self { Self { config, consecutive_misses: 0 } }
    pub fn reset(&mut self) { self.consecutive_misses = 0; }
    pub const fn consecutive_misses(&self) -> u32 { self.consecutive_misses }
    pub const fn probe_timeout(&self) -> Duration { Duration::from_secs(self.config.timeout_secs) }
    pub const fn next_delay(&self) -> Duration {
        Duration::from_secs(if self.consecutive_misses > 0 { self.config.retry_secs } else { self.config.interval_secs })
    }

    pub fn record_tick(&mut self, probe_ok: bool, wall_clock_gap_secs: u64) -> HeartbeatOutcome {
        if wall_clock_gap_secs > self.config.sleep_wake_jump_secs {
            self.consecutive_misses = 0;
            return if probe_ok { HeartbeatOutcome::Healthy } else { HeartbeatOutcome::SleepWakeReset };
        }
        if probe_ok {
            self.consecutive_misses = 0;
            return HeartbeatOutcome::Healthy;
        }
        self.consecutive_misses = self.consecutive_misses.saturating_add(1);
        if self.consecutive_misses >= self.config.max_consecutive_misses {
            HeartbeatOutcome::Hung { consecutive: self.consecutive_misses }
        } else {
            HeartbeatOutcome::Missed { consecutive: self.consecutive_misses }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartDecision { RestartAfter(Duration), StopOwnedByAnotherProcess, StopManagedPolicy, SurfaceStartupFailure }

#[derive(Debug, Clone, Copy, Default)]
pub struct RestartPolicy;

impl RestartPolicy {
    pub fn backoff_for_attempt(attempt: u32) -> Duration {
        let ms = RESTART_INITIAL_BACKOFF_MS.saturating_mul(1u64 << attempt.min(10)).min(RESTART_MAX_BACKOFF_MS);
        Duration::from_millis(ms)
    }

    pub fn classify_exit(exit_code: Option<i32>, consecutive_crashes: u32) -> RestartDecision {
        match exit_code {
            Some(SERVER_EXIT_CODE_STATE_DIR_OWNED | 42) => RestartDecision::StopOwnedByAnotherProcess,
            Some(SERVER_EXIT_CODE_MANAGED_POLICY) => RestartDecision::StopManagedPolicy,
            _ if consecutive_crashes >= RESTART_MAX_CRASHES => RestartDecision::SurfaceStartupFailure,
            _ => RestartDecision::RestartAfter(Self::backoff_for_attempt(consecutive_crashes)),
        }
    }
}
