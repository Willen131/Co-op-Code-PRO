//! Skill-only projections for verified, provider-owned homes.
//! A junction or symlink grants the caller the target's write access. Only link
//! private snapshots. Even a process that changes their permissions cannot write
//! back through these links. This does not sandbox direct access to host paths.
mod snapshot;
#[cfg(test)]
mod tests;

use crate::fs_util::{
    home_directory, is_symlink_or_reparse_point, lstat_optional, remove_entry_without_following,
};
use crate::shadow_home::{ShadowLinkKind, create_shadow_link};
use parking_lot::Mutex;
use serde::Serialize;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

const CACHE: &str = ".coop-managed-skills";
const MANIFEST: &str = "manifest.json";
static SYNC: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedSkills {
    Codex,
    Antigravity,
}

#[derive(Serialize)]
struct Mapping {
    source: &'static str,
    link: &'static str,
    snapshot: &'static str,
}

impl ManagedSkills {
    fn mappings(self) -> &'static [Mapping] {
        match self {
            Self::Codex => &[Mapping {
                source: ".codex/skills",
                link: "skills",
                snapshot: "codex",
            }],
            Self::Antigravity => &[
                Mapping {
                    source: ".gemini/config/skills",
                    link: "config/skills",
                    snapshot: "gemini",
                },
                Mapping {
                    source: ".gemini/antigravity-cli/skills",
                    link: "antigravity-cli/skills",
                    snapshot: "cli",
                },
                Mapping {
                    source: ".agents/skills",
                    link: "config/plugins/coop-user-agents-skills/skills",
                    snapshot: "agents",
                },
            ],
        }
    }

    /// Call before launching a managed CLI, never from discovery or a probe.
    pub async fn prepare(self, profile: &Path) -> io::Result<()> {
        let profile = profile.to_owned();
        tokio::task::spawn_blocking(move || {
            let host = home_directory().ok_or_else(invalid)?;
            self.prepare_from(&host, &profile)
        })
        .await?
    }

    /// Synchronous admission prepares the same snapshot before resolving a mention.
    pub fn prepare_from(self, host: &Path, profile: &Path) -> io::Result<()> {
        let _guard = SYNC.lock();
        for mapping in self.mappings() {
            let source = host.join(mapping.source);
            if profile.starts_with(&source) || source.starts_with(profile) {
                return Err(invalid());
            }
        }
        directory(profile, true)?;
        let cache = profile.join(CACHE);
        let mut owned = self.owned(&cache)?;
        for mapping in self.mappings() {
            let source = host.join(mapping.source);
            let exists = directory(&source, false)?;
            let link = profile.join(mapping.link);
            let target = cache.join(mapping.snapshot);
            let linked = check_link(&link, &target, owned, exists)?;
            if !exists {
                if linked {
                    remove_entry_without_following(&link)?;
                }
                if owned {
                    snapshot::discard(&target)?;
                }
                continue;
            }
            if !owned {
                fs::create_dir(&cache)?;
                let mut file = fs::File::create_new(cache.join(MANIFEST))?;
                file.write_all(&self.manifest()?)?;
                owned = true;
            }
            snapshot::refresh(&source, &target)?;
            if !linked {
                directory(link.parent().ok_or_else(invalid)?, true)?;
                create_shadow_link(&target, &link, ShadowLinkKind::Directory)
                    .map_err(io::Error::other)?;
            }
        }
        Ok(())
    }

    /// Return mount and snapshot pairs only for intact projections in this profile.
    /// Recompute both paths from fixed mappings, never from manifest contents.
    pub fn snapshot_roots(self, profile: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
        let _guard = SYNC.lock();
        let cache = profile.join(CACHE);
        let mut roots = Vec::new();
        if self.owned(&cache)? {
            for mapping in self.mappings() {
                let link = profile.join(mapping.link);
                let target = cache.join(mapping.snapshot);
                if check_link(&link, &target, true, false)? && directory(&target, false)? {
                    roots.push((link, target));
                }
            }
        }
        Ok(roots)
    }

    // Never accept paths from disk, even from an apparently valid manifest.
    fn manifest(self) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&serde_json::json!({
            "version": 1, "mappings": self.mappings()
        }))?)
    }

    fn owned(self, cache: &Path) -> io::Result<bool> {
        if !directory(cache, false)? {
            return Ok(false);
        }
        let path = cache.join(MANIFEST);
        let expected = self.manifest()?;
        let mut bytes = Vec::new();
        snapshot::plain_file(&path)?
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes != expected {
            return Err(invalid());
        }
        Ok(true)
    }

    /// Uninstall leaves profile data and targets alone. Only remove a link
    /// whose recorded destination still matches, including a dangling link.
    pub fn detach(self, profile: &Path) -> io::Result<()> {
        let _guard = SYNC.lock();
        let cache = profile.join(CACHE);
        if self.owned(&cache)? {
            for mapping in self.mappings() {
                let link = profile.join(mapping.link);
                if check_link(&link, &cache.join(mapping.snapshot), true, false)? {
                    remove_entry_without_following(&link)?;
                }
            }
        }
        Ok(())
    }

    /// The installation is shared by all instance profiles.
    pub fn detach_all(self, home: &Path) -> io::Result<()> {
        let root = home.join(match self {
            Self::Codex => "userdata/providers/codex",
            Self::Antigravity => "userdata/providers/antigravity",
        });
        if directory(&root, false)? {
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    let mut profile = entry.path();
                    if self == Self::Codex {
                        profile.push("shadow");
                    }
                    self.detach(&profile)?;
                }
            }
        }
        Ok(())
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unsafe managed skill path")
}

// Check each existing ancestor before creating a child. A dangling junction
// is never a missing directory.
fn directory(path: &Path, create: bool) -> io::Result<bool> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    let mut dir = PathBuf::new();
    for part in path.components() {
        dir.push(part);
        match part {
            Component::Prefix(_) | Component::RootDir => continue,
            Component::Normal(_) => {}
            _ => return Err(invalid()),
        }
        match lstat_optional(&dir)? {
            Some(meta) if meta.is_dir() && !is_symlink_or_reparse_point(&meta) => {}
            Some(_) => return Err(invalid()),
            None if create => fs::create_dir(&dir)?,
            None => return Ok(false),
        }
    }
    Ok(true)
}

fn check_link(link: &Path, target: &Path, owned: bool, installing: bool) -> io::Result<bool> {
    if !directory(link.parent().ok_or_else(invalid)?, false)? {
        return Ok(false);
    }
    let Some(meta) = lstat_optional(link)? else {
        return Ok(false);
    };
    if !installing && !is_symlink_or_reparse_point(&meta) {
        return Ok(false);
    }
    if !owned || !is_symlink_or_reparse_point(&meta) {
        return Err(invalid());
    }
    let actual = fs::read_link(link)?;
    #[cfg(windows)]
    let matches = {
        use std::os::windows::ffi::OsStrExt;
        let normalized = |path: &Path| {
            let mut units = path.as_os_str().encode_wide().collect::<Vec<_>>();
            if units.starts_with(&[92, 92, 63, 92]) {
                units.drain(..4);
            }
            units
        };
        normalized(&actual) == normalized(&std::path::absolute(target)?)
    };
    #[cfg(unix)]
    let matches = actual == target;
    if !matches {
        return Err(invalid());
    }
    Ok(true)
}
