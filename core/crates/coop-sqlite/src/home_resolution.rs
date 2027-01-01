//! Share home selection and durable Windows legacy adoption across startup paths.
//! Resolution is read-only. Explicit homes win and adoption never replaces a valid pin.

use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Value, json};

pub use crate::owner_lock::{has_real_user_data, preferred_home};

pub const HOME_POINTER_FILE: &str = "home-pointer.json";
pub const LEGACY_DIR_NAMES: &[&str] = &[
    "CoopCodeOffline",
    "Co-op Code",
    "Co-op Code (Beta)",
    "Co-op Code (Nightly)",
    "CoopCode",
];

#[derive(Debug, Clone, Default)]
pub struct HomeEnvSnapshot {
    pub is_windows: bool,
    pub coop_code_home: Option<PathBuf>,
    pub user_profile: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
}

impl HomeEnvSnapshot {
    pub fn from_process_env() -> Self {
        let var = |key: &str| {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            is_windows: cfg!(windows),
            coop_code_home: var("COOP_CODE_HOME"),
            user_profile: var("USERPROFILE"),
            home: var("HOME"),
            local_app_data: var("LOCALAPPDATA"),
            app_data: var("APPDATA"),
        }
    }

    fn profile(&self) -> Option<&Path> {
        [self.user_profile.as_deref(), self.home.as_deref()]
            .into_iter()
            .flatten()
            .find(|path| absolute_without_parent(path))
    }

    fn legacy_candidates(&self, profile: &Path) -> Vec<PathBuf> {
        let mut candidates = Vec::with_capacity(LEGACY_DIR_NAMES.len() * 2 + 2);
        for name in LEGACY_DIR_NAMES {
            for base in [&self.local_app_data, &self.app_data].into_iter().flatten() {
                candidates.push(base.join(name));
            }
        }
        candidates.push(profile.join(".t3"));
        if let Some(roaming) = &self.app_data {
            candidates.push(roaming.join("t3code-v2"));
        }
        candidates
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeSource {
    EnvVar,
    HomePointer,
    ProDefault,
    LegacyAdopted,
    Fallback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeResolution {
    pub path: PathBuf,
    pub source: HomeSource,
}

pub fn resolve_default_home_dir() -> PathBuf {
    resolve_default_home_dir_from(&HomeEnvSnapshot::from_process_env()).path
}

pub fn resolve_default_home_dir_from(env: &HomeEnvSnapshot) -> HomeResolution {
    if let Some(explicit) = &env.coop_code_home {
        return HomeResolution {
            path: explicit.clone(),
            source: HomeSource::EnvVar,
        };
    }
    let Some(profile) = env.profile() else {
        return fallback(env);
    };
    let pro_home = profile.join(".coop-code");
    if !env.is_windows {
        return HomeResolution {
            path: pro_home,
            source: HomeSource::ProDefault,
        };
    }
    if let Some(pointer) = read_home_pointer(&pro_home) {
        return pointer;
    }
    // Ranking checks each userdata directory and its ancestors before probing.
    let path = preferred_home(&pro_home, env.legacy_candidates(profile));
    let source = if path != pro_home {
        HomeSource::LegacyAdopted
    } else if home_exists(&pro_home).is_err() {
        return fallback(env);
    } else {
        HomeSource::ProDefault
    };
    HomeResolution { path, source }
}

fn fallback(env: &HomeEnvSnapshot) -> HomeResolution {
    let local = env.local_app_data.as_ref().map(|p| p.join("Co-op Code"));
    let temp = std::env::temp_dir().join("coop-code");
    // Never resolve a relative TEMP or LOCALAPPDATA against the caller's project.
    let system_temp = Path::new(if cfg!(windows) { r"C:\Temp" } else { "/tmp" });
    let path = match local
        .into_iter()
        .chain([temp, system_temp.join("coop-code")])
        .chain([system_temp.join(format!("coop-code-{}", std::process::id()))])
        .find(|path| home_exists(path).is_ok())
    {
        Some(path) => path,
        None => {
            tracing::warn!("no usable temporary directory for fallback home");
            let root = if cfg!(windows) { r"C:\" } else { "/" };
            Path::new(root).join(format!("coop-code-{}", std::process::id()))
        }
    };
    HomeResolution {
        path,
        source: HomeSource::Fallback,
    }
}

/// Pin only an automatically selected legacy directory. A concurrent startup may
/// have published a different valid choice while the profile probes were running.
pub fn prepare_default_home_from(env: &HomeEnvSnapshot) -> HomeResolution {
    let selected = resolve_default_home_dir_from(env);
    if selected.source == HomeSource::LegacyAdopted
        && let Some(profile) = env.profile()
    {
        let pro_home = profile.join(".coop-code");
        match pin_home(&pro_home, &selected.path) {
            Ok(Some(winner)) => return winner,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, home = %selected.path.display(), "could not pin legacy home");
            }
        }
    }
    selected
}

fn absolute_without_parent(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

fn linked(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Ok(false) means that a suffix is missing under an otherwise safe prefix.
/// Visit from the root so even a metadata lookup never traverses a known link.
fn directory_exists(path: &Path) -> io::Result<bool> {
    if !absolute_without_parent(path) {
        return Err(invalid("home must be absolute without parent components"));
    }
    // A trailing slash can make lstat follow a directory symlink on Unix.
    let ancestors: Vec<_> = path.components().as_path().ancestors().collect();
    for dir in ancestors.into_iter().rev() {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() && !linked(&meta) => {}
            Ok(_) => return Err(invalid("home path contains a link or non-directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

pub(crate) fn is_real_dir(path: &Path) -> bool {
    matches!(directory_exists(path), Ok(true))
}

// Validate the files that startup will open even if settings alone are enough
// to select this profile. A missing userdata directory is valid for a new home.
pub(crate) fn home_exists(home: &Path) -> io::Result<bool> {
    if !directory_exists(home)? {
        return Ok(false);
    }
    let dir = home.join("userdata");
    if directory_exists(&dir)? {
        for name in [
            "statev2.sqlite",
            "state.sqlite",
            crate::owner_lock::OWNER_DB,
        ] {
            for suffix in ["", "-wal", "-shm", "-journal", ".rust.lock"] {
                regular_file_exists(&dir.join(format!("{name}{suffix}")))?;
            }
        }
        for name in [
            "settings.json",
            "statev2.sqlite.pre-rust.bak",
            "statev2.sqlite.pre-rust.bak.manifest.json",
        ] {
            regular_file_exists(&dir.join(name))?;
        }
    }
    Ok(true)
}

/// Check a legacy asset, including all parent directories, before reading it.
pub fn profile_file_exists(path: &Path) -> io::Result<bool> {
    let path = std::path::absolute(path)?;
    let dir = path.parent().ok_or_else(|| invalid("missing profile directory"))?;
    if !directory_exists(dir)? {
        return Ok(false);
    }
    regular_file_exists(&path)
}

pub(crate) fn regular_file_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !linked(&meta) => Ok(true),
        Ok(_) => Err(invalid("not a regular file or contains a link")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

// Recheck the opened handle too. On Windows opening the reparse point itself
// prevents a swapped leaf from redirecting the pointer read or the file lock.
fn open_regular(path: &Path, lock: bool) -> io::Result<File> {
    let mut options = File::options();
    options.read(true).write(lock).create(lock).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || linked(&meta) {
        return Err(invalid("unsafe pointer file or lock"));
    }
    Ok(file)
}

pub fn read_home_pointer(pro_home: &Path) -> Option<HomeResolution> {
    match load_pointer(pro_home) {
        Ok(pointer) => pointer,
        Err(error) => {
            tracing::warn!(%error, home = %pro_home.display(), "could not read home pointer");
            None
        }
    }
}

// Keep unreadable or unsafe pointer files distinct from malformed contents.
// Only the latter can be replaced during automatic adoption.
fn load_pointer(pro_home: &Path) -> io::Result<Option<HomeResolution>> {
    let path = pro_home.join(HOME_POINTER_FILE);
    if !directory_exists(pro_home)? || !regular_file_exists(&path)? {
        return Ok(None);
    }
    const MAX_BYTES: u64 = 256 * 1024;
    let mut bytes = Vec::new();
    open_regular(&path, false)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        tracing::warn!(pointer = %path.display(), "ignoring oversized home pointer");
        return Ok(None);
    }
    match parse_pointer(pro_home, &bytes) {
        Ok(target) => Ok(Some(HomeResolution {
            path: target,
            source: HomeSource::HomePointer,
        })),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            tracing::warn!(%error, pointer = %path.display(), "ignoring invalid home pointer");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn parse_pointer(pro_home: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if value["mode"]
        .as_str()
        .is_some_and(|mode| mode.eq_ignore_ascii_case("isolated"))
    {
        home_exists(pro_home)?;
        return Ok(pro_home.to_owned());
    }
    let target = value["homeDir"]
        .as_str()
        .map(str::trim)
        .map(PathBuf::from)
        .ok_or_else(|| invalid("missing homeDir"))?;
    if !home_exists(&target)? {
        return Err(invalid("homeDir does not exist"));
    }
    Ok(target)
}

/// Publish the first valid pin. Calling this again leaves a valid pointer intact.
pub fn write_home_pointer_atomic(pro_home: &Path, home_dir: &Path) -> io::Result<()> {
    pin_home(pro_home, home_dir).map(|_| ())
}

fn pin_home(pro_home: &Path, home_dir: &Path) -> io::Result<Option<HomeResolution>> {
    if !home_exists(home_dir)? {
        return Err(invalid("cannot pin an unsafe or missing home"));
    }
    let target = home_dir
        .to_str()
        .ok_or_else(|| invalid("homeDir is not UTF-8"))?;
    if !directory_exists(pro_home)? {
        fs::create_dir_all(pro_home)?;
    }
    if !is_real_dir(pro_home) {
        return Err(invalid("unsafe pointer directory"));
    }
    if let Some(winner) = load_pointer(pro_home)? {
        return Ok(Some(winner));
    }
    // Keep the lock file in place so all processes lock the same file even
    // when the pointer itself is replaced by rename.
    let lock_path = pro_home.join("home-pointer.lock");
    regular_file_exists(&lock_path)?;
    let lock = open_regular(&lock_path, true)?;
    lock.lock()?;
    if let Some(winner) = load_pointer(pro_home)? {
        return Ok(Some(winner));
    }

    let db = Connection::open_in_memory().map_err(io::Error::other)?;
    let (timestamp, nonce): (String, String) = db
        .query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), hex(randomblob(16))",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(io::Error::other)?;
    let payload = json!({ "homeDir": target, "adoptedAt": timestamp }).to_string();
    let tmp = pro_home.join(format!(".{HOME_POINTER_FILE}.{nonce}.tmp"));
    let mut file = File::options().write(true).create_new(true).open(&tmp)?;
    let result = (|| {
        file.write_all(payload.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if !home_exists(home_dir)? || !is_real_dir(pro_home) || !regular_file_exists(&tmp)? {
            return Err(invalid("home or temporary file changed during adoption"));
        }
        if let Some(winner) = load_pointer(pro_home)? {
            return Ok(Some(winner));
        }
        fs::rename(&tmp, pro_home.join(HOME_POINTER_FILE))?;
        Ok(None)
    })();
    if !matches!(result, Ok(None))
        && is_real_dir(pro_home)
        && let Err(error) = fs::remove_file(&tmp)
    {
        tracing::warn!(%error, path = %tmp.display(), "could not remove temporary home pointer");
    }
    result
}
