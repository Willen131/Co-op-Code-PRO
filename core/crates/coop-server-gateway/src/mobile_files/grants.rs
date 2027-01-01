//! Project registrations are versioned by SQLite. Git registrations and the
//! filesystem can change independently and must be checked at the point of use.
use super::*;
use crate::http_desktop_handlers::MobileControl;
use coop_sqlite::SqliteKernel;

pub(crate) struct ProjectRoots {
    pub(crate) sqlite: Arc<SqliteKernel>,
    pub(crate) generation: u64,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) home: PathBuf,
}

impl ProjectRoots {
    pub(crate) fn current(&self) -> bool {
        self.generation == self.sqlite.project_generation()
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct WorktreeGrant {
    pub(crate) project: PathBuf,
    pub(crate) registration: PathBuf,
    pub(crate) explicit_folder: Option<PathBuf>,
}

impl CompiledMobileConfig {
    pub(crate) fn reusable(&self, request: &MobileFileRequest) -> bool {
        let root = match request {
            MobileFileRequest::Roots { .. } => return false,
            MobileFileRequest::Locate { path } => {
                return self.projects.as_ref().is_some_and(|p| p.current())
                    && self.locate_root(Path::new(path)).is_ok();
            }
            MobileFileRequest::List { root, .. }
            | MobileFileRequest::Stat { root, .. }
            | MobileFileRequest::Read { root, .. }
            | MobileFileRequest::Chunk { root, .. } => root,
        };
        self.projects.as_ref().is_some_and(|p| p.current())
            && self.selected_root(root.as_deref()).is_ok()
    }

    pub(super) fn check_read(
        &self,
        name: Option<&str>,
        files: &MobileFilesService,
    ) -> Result<(), GatewayError> {
        // Unregistering a worktree can leave both the checkout and file handle
        // intact, so the file identity check alone cannot detect revocation.
        if !self.worktrees.is_empty() {
            let root = &self.selected_root(name)?.path;
            if self.worktrees.contains_key(root) {
                self.check_grant(root, &exclusion_keys(&self.excluded_dirs)?)?;
            }
        }
        self.check_current(&files.config_snapshot())
    }

    pub(super) fn check_current(&self, latest: &Self) -> Result<(), GatewayError> {
        // Discovery can refresh a worktree listing without changing the desktop
        // grant. A preference change always replaces the project snapshot.
        if self.projects.as_ref().is_some_and(|p| !p.current()) {
            return Err(not_found(OUTSIDE_ROOTS));
        }
        if std::ptr::eq(self, latest)
            || self
                .projects
                .as_ref()
                .zip(latest.projects.as_ref())
                .is_some_and(|(a, b)| {
                    Arc::ptr_eq(a, b)
                        && self.roots == latest.roots
                        && self.worktrees == latest.worktrees
                })
        {
            return Ok(());
        }
        Err(not_found(OUTSIDE_ROOTS))
    }

    pub(super) fn check_grant(
        &self,
        path: &Path,
        excluded: &[PathBuf],
    ) -> Result<(), GatewayError> {
        if let Some(projects) = &self.projects
            && (!projects.current()
                || !MobileControl::valid_root(projects, path, self.worktrees.get(path), excluded))
        {
            return Err(not_found(OUTSIDE_ROOTS));
        }
        Ok(())
    }
}
