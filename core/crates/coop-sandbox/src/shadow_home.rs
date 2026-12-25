//! Shadow home synchronization (`shadowHomeSync.ts` + `CodexHomeLayout.ts`):
//! manifest versioning, transient/DB filters, Windows junctions & mirror fallback, healing, and TOML sanitization.

#[path = "shadow_home_sync.rs"]
mod sync;
#[path = "shadow_home_toml.rs"]
mod toml_sanitize;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::SandboxError;
use crate::fs_util::{is_symlink_or_reparse_point, remove_entry_without_following};

pub use sync::ShadowHomeSynchronizer;
pub use toml_sanitize::sanitize_codex_config_toml;

pub const SHADOW_MANIFEST_FILE: &str = ".coop-shadow-manifest.json";
pub const SHADOW_MANIFEST_VERSION: u32 = 1;

pub const KNOWN_SHARED_DIRECTORIES: &[&str] = &[
    "sessions",
    "archived_sessions",
    "sqlite",
    "shell_snapshots",
    "worktrees",
    "skills",
    "plugins",
    "cache",
    "logs",
    "mcp-oauth-locks",
    "thread-writer-locks",
];

pub const PRIVATE_ENTRY_NAMES: &[&str] = &["auth.json", "auth.lock", "models_cache.json"];
pub const SHADOW_LOCAL_ENTRY_NAMES: &[&str] = &["log", "memories", "tmp", ".DS_Store"];
pub const REPLACEABLE_SHARED_RUNTIME_ENTRIES: &[&str] = &[
    "mcp-oauth-locks",
    "thread-writer-locks",
    ".sqlite-maintenance.lock",
];

const TRANSIENT_EXACT_NAMES: &[&str] = &["lock", ".claude.json.lock", ".ds_store", "thumbs.db"];
const TRANSIENT_SUFFIXES: &[&str] = &[
    ".sqlite-shm",
    ".sqlite-wal",
    ".sqlite-journal",
    ".sqlite3-shm",
    ".sqlite3-wal",
    ".sqlite3-journal",
    ".db-shm",
    ".db-wal",
    ".db-journal",
    ".sqlite.lock",
    ".pid",
    ".sock",
];
const DATABASE_SIDECAR_SUFFIXES: &[&str] = &["-shm", "-wal", "-journal"];

pub fn is_shadow_transient_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if TRANSIENT_EXACT_NAMES.contains(&lower.as_str())
        || TRANSIENT_SUFFIXES.iter().any(|suffix| lower.ends_with(suffix))
    {
        return true;
    }
    if let Some(prefix) = lower.strip_suffix(".tmp")
        && !prefix.is_empty()
    {
        return true;
    }
    if let Some((prefix, suffix)) = lower.split_once(".tmp.")
        && !prefix.is_empty()
        && !suffix.is_empty()
    {
        return true;
    }
    false
}

pub fn is_shadow_local_database_entry(name: &str) -> bool {
    if is_shadow_transient_entry(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".sqlite") || lower.ends_with(".sqlite3") || lower.ends_with(".db")
}

pub fn is_shadow_unlinkable_entry(name: &str) -> bool {
    name == SHADOW_MANIFEST_FILE
        || is_shadow_transient_entry(name)
        || is_shadow_local_database_entry(name)
}

pub fn is_safe_manifest_entry_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowFileStamp {
    pub mtime_ms: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowManifest {
    pub version: u32,
    pub entries: BTreeMap<String, ShadowFileStamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowLinkKind {
    Directory,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowLinkResult {
    Linked,
    Mirrored { stamp: ShadowFileStamp },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowMirrorRefresh {
    SourceMissing,
    Unchanged,
    Updated { stamp: ShadowFileStamp },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HealReport {
    pub unlinked_transient: Vec<String>,
    pub healed_databases: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShadowSyncReport {
    pub linked: Vec<String>,
    pub mirrored: Vec<String>,
    pub deferred: Vec<String>,
    pub stale_mirrors_removed: Vec<String>,
    pub heal: HealReport,
    pub config_synced: bool,
}

fn is_permission_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_ACCESS_DENIED (5), ERROR_PRIVILEGE_NOT_HELD (1314)
        matches!(err.raw_os_error(), Some(5 | 1314))
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn read_shadow_manifest(shadow_home: &Path) -> BTreeMap<String, ShadowFileStamp> {
    let manifest_path = shadow_home.join(SHADOW_MANIFEST_FILE);
    let Ok(text) = fs::read_to_string(manifest_path) else {
        return BTreeMap::new();
    };
    let Ok(parsed) = serde_json::from_str::<ShadowManifest>(&text) else {
        return BTreeMap::new();
    };
    if parsed.version != SHADOW_MANIFEST_VERSION {
        return BTreeMap::new();
    }
    parsed
        .entries
        .into_iter()
        .filter(|(k, _)| is_safe_manifest_entry_name(k))
        .collect()
}

pub fn write_shadow_manifest(
    shadow_home: &Path,
    entries: &BTreeMap<String, ShadowFileStamp>,
) -> Result<(), SandboxError> {
    for name in entries.keys() {
        if !is_safe_manifest_entry_name(name) {
            return Err(SandboxError::ShadowHomeInvalidEntryName {
                entry_name: name.clone(),
            });
        }
    }
    let manifest_path = shadow_home.join(SHADOW_MANIFEST_FILE);
    let temp_path = shadow_home.join(format!("{SHADOW_MANIFEST_FILE}.coop-tmp"));
    let payload = serde_json::to_string(&ShadowManifest {
        version: SHADOW_MANIFEST_VERSION,
        entries: entries.clone(),
    })?;
    fs::write(&temp_path, payload).map_err(|source| SandboxError::Io {
        operation: "write",
        path: temp_path.clone(),
        source,
    })?;
    if let Err(source) = fs::rename(&temp_path, &manifest_path) {
        let _ = fs::remove_file(&temp_path);
        return Err(SandboxError::Io {
            operation: "rename",
            path: manifest_path,
            source,
        });
    }
    Ok(())
}

pub fn stat_shadow_source(source: &Path) -> Result<ShadowFileStamp, SandboxError> {
    let meta = fs::metadata(source).map_err(|err| SandboxError::Io {
        operation: "stat",
        path: source.to_path_buf(),
        source: err,
    })?;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    Ok(ShadowFileStamp {
        mtime_ms,
        size: meta.len(),
    })
}

pub fn resolve_shadow_link_kind(target: &Path, fallback: ShadowLinkKind) -> ShadowLinkKind {
    match fs::metadata(target) {
        Ok(meta) if meta.is_dir() => ShadowLinkKind::Directory,
        Ok(_) => ShadowLinkKind::File,
        Err(_) => fallback,
    }
}

pub fn mirror_shadow_file(source: &Path, link: &Path) -> Result<ShadowFileStamp, SandboxError> {
    let stamp = stat_shadow_source(source)?;
    let mut temp_os = link.as_os_str().to_os_string();
    temp_os.push(".coop-tmp");
    let temp_path = PathBuf::from(temp_os);
    fs::copy(source, &temp_path).map_err(|err| SandboxError::Io {
        operation: "copy_file",
        path: temp_path.clone(),
        source: err,
    })?;
    if let Err(err) = fs::rename(&temp_path, link) {
        let _ = fs::remove_file(&temp_path);
        return Err(SandboxError::Io {
            operation: "rename",
            path: link.to_path_buf(),
            source: err,
        });
    }
    Ok(stamp)
}

#[cfg(windows)]
#[path = "shadow_home_junction.rs"]
mod junction;
#[cfg(windows)]
use junction::create_directory_link;

#[cfg(unix)]
fn create_directory_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
#[test]
fn junction_preserves_literal_names_and_allows_a_missing_target() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("shadow-junction-{}", std::process::id()));
    fs::create_dir(&root)?;
    let target = fs::canonicalize(&root)?.join("共享 %OS% & files");
    let link = root.join("shadow");
    create_directory_link(&target, &link)?;
    fs::create_dir(&target)?;
    assert_eq!(fs::canonicalize(fs::read_link(&link)?)?, target);
    fs::write(target.join("marker"), b"original")?;
    assert_eq!(fs::read(link.join("marker"))?, b"original");
    assert!(is_symlink_or_reparse_point(&fs::symlink_metadata(&link)?));
    assert!(create_directory_link(&root, &link).is_err());
    remove_entry_without_following(&link)?;
    assert_eq!(fs::read(target.join("marker"))?, b"original");
    fs::remove_dir_all(root)
}

#[cfg(windows)]
fn create_file_symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(unix)]
fn create_file_symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

pub fn create_shadow_link(
    target: &Path,
    link: &Path,
    kind: ShadowLinkKind,
) -> Result<ShadowLinkResult, SandboxError> {
    if kind == ShadowLinkKind::Directory {
        create_directory_link(target, link).map_err(|source| SandboxError::Io {
            operation: "symlink_dir",
            path: link.to_path_buf(),
            source,
        })?;
        return Ok(ShadowLinkResult::Linked);
    }
    match create_file_symlink(target, link) {
        Ok(()) => Ok(ShadowLinkResult::Linked),
        Err(err) if is_permission_error(&err) => {
            let stamp = mirror_shadow_file(target, link)?;
            Ok(ShadowLinkResult::Mirrored { stamp })
        }
        Err(source) => Err(SandboxError::Io {
            operation: "symlink_file",
            path: link.to_path_buf(),
            source,
        }),
    }
}

pub fn refresh_shadow_mirror(
    source: &Path,
    link: &Path,
    recorded: ShadowFileStamp,
) -> Result<ShadowMirrorRefresh, SandboxError> {
    let current = match stat_shadow_source(source) {
        Ok(stamp) => stamp,
        Err(SandboxError::Io { source: err, .. }) if err.kind() == io::ErrorKind::NotFound => {
            let _ = remove_entry_without_following(link);
            return Ok(ShadowMirrorRefresh::SourceMissing);
        }
        Err(err) => return Err(err),
    };
    if current == recorded {
        return Ok(ShadowMirrorRefresh::Unchanged);
    }
    let stamp = mirror_shadow_file(source, link)?;
    Ok(ShadowMirrorRefresh::Updated { stamp })
}

pub fn heal_shadow_local_entries(shared_home: &Path, shadow_home: &Path) -> HealReport {
    let mut report = HealReport::default();
    let entries = match fs::read_dir(shadow_home) {
        Ok(rd) => rd,
        Err(err) => {
            report.warnings.push(format!(
                "could not read shadow home '{}': {err}",
                shadow_home.display()
            ));
            return report;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_shadow_unlinkable_entry(&name) {
            continue;
        }
        let entry_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        if !is_symlink_or_reparse_point(&meta) {
            continue;
        }
        if !is_shadow_local_database_entry(&name) {
            match remove_entry_without_following(&entry_path) {
                Ok(()) => report.unlinked_transient.push(name),
                Err(err) => report
                    .warnings
                    .push(format!("failed to unlink transient '{}': {err}", name)),
            }
            continue;
        }
        if let Err(err) = remove_entry_without_following(&entry_path) {
            report
                .warnings
                .push(format!("failed to unlink shared database '{}': {err}", name));
            continue;
        }
        for suffix in DATABASE_SIDECAR_SUFFIXES {
            let sidecar = shadow_home.join(format!("{name}{suffix}"));
            let _ = remove_entry_without_following(&sidecar);
        }
        let source = shared_home.join(&name);
        if source.exists() {
            match mirror_shadow_file(&source, &entry_path) {
                Ok(_) => report.healed_databases.push(name),
                Err(err) => report
                    .warnings
                    .push(format!("failed to seed private database '{}': {err}", name)),
            }
        } else {
            report.healed_databases.push(name);
        }
    }
    report
}
