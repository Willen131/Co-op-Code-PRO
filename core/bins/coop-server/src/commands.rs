//! Implement pair, doctor, service and bootstrap descriptor I/O.
//! Acquire state ownership before opening a standalone kernel.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use coop_server_gateway::{AuthService, unix_now_secs};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::owner_lock::{OwnerLockError, SqliteOwnerLock};
use coop_sqlite::{SqliteError, SqliteKernel, SqlitePragmas};
use serde::Serialize;

use crate::cli::{
    BootstrapEnvelope, BootstrapFd, DoctorOptions, PairOptions, ServiceAction, ServiceOptions,
    db_path_for, format_http_origin, render_systemd_user_unit, render_windows_schtasks_xml,
    secrets_dir_for, service_action_commands, service_unit_path,
};

#[derive(Debug, thiserror::Error)]
pub enum ServerCliError {
    #[error("state directory is already owned by another running server")]
    StateDirOwned,
    #[error("bootstrap error: {reason}")]
    Bootstrap { reason: String },
    #[error("sqlite error: {0}")]
    Sqlite(#[from] SqliteError),
    #[error("gateway error: {reason}")]
    Gateway { reason: String },
    #[error("runtime error: {reason}")]
    Runtime { reason: String },
    #[error("io error during {op}: {source}")]
    Io {
        op: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

fn io_err(op: &'static str, source: io::Error) -> ServerCliError {
    ServerCliError::Io { op, source }
}

pub fn map_sqlite_open_error(err: SqliteError) -> ServerCliError {
    match err {
        SqliteError::ServerOwnsDatabase { .. } => ServerCliError::StateDirOwned,
        other => ServerCliError::Sqlite(other),
    }
}

pub fn ensure_parent_dir(path: &Path) -> Result<(), ServerCliError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| io_err("create parent directory", err))?;
    }
    Ok(())
}

pub(crate) fn unix_now_secs_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| String::from("unknown"));
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        let _ = writeln!(io::stderr(), "coop-server panic at {loc}: {msg}");
    }));
}

pub(crate) fn resolve_static_assets_dir(
    explicit: Option<&Path>,
    exe_path: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = explicit
        && !dir.as_os_str().is_empty()
    {
        return Some(dir.to_path_buf());
    }
    let exe_dir = exe_path?.parent()?;
    let candidate = exe_dir.join("resources").join("web");
    candidate.is_dir().then_some(candidate)
}

pub fn read_bootstrap_from_reader<R: BufRead>(
    reader: &mut R,
    source_name: &'static str,
) -> Result<Option<BootstrapEnvelope>, ServerCliError> {
    let mut line = String::new();
    let bytes = reader
        .read_line(&mut line)
        .map_err(|err| io_err(source_name, err))?;
    if bytes == 0 {
        return Ok(None);
    }
    BootstrapEnvelope::parse_ndjson_line(&line)
        .map(Some)
        .map_err(|reason| ServerCliError::Bootstrap { reason })
}

fn read_bootstrap_from_env() -> Result<Option<BootstrapEnvelope>, ServerCliError> {
    let Some(raw) = std::env::var_os("COOP_BOOTSTRAP_JSON") else {
        return Ok(None);
    };
    let text = raw.to_str().ok_or_else(|| ServerCliError::Bootstrap {
        reason: String::from("COOP_BOOTSTRAP_JSON contains non-UTF-8 data"),
    })?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    BootstrapEnvelope::parse_ndjson_line(text)
        .map(Some)
        .map_err(|reason| ServerCliError::Bootstrap { reason })
}

pub fn read_bootstrap_descriptor(fd: BootstrapFd) -> Result<BootstrapEnvelope, ServerCliError> {
    match fd {
        BootstrapFd::Stdin => {
            let stdin = io::stdin();
            let mut reader = BufReader::new(stdin.lock());
            if let Some(env) = read_bootstrap_from_reader(&mut reader, "read bootstrap stdin")? {
                return Ok(env);
            }
            if let Some(env) = read_bootstrap_from_env()? {
                return Ok(env);
            }
            Err(ServerCliError::Bootstrap {
                reason: String::from(
                    "stdin closed before bootstrap JSON arrived and COOP_BOOTSTRAP_JSON is unset",
                ),
            })
        }
        BootstrapFd::Fd3 => read_bootstrap_fd3(),
    }
}

#[cfg(unix)]
fn read_bootstrap_fd3() -> Result<BootstrapEnvelope, ServerCliError> {
    match File::open("/dev/fd/3") {
        Ok(file) => {
            let mut reader = BufReader::new(file);
            if let Some(env) = read_bootstrap_from_reader(&mut reader, "read bootstrap fd 3")? {
                return Ok(env);
            }
            if let Some(env) = read_bootstrap_from_env()? {
                return Ok(env);
            }
            Err(ServerCliError::Bootstrap {
                reason: String::from("bootstrap fd 3 closed before JSON arrived"),
            })
        }
        Err(err) => {
            if let Some(env) = read_bootstrap_from_env()? {
                return Ok(env);
            }
            Err(ServerCliError::Bootstrap {
                reason: format!("failed to open bootstrap fd 3 (/dev/fd/3): {err}"),
            })
        }
    }
}

#[cfg(not(unix))]
fn read_bootstrap_fd3() -> Result<BootstrapEnvelope, ServerCliError> {
    if let Some(env) = read_bootstrap_from_env()? {
        return Ok(env);
    }
    Err(ServerCliError::Bootstrap {
        reason: String::from(
            "fd 3 bootstrap descriptor is unavailable on this platform; use --bootstrap-fd 0 or COOP_BOOTSTRAP_JSON",
        ),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairOutput {
    pub id: String,
    pub credential: String,
    pub pairing_url: String,
    pub expires_at: i64,
    pub scopes: Vec<String>,
}

pub(crate) fn acquire_owner(home: &Path) -> Result<SqliteOwnerLock, ServerCliError> {
    SqliteOwnerLock::acquire(&home.join("userdata")).map_err(|error| match error {
        OwnerLockError::AlreadyOwned { .. } => ServerCliError::StateDirOwned,
        other => ServerCliError::Runtime { reason: other.to_string() },
    })
}

pub fn run_pair(opts: &PairOptions) -> Result<PairOutput, ServerCliError> {
    let db_path = db_path_for(&opts.home_dir);
    let _owner = acquire_owner(&opts.home_dir)?;
    let sqlite = Arc::new(SqliteKernel::open(&db_path).map_err(map_sqlite_open_error)?);
    let secrets = Arc::new(
        ServerSecretStore::new(secrets_dir_for(&opts.home_dir))
            .map_err(|err| ServerCliError::Runtime { reason: err.to_string() })?,
    );
    let auth = AuthService::new(Arc::clone(&sqlite), secrets, "coop_session", None, None)
        .map_err(|err| ServerCliError::Gateway { reason: err.to_string() })?;
    let now = unix_now_secs();
    let result = auth
        .create_pairing_credential(
            "paired-client",
            &opts.scopes,
            opts.ttl_secs,
            opts.label.as_deref(),
            now,
        )
        .map_err(|err| ServerCliError::Gateway { reason: err.to_string() });
    let shutdown_res = sqlite.shutdown();
    let (id, credential) = result?;
    shutdown_res?;
    let origin = format_http_origin(&opts.host, opts.port);
    let pairing_url = format!("{origin}/#token={credential}");
    Ok(PairOutput {
        id,
        credential,
        pairing_url,
        expires_at: now + opts.ttl_secs,
        scopes: opts.scopes.clone(),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorReport {
    pub db_path: String,
    pub exists: bool,
    pub lock_held_by_other: bool,
    pub database_bytes: u64,
    pub wal_bytes: u64,
    pub shm_bytes: u64,
    pub page_size: u64,
    pub page_count: u64,
    pub freelist_count: u64,
    pub reclaimable_bytes: u64,
    pub integrity_ok: bool,
    pub integrity_rows: Vec<String>,
    pub foreign_key_violations: u64,
    pub vacuumed_pages: u32,
}

fn file_size_or_zero(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_owned();
    os.push(suffix);
    PathBuf::from(os)
}

fn probe_exclusive_lock(db_path: &Path) -> Result<bool, ServerCliError> {
    let lock_path = sidecar_path(db_path, ".rust.lock");
    if !lock_path.try_exists().map_err(|err| io_err("stat db lock", err))? {
        return Ok(false);
    }
    let file = File::options()
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|err| io_err("open db lock", err))?;
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(err)) => Err(io_err("probe db lock", err)),
    }
}

pub fn run_doctor(opts: &DoctorOptions) -> Result<DoctorReport, ServerCliError> {
    let db_path = db_path_for(&opts.home_dir);
    let exists = db_path.try_exists().map_err(|err| io_err("stat db", err))?;
    let mut lock_held_by_other = probe_exclusive_lock(&db_path)?;
    let _owner = if exists && !lock_held_by_other {
        match acquire_owner(&opts.home_dir) {
            Ok(lock) => Some(lock),
            Err(ServerCliError::StateDirOwned) => {
                lock_held_by_other = true;
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let database_bytes = file_size_or_zero(&db_path);
    let wal_bytes = file_size_or_zero(&sidecar_path(&db_path, "-wal"));
    let shm_bytes = file_size_or_zero(&sidecar_path(&db_path, "-shm"));
    if !exists || lock_held_by_other {
        return Ok(DoctorReport {
            db_path: db_path.display().to_string(),
            exists,
            lock_held_by_other,
            database_bytes,
            wal_bytes,
            shm_bytes,
            page_size: 0,
            page_count: 0,
            freelist_count: 0,
            reclaimable_bytes: 0,
            integrity_ok: !lock_held_by_other && !exists,
            integrity_rows: if lock_held_by_other {
                vec![String::from("database locked by another running server")]
            } else {
                vec![String::from("database file does not exist yet")]
            },
            foreign_key_violations: 0,
            vacuumed_pages: 0,
        });
    }
    let sqlite = SqliteKernel::open(&db_path).map_err(map_sqlite_open_error)?;
    let vacuumed_pages = if opts.fix {
        let mode = sqlite.read(|conn|Ok(conn.query_row("PRAGMA auto_vacuum",[],|r|r.get::<_,u32>(0))?))?;
        if mode==0 {
            sqlite.reclaim_database_space()?
        } else {
            sqlite.incremental_vacuum(SqlitePragmas::INCREMENTAL_VACUUM_MAX_PAGES)?
        }
    } else {
        0
    };
    let stats = sqlite.read(|conn| {
        let page_size: u64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let page_count: u64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        let freelist_count: u64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        let mut stmt = conn.prepare("PRAGMA integrity_check")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let fk_violations: u64 =
            conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
        Ok((page_size, page_count, freelist_count, rows, fk_violations))
    });
    let shutdown_res = sqlite.shutdown();
    let (page_size, page_count, freelist_count, integrity_rows, foreign_key_violations) = stats?;
    shutdown_res?;
    let integrity_ok = integrity_rows.as_slice() == ["ok"] && foreign_key_violations == 0;
    Ok(DoctorReport {
        db_path: db_path.display().to_string(),
        exists: true,
        lock_held_by_other: false,
        database_bytes: file_size_or_zero(&db_path),
        wal_bytes: file_size_or_zero(&sidecar_path(&db_path, "-wal")),
        shm_bytes: file_size_or_zero(&sidecar_path(&db_path, "-shm")),
        page_size,
        page_count,
        freelist_count,
        reclaimable_bytes: page_size.saturating_mul(freelist_count),
        integrity_ok,
        integrity_rows,
        foreign_key_violations,
        vacuumed_pages,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceOutput {
    pub action: &'static str,
    pub platform: &'static str,
    pub unit_path: String,
    pub wrote_unit: bool,
    pub dry_run: bool,
    pub commands: Vec<Vec<String>>,
    pub unit_preview: Option<String>,
}

pub fn encode_utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + text.len() * 2);
    out.extend_from_slice(&[0xFF, 0xFE]);
    for code_unit in text.encode_utf16() {
        out.extend_from_slice(&code_unit.to_le_bytes());
    }
    out
}

pub fn run_service(opts: &ServiceOptions) -> Result<ServiceOutput, ServerCliError> {
    let is_windows = cfg!(windows);
    let unit_path = service_unit_path(&opts.home_dir, is_windows);
    let program = match &opts.program_path {
        Some(path) => path.clone(),
        None => std::env::current_exe().map_err(|err| io_err("resolve current executable", err))?,
    };
    let unit_contents = if is_windows {
        render_windows_schtasks_xml(&program, opts)
    } else {
        render_systemd_user_unit(&program, opts)
    };
    let mut wrote_unit = false;
    if opts.action == ServiceAction::Install && !opts.dry_run {
        ensure_parent_dir(&unit_path)?;
        let bytes = if is_windows {
            encode_utf16le_with_bom(&unit_contents)
        } else {
            unit_contents.as_bytes().to_vec()
        };
        fs::write(&unit_path, bytes).map_err(|err| io_err("write service unit", err))?;
        wrote_unit = true;
    }
    let commands = service_action_commands(opts.action, &unit_path, is_windows);
    Ok(ServiceOutput {
        action: opts.action.as_str(),
        platform: if is_windows { "windows" } else { "linux" },
        unit_path: unit_path.display().to_string(),
        wrote_unit,
        dry_run: opts.dry_run,
        commands,
        unit_preview: (opts.action == ServiceAction::Install).then_some(unit_contents),
    })
}
