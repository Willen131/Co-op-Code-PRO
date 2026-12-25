//! Serialized `ShadowHomeSynchronizer` and Codex shadow home materialization.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use coop_primitives::strip_win32_verbatim_prefix;
use parking_lot::Mutex as SyncMutex;
use tokio::sync::Mutex as AsyncMutex;

use crate::SandboxError;
use crate::fs_util::{
    is_symlink_or_reparse_point, lexical_resolve, lstat_optional, remove_entry_without_following,
    resolve_against_cwd,
};
use crate::shadow_home::{
    KNOWN_SHARED_DIRECTORIES, PRIVATE_ENTRY_NAMES, REPLACEABLE_SHARED_RUNTIME_ENTRIES,
    SHADOW_LOCAL_ENTRY_NAMES, ShadowFileStamp, ShadowLinkKind, ShadowLinkResult,
    ShadowMirrorRefresh, ShadowSyncReport, create_shadow_link, heal_shadow_local_entries,
    is_shadow_unlinkable_entry, read_shadow_manifest, refresh_shadow_mirror,
    resolve_shadow_link_kind, sanitize_codex_config_toml, stat_shadow_source,
    write_shadow_manifest,
};

enum LinkState {
    Missing,
    NotLink,
    Link(PathBuf),
}

#[test]
fn sync_config_replaces_linked_temp_without_writing_its_target()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("shadow-config-{}", std::process::id()));
    fs::create_dir(&root)?;
    let shadow = root.join("shadow");
    fs::create_dir(&shadow)?;
    let source = root.join("config.toml");
    let dest = shadow.join("config.toml");
    let temp = shadow.join("config.toml.coop-tmp");
    let victim = root.join("untouched");
    fs::write(&source, "model = \"test\"\n")?;
    fs::write(&victim, "original")?;
    #[cfg(unix)]
    for path in [&temp, &dest] {
        std::os::unix::fs::symlink(&victim, path)?;
    }
    #[cfg(windows)]
    for path in [&temp, &dest] {
        if let Err(err) = std::os::windows::fs::symlink_file(&victim, path) {
            if err.raw_os_error() != Some(1314) {
                return Err(err.into());
            }
            fs::hard_link(&victim, path)?;
        }
    }
    assert!(ShadowHomeSynchronizer::new().sync_config(&root, &shadow, true)?);
    assert_eq!(fs::read_to_string(victim)?, "original");
    assert_eq!(fs::read_to_string(&dest)?, fs::read_to_string(source)?);
    assert!(!fs::symlink_metadata(dest)?.is_symlink());
    assert!(!temp.try_exists()?);
    fs::remove_dir_all(root)?;
    Ok(())
}

fn read_link_state(link_path: &Path) -> Result<LinkState, SandboxError> {
    let Some(meta) = lstat_optional(link_path).map_err(|source| SandboxError::Io {
        operation: "lstat",
        path: link_path.to_path_buf(),
        source,
    })?
    else {
        return Ok(LinkState::Missing);
    };
    if !is_symlink_or_reparse_point(&meta) {
        return Ok(LinkState::NotLink);
    }
    let target = fs::read_link(link_path).map_err(|source| SandboxError::Io {
        operation: "read_link",
        path: link_path.to_path_buf(),
        source,
    })?;
    Ok(LinkState::Link(target))
}

fn canonical_key(path: &Path) -> String {
    let raw = strip_win32_verbatim_prefix(&path.to_string_lossy()).into_owned();
    let unified = raw.replace('\\', "/");
    if cfg!(windows) {
        unified.to_ascii_lowercase()
    } else {
        unified
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigStamp {
    source: PathBuf,
    stamp: ShadowFileStamp,
}

#[derive(Debug, Clone, Default)]
pub struct ShadowHomeSynchronizer {
    locks: Arc<SyncMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    config_stamps: Arc<SyncMutex<HashMap<PathBuf, ConfigStamp>>>,
}

impl ShadowHomeSynchronizer {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_for(&self, shadow_home: &Path) -> Arc<AsyncMutex<()>> {
        let key = canonical_key(&resolve_against_cwd(shadow_home));
        let mut map = self.locks.lock();
        Arc::clone(
            map.entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }
}

impl ShadowHomeSynchronizer {
    fn sync_config(
        &self,
        shared_home: &Path,
        shadow_home: &Path,
        has_source: bool,
    ) -> Result<bool, SandboxError> {
        let source = shared_home.join("config.toml");
        let dest = shadow_home.join("config.toml");
        let state = read_link_state(&dest)?;
        if !has_source {
            if !matches!(state, LinkState::Missing) {
                remove_entry_without_following(&dest).map_err(|err| SandboxError::Io {
                    operation: "remove",
                    path: dest.clone(),
                    source: err,
                })?;
            }
            self.config_stamps.lock().remove(&dest);
            return Ok(false);
        }
        let current = stat_shadow_source(&source)?;
        if matches!(state, LinkState::NotLink)
            && self
                .config_stamps
                .lock()
                .get(&dest)
                .is_some_and(|s| s.source == source && s.stamp == current)
        {
            return Ok(false);
        }
        let raw = fs::read_to_string(&source).map_err(|err| SandboxError::Io {
            operation: "read",
            path: source.clone(),
            source: err,
        })?;
        let sanitized = sanitize_codex_config_toml(&raw);
        let temp = shadow_home.join("config.toml.coop-tmp");
        let io_error = |operation, path: &Path, source| SandboxError::Io {
            operation, path: path.to_owned(), source,
        };
        remove_entry_without_following(&temp).map_err(|e| io_error("remove", &temp, e))?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| io_error("create", &temp, e))?;
        let publish = || {
            let written = file.write_all(sanitized.as_bytes()).and_then(|()| file.flush());
            drop(file);
            written.map_err(|e| io_error("write", &temp, e))?;
            if lstat_optional(&dest)
                .map_err(|e| io_error("lstat", &dest, e))?
                .as_ref()
                .is_some_and(is_symlink_or_reparse_point)
            {
                remove_entry_without_following(&dest).map_err(|e| io_error("remove", &dest, e))?;
            }
            fs::rename(&temp, &dest).map_err(|e| io_error("rename", &dest, e))
        };
        publish().inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })?;
        self.config_stamps.lock().insert(
            dest,
            ConfigStamp {
                source,
                stamp: current,
            },
        );
        Ok(true)
    }
}

fn ensure_shared_entry(
    shared_home: &Path,
    shadow_home: &Path,
    entry_name: &str,
    manifest: &mut BTreeMap<String, ShadowFileStamp>,
    manifest_changed: &mut bool,
    report: &mut ShadowSyncReport,
) -> Result<(), SandboxError> {
    let target = shared_home.join(entry_name);
    let link = shadow_home.join(entry_name);
    let state = read_link_state(&link)?;
    let fallback = if KNOWN_SHARED_DIRECTORIES.contains(&entry_name) {
        ShadowLinkKind::Directory
    } else {
        ShadowLinkKind::File
    };
    let create = |manifest: &mut BTreeMap<String, ShadowFileStamp>,
                  changed: &mut bool,
                  rep: &mut ShadowSyncReport|
     -> Result<(), SandboxError> {
        let kind = resolve_shadow_link_kind(&target, fallback);
        match create_shadow_link(&target, &link, kind)? {
            ShadowLinkResult::Linked => rep.linked.push(entry_name.to_owned()),
            ShadowLinkResult::Mirrored { stamp } => {
                manifest.insert(entry_name.to_owned(), stamp);
                *changed = true;
                rep.mirrored.push(entry_name.to_owned());
            }
        }
        Ok(())
    };
    match state {
        LinkState::Missing => create(manifest, manifest_changed, report),
        LinkState::Link(existing_target) => {
            let parent = link.parent().unwrap_or(shadow_home);
            let resolved_existing = lexical_resolve(parent, &existing_target);
            if canonical_key(&resolved_existing) != canonical_key(&target) {
                remove_entry_without_following(&link).map_err(|source| SandboxError::Io {
                    operation: "remove",
                    path: link.clone(),
                    source,
                })?;
                return create(manifest, manifest_changed, report);
            }
            Ok(())
        }
        LinkState::NotLink => handle_existing_non_link(
            &target,
            &link,
            entry_name,
            manifest,
            manifest_changed,
            report,
            create,
        ),
    }
}

fn handle_existing_non_link<F>(
    target: &Path,
    link: &Path,
    entry_name: &str,
    manifest: &mut BTreeMap<String, ShadowFileStamp>,
    manifest_changed: &mut bool,
    report: &mut ShadowSyncReport,
    create: F,
) -> Result<(), SandboxError>
where
    F: FnOnce(
        &mut BTreeMap<String, ShadowFileStamp>,
        &mut bool,
        &mut ShadowSyncReport,
    ) -> Result<(), SandboxError>,
{
    if let Some(&recorded) = manifest.get(entry_name) {
        match refresh_shadow_mirror(target, link, recorded)? {
            ShadowMirrorRefresh::Unchanged => {}
            ShadowMirrorRefresh::Updated { stamp } => {
                manifest.insert(entry_name.to_owned(), stamp);
                *manifest_changed = true;
            }
            ShadowMirrorRefresh::SourceMissing => {
                manifest.remove(entry_name);
                *manifest_changed = true;
            }
        }
        return Ok(());
    }
    if !REPLACEABLE_SHARED_RUNTIME_ENTRIES.contains(&entry_name) {
        return Err(SandboxError::ShadowHomeEntryConflict {
            entry_name: entry_name.to_owned(),
            link_path: link.to_path_buf(),
            target_path: target.to_path_buf(),
        });
    }
    if entry_name == "thread-writer-locks" {
        let rd = fs::read_dir(link).map_err(|source| SandboxError::Io {
            operation: "read_dir",
            path: link.to_path_buf(),
            source,
        })?;
        for item in rd.flatten() {
            let n = item.file_name().to_string_lossy().into_owned();
            if n.ends_with(".lock") && n != ".coordination.lock" {
                report.deferred.push(entry_name.to_owned());
                return Ok(());
            }
        }
    }
    if link.is_dir() {
        fs::remove_dir_all(link).map_err(|source| SandboxError::Io {
            operation: "remove_dir_all",
            path: link.to_path_buf(),
            source,
        })?;
    } else {
        remove_entry_without_following(link).map_err(|source| SandboxError::Io {
            operation: "remove",
            path: link.to_path_buf(),
            source,
        })?;
    }
    create(manifest, manifest_changed, report)
}

fn collect_shared_entries(shared: &Path) -> Result<(BTreeSet<String>, bool), SandboxError> {
    let mut entries: BTreeSet<String> = KNOWN_SHARED_DIRECTORIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let mut has_config_toml = false;
    let rd = fs::read_dir(shared).map_err(|source| SandboxError::Io {
        operation: "read_dir",
        path: shared.to_path_buf(),
        source,
    })?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "config.toml" {
            has_config_toml = true;
            continue;
        }
        if !PRIVATE_ENTRY_NAMES.contains(&name.as_str())
            && !SHADOW_LOCAL_ENTRY_NAMES.contains(&name.as_str())
            && !is_shadow_unlinkable_entry(&name)
        {
            entries.insert(name);
        }
    }
    Ok((entries, has_config_toml))
}

impl ShadowHomeSynchronizer {
    pub async fn materialize_codex_shadow_home(
        &self,
        shared_home: &Path,
        shadow_home: &Path,
    ) -> Result<ShadowSyncReport, SandboxError> {
        let shared = resolve_against_cwd(shared_home);
        let shadow = resolve_against_cwd(shadow_home);
        if canonical_key(&shared) == canonical_key(&shadow) {
            return Err(SandboxError::ShadowHomePathConflict {
                shared_home: shared,
                shadow_home: shadow,
            });
        }
        let lock = self.lock_for(&shadow);
        let _guard = lock.lock().await;
        for dir in [&shared, &shadow] {
            fs::create_dir_all(dir).map_err(|source| SandboxError::Io {
                operation: "create_dir_all",
                path: dir.to_path_buf(),
                source,
            })?;
        }
        let real_shared = fs::canonicalize(&shared).map_err(|source| SandboxError::Io {
            operation: "canonicalize",
            path: shared.clone(),
            source,
        })?;
        let real_shadow = fs::canonicalize(&shadow).map_err(|source| SandboxError::Io {
            operation: "canonicalize",
            path: shadow.clone(),
            source,
        })?;
        if canonical_key(&real_shared) == canonical_key(&real_shadow) {
            return Err(SandboxError::ShadowHomePathConflict {
                shared_home: shared,
                shadow_home: shadow,
            });
        }
        for dir_name in KNOWN_SHARED_DIRECTORIES {
            let p = shared.join(dir_name);
            fs::create_dir_all(&p).map_err(|source| SandboxError::Io {
                operation: "create_dir_all",
                path: p,
                source,
            })?;
        }
        let (shared_entries, has_config_toml) = collect_shared_entries(&shared)?;
        let mut report = ShadowSyncReport {
            config_synced: self.sync_config(&shared, &shadow, has_config_toml)?,
            heal: heal_shadow_local_entries(&shared, &shadow),
            ..ShadowSyncReport::default()
        };
        let mut manifest = read_shadow_manifest(&shadow);
        let mut manifest_changed = false;
        let existing_keys: Vec<String> = manifest.keys().cloned().collect();
        for name in existing_keys {
            let link_path = shadow.join(&name);
            let is_private = name == "config.toml" || PRIVATE_ENTRY_NAMES.contains(&name.as_str());
            if matches!(read_link_state(&link_path)?, LinkState::NotLink) && !is_private {
                if shared_entries.contains(&name) {
                    continue;
                }
                if remove_entry_without_following(&link_path).is_ok() {
                    report.stale_mirrors_removed.push(name.clone());
                } else {
                    continue;
                }
            }
            manifest.remove(&name);
            manifest_changed = true;
        }
        for private_name in PRIVATE_ENTRY_NAMES {
            if *private_name != "auth.json" {
                let p = shadow.join(private_name);
                if matches!(read_link_state(&p)?, LinkState::Link(_)) {
                    remove_entry_without_following(&p).map_err(|source| SandboxError::Io {
                        operation: "remove",
                        path: p,
                        source,
                    })?;
                }
            }
        }
        for name in &shared_entries {
            if !PRIVATE_ENTRY_NAMES.contains(&name.as_str()) {
                ensure_shared_entry(
                    &shared,
                    &shadow,
                    name,
                    &mut manifest,
                    &mut manifest_changed,
                    &mut report,
                )?;
            }
        }
        if manifest_changed {
            write_shadow_manifest(&shadow, &manifest)?;
        }
        let auth_path = shadow.join("auth.json");
        if matches!(read_link_state(&auth_path)?, LinkState::Link(_)) {
            return Err(SandboxError::ShadowHomePrivateEntrySymlink {
                entry_name: String::from("auth.json"),
                path: auth_path,
            });
        }
        Ok(report)
    }
}
