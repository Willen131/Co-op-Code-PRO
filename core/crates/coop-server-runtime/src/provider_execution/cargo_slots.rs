//! Reusable Cargo target directories leased only by running managed worktree jobs.
use super::{
    EventSink, Job,
    programs::{self, Program, ProgramMeta},
};
use coop_sandbox::{canonical_path_key, is_managed_worktree_checkout};
use rusqlite::OptionalExtension;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const SLOTS: usize = 4;
pub const LOCK: &str = ".slot.lock";
pub const CACHE: &str = "caches/cargo-targets";
const TARGET: &str = "CARGO_TARGET_DIR";

#[derive(Clone, Debug)]
pub struct Pools {
    home: PathBuf,
    roots: Arc<[PathBuf]>,
    isolated: bool,
}

pub(super) struct Lease {
    target: String,
    _lock: File,
}

#[cfg(unix)]
impl Drop for Lease {
    fn drop(&mut self) {
        // CLOEXEC only closes the child's duplicate at exec. Unlock the shared
        // file description now, even if another thread has just forked.
        if let Err(error) = self._lock.unlock() {
            tracing::warn!(%error, "Could not explicitly release Cargo slot lock");
        }
    }
}

fn isolated_home() -> bool {
    // Desktop always supplies its resolved home, including in production.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if cfg!(test) {
        return true;
    }
    if args
        .windows(2)
        .any(|a| a[0] == "--mode" && a[1] == "desktop")
    {
        return std::env::var_os("COOP_CODE_DESKTOP_EXPLICIT_HOME").is_none_or(|v| v != "0");
    }
    args.iter().any(|v| v == "--home-dir" || v == "--base-dir")
}

fn same_volume(home: &Path, root: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(home.metadata()?.dev() == root.metadata()?.dev())
    }
    #[cfg(not(unix))]
    {
        Ok(home.canonicalize()?.components().next() == root.canonicalize()?.components().next())
    }
}

fn hash(path: &Path) -> Option<String> {
    Some(format!("{:x}", Sha256::digest(canonical_path_key(path)?)))
}

impl Pools {
    pub fn new(home: &Path, settings: &Value) -> Self {
        let roots = std::iter::once(home.join("worktrees"))
            .chain(
                std::iter::once(&settings["worktreesDirectory"])
                    .chain(
                        settings["previousWorktreesDirectories"]
                            .as_array()
                            .into_iter()
                            .flatten(),
                    )
                    .filter_map(|s| programs::expand_home_path(s.as_str()?)),
            )
            .filter(|p| {
                p.is_absolute()
                    && p.parent().is_some()
                    && !p
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
            })
            .collect();
        Self {
            home: home.to_owned(),
            roots,
            isolated: isolated_home(),
        }
    }

    fn external(&self, root: &Path) -> Option<(PathBuf, PathBuf)> {
        if self.isolated || same_volume(&self.home, root).ok()? {
            return None;
        }
        let relative = Path::new(".coop-cache")
            .join(hash(&self.home)?)
            .join("cargo-targets");
        Some((root.to_owned(), relative))
    }

    /// Trusted base and fixed relative cache path, including previous worktree roots.
    pub fn locations(&self) -> impl Iterator<Item = (PathBuf, PathBuf)> + '_ {
        std::iter::once((self.home.clone(), PathBuf::from(CACHE)))
            .chain(self.roots.iter().filter_map(|r| self.external(r)))
    }

    fn acquire(&self, project: &Path, cwd: &Path) -> Option<Lease> {
        let root = self
            .roots
            .iter()
            .find(|root| is_managed_worktree_checkout(cwd, std::slice::from_ref(root)))?;
        let (base, relative) = self
            .external(root)
            .unwrap_or_else(|| (self.home.clone(), PathBuf::from(CACHE)));
        let mut dir = base.canonicalize().ok()?;
        for part in relative.join(hash(project)?).iter() {
            dir.push(part);
            ensure_directory(&dir).ok()?;
        }
        // Never wait for another job or create an unbounded overflow directory.
        // With no usable slot Cargo keeps its ordinary worktree-local default.
        (0..SLOTS).find_map(|n| lease(&dir.join(format!("slot-{n}"))).ok())
    }
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x0400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    if let Err(e) = fs::create_dir(path)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || linked(&meta) || path.canonicalize()? != path {
        return Err(io::Error::other("Unsafe Cargo cache directory"));
    }
    Ok(())
}

fn lease(dir: &Path) -> io::Result<Lease> {
    ensure_directory(dir)?;
    let path = dir.join(LOCK);
    // std opens files close-on-exec on Unix and non-inheritable on Windows.
    // Keep the lock file itself in place so cleanup and reuse lock the same inode.
    let mut options = File::options();
    options.read(true).write(true);
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() && !linked(&meta) => {}
        Ok(_) => return Err(io::Error::other("Invalid slot lock")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            options.create_new(true);
        }
        Err(e) => return Err(e),
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE, FILE_FLAG_OPEN_REPARSE_POINT
        options.share_mode(3).custom_flags(0x0020_0000);
    }
    let lock = options.open(&path)?;
    lock.try_lock().map_err(io::Error::from)?;
    let meta = path.symlink_metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = lock.metadata()?;
        if meta.nlink() != 1 || (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(io::Error::other("Slot lock replaced"));
        }
    }
    if !meta.is_file() || linked(&meta) || path.canonicalize()? != path {
        return Err(io::Error::other("Slot lock changed"));
    }
    let raw = dir
        .to_str()
        .ok_or_else(|| io::Error::other("Non-UTF8 Cargo cache path"))?;
    Ok(Lease {
        target: coop_primitives::strip_win32_verbatim_prefix(raw).into_owned(),
        _lock: lock,
    })
}

pub(super) async fn inject(sink: &EventSink, job: &Job, program: &mut Program, meta: &ProgramMeta) {
    // External OpenCode runs behind an existing HTTP endpoint. Only local
    // CLI processes have a launch environment and a lifetime we control.
    if (program.driver == "opencode" && meta.server_url.is_some())
        || program
            .environment
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(TARGET))
    {
        return;
    }
    let Some(pools) = meta.cargo_slots.as_ref() else {
        return;
    };
    let slot = &job.launch.cargo_slot;
    if slot.get().is_none() {
        let pools = pools.clone();
        let sink = sink.clone();
        let thread = job.thread.clone();
        let cwd = PathBuf::from(&job.cwd);
        let lease = tokio::task::spawn_blocking(move || {
            let (project, worktree): (String, String) =
                sink.kernel()
                    .read(|db| {
                        Ok(db.query_row(
                    "SELECT p.workspace_root, json_extract(t.payload_json,'$.worktreePath')
                     FROM orchestration_v2_projection_threads t
                     JOIN projection_projects p ON p.project_id=t.project_id
                     WHERE t.thread_id=?1 AND json_type(t.payload_json,'$.worktreePath')='text'",
                    [thread], |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()?)
                    })
                    .ok()??;
            if canonical_path_key(&cwd)? != canonical_path_key(Path::new(&worktree))? {
                return None;
            }
            pools.acquire(Path::new(&project), &cwd)
        })
        .await
        .ok()
        .flatten();
        let _ = slot.set(lease);
    }
    if let Some(Some(lease)) = slot.get() {
        program
            .environment
            .push((TARGET.into(), lease.target.clone()));
    }
}

#[cfg(test)]
mod tests;
