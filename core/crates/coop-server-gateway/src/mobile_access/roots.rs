//! Resolve grants on demand. A chat selection or a thread's worktreePath is never a grant.
use super::{
    GatewayError, MobileControl, MobileFileMode, blocking, directory, global_roots, internal,
};
use crate::mobile_files::{
    CompiledMobileConfig, MobileFileRoot, MobileFilesConfig, MobileFilesService, ProjectRoots,
    WorktreeGrant, exclusion_keys,
};
use crate::mobile_files_fs::{is_reparse_or_symlink, open_regular_nofollow};
use crate::workspace_roots::{
    canonical_key, is_managed_worktree, same_path, strip_verbatim, verify_linked_worktree_sync,
};
use crate::ws_rpc_settings::SettingsStore;
use crate::ws_rpc_shell_codec::build_projects_snapshot_from_sqlite;
use coop_contracts::MobileFileRequest;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

impl MobileFilesService {
    // Assets already have a trusted project snapshot. Refresh it only on
    // registration changes, including creation of the first scratch project.
    pub(crate) async fn refresh_asset_roots(self: &Arc<Self>) -> Result<(), GatewayError> {
        if self
            .config_snapshot()
            .projects
            .as_ref()
            .is_some_and(|p| !p.current())
        {
            self.refresh_mobile_roots(&MobileFileRequest::Roots {
                root: None,
                path: None,
            })
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn refresh_mobile_roots(
        self: &Arc<Self>,
        request: &MobileFileRequest,
    ) -> Result<Arc<CompiledMobileConfig>, GatewayError> {
        let observed = self.config_snapshot();
        if observed.reusable(request) {
            return Ok(observed);
        }
        // Coalesce simultaneous discovery requests and project changes. Only
        // discovery needs the command lock, ordinary reads run independently.
        let guard = self.control.lock().await;
        let current = self.config_snapshot();
        let Some(control) = guard.as_ref() else {
            return Ok(current);
        };
        if !control.prefs.enabled || control.prefs.file_mode == MobileFileMode::Global {
            return Ok(current);
        }
        let projects = current.projects.as_ref().filter(|p| p.current());
        if projects.is_some() && !Arc::ptr_eq(&observed, &current) {
            return Ok(current);
        }
        control.discover(self, projects.cloned()).await?;
        Ok(self.config_snapshot())
    }
}

impl MobileControl {
    pub(super) async fn update_roots(
        &self,
        files: &Arc<MobileFilesService>,
    ) -> Result<(), GatewayError> {
        // Revoke immediately, including on cancellation or failed discovery.
        files.update_config(MobileFilesConfig {
            mode: self.prefs.file_mode,
            roots: Vec::new(),
            excluded_dirs: files.excluded_dirs(),
        });
        self.discover(files, None).await
    }

    async fn discover(
        &self,
        files: &MobileFilesService,
        projects: Option<Arc<ProjectRoots>>,
    ) -> Result<(), GatewayError> {
        let mut excluded_dirs = files.excluded_dirs();
        let sqlite = self.sqlite.clone();
        let prefs = self.prefs.clone();
        let userdata = self.file.parent().ok_or_else(internal)?.to_path_buf();
        let config = blocking(move || {
            let home = strip_verbatim(userdata.parent().ok_or_else(internal)?);
            if !excluded_dirs.contains(&userdata) {
                excluded_dirs.push(userdata);
            }
            let mode = prefs.file_mode;
            let mut roots = Roots::new(&excluded_dirs)?;
            let mut registered = None;
            if prefs.enabled {
                if mode == MobileFileMode::Global {
                    for path in global_roots() {
                        roots.add(path);
                    }
                } else {
                    let project_roots = match projects {
                        Some(cached) => cached,
                        None => {
                            let generation = sqlite.project_generation();
                            let snapshot = build_projects_snapshot_from_sqlite(&sqlite)?;
                            let paths = snapshot["projects"]
                                .as_array()
                                .ok_or_else(internal)?
                                .iter()
                                .filter_map(|p| p["workspaceRoot"].as_str())
                                .map(|path| strip_verbatim(Path::new(path)))
                                .collect();
                            Arc::new(ProjectRoots {
                                sqlite,
                                generation,
                                paths,
                                home,
                            })
                        }
                    };
                    roots.projects(&project_roots);
                    registered = Some(project_roots);
                    if mode == MobileFileMode::Folders {
                        for path in prefs.folders {
                            roots.add(path);
                        }
                    }
                }
            }
            let mut config = CompiledMobileConfig::compile(MobileFilesConfig {
                mode,
                roots: roots.entries,
                excluded_dirs,
            });
            config.projects = registered;
            config.worktrees = roots.worktrees;
            Ok(config)
        })
        .await?;
        // A cancelled blocking worker cannot publish after a newer command.
        if config.projects.as_ref().is_some_and(|p| !p.current()) {
            return Err(internal());
        }
        files.publish(config);
        Ok(())
    }

    pub(crate) fn valid_root(
        projects: &ProjectRoots,
        root: &Path,
        worktree: Option<&WorktreeGrant>,
        excluded: &[PathBuf],
    ) -> bool {
        if !directory(root) {
            return false;
        }
        let Some(grant) = worktree else {
            return true;
        };
        if let Some(folder) = &grant.explicit_folder
            && (folder == root
                || directory(folder)
                    && folder
                        .canonicalize()
                        .is_ok_and(|real| root.canonicalize().ok() == Some(real)))
        {
            return true;
        }
        let project = &grant.project;
        if !directory(project)
            || canonical_key(project)
                .is_none_or(|key| excluded.iter().any(|p| Path::new(&key).starts_with(p)))
            || !git_marker(project)
            || checkout_path(&grant.registration).as_deref() != Some(root)
            || !coop_vcs::resolve_git_dir_layout(project).is_ok_and(|layout| {
                grant.registration.parent().is_some_and(|registry| {
                    same_path(registry, &layout.common_dir.join("worktrees"))
                })
            })
        {
            return false;
        }
        valid_worktree(project, root, &projects.home, &mut None)
    }
}

struct Roots {
    excluded: Vec<PathBuf>,
    seen: HashMap<PathBuf, PathBuf>,
    entries: Vec<MobileFileRoot>,
    worktrees: HashMap<PathBuf, WorktreeGrant>,
}

impl Roots {
    fn new(excluded: &[PathBuf]) -> Result<Self, GatewayError> {
        Ok(Self {
            excluded: exclusion_keys(excluded)?,
            seen: HashMap::new(),
            entries: Vec::new(),
            worktrees: HashMap::new(),
        })
    }

    fn allowed(&self, path: &Path) -> Option<PathBuf> {
        if !directory(path) {
            return None;
        }
        let key = PathBuf::from(canonical_key(&fs::canonicalize(path).ok()?)?);
        (!self.excluded.iter().any(|dir| key.starts_with(dir))).then_some(key)
    }

    fn add(&mut self, path: PathBuf) {
        let Some(key) = self.allowed(&path) else {
            return;
        };
        // Explicit folders are added after project and worktree discovery.
        // Deduplicate the listing without losing the independent folder grant.
        if let Some(existing) = self.seen.get(&key) {
            if let Some(grant) = self.worktrees.get_mut(existing) {
                grant.explicit_folder = Some(path);
            }
        } else {
            self.insert(key, path);
        }
    }

    fn insert(&mut self, key: PathBuf, path: PathBuf) {
        self.seen.insert(key, path.clone());
        self.entries.push(MobileFileRoot {
            name: path.display().to_string(),
            path,
        });
    }

    fn projects(&mut self, projects: &ProjectRoots) {
        for project in &projects.paths {
            self.add(project.clone());
        }
        let mut settings = None;
        let count = self.entries.len();
        for i in 0..count {
            let project = self.entries[i].path.clone();
            self.worktrees(&project, &projects.home, &mut settings);
        }
        self.entries[count..].sort_by(|a, b| a.name.cmp(&b.name));
    }

    fn worktrees(&mut self, project: &Path, home: &Path, settings: &mut Option<Value>) {
        // Only inspect Git's own registration directory. This also covers checkouts
        // created before a thread is saved, without scanning all thread payloads.
        if !git_marker(project) {
            return;
        }
        let Ok(layout) = coop_vcs::resolve_git_dir_layout(project) else {
            return;
        };
        let registry = layout.common_dir.join("worktrees");
        if !directory(&registry) {
            return;
        }
        let Ok(entries) = fs::read_dir(registry) else {
            return;
        };
        for entry in entries.flatten() {
            let Some(checkout) = checkout_path(&entry.path()) else {
                continue;
            };
            let Some(key) = self.allowed(&checkout) else {
                continue;
            };
            if !self.seen.contains_key(&key) && valid_worktree(project, &checkout, home, settings) {
                self.worktrees.insert(
                    checkout.clone(),
                    WorktreeGrant {
                        project: project.to_path_buf(),
                        registration: entry.path(),
                        explicit_folder: None,
                    },
                );
                self.insert(key, checkout);
            }
        }
    }
}

fn git_marker(project: &Path) -> bool {
    project.join(".git").symlink_metadata().is_ok_and(|m| {
        !is_reparse_or_symlink(&m) && (m.is_dir() || m.is_file() && m.len() <= 32768)
    })
}

fn valid_worktree(
    project: &Path,
    checkout: &Path,
    home: &Path,
    settings: &mut Option<Value>,
) -> bool {
    // The built-in worktrees directory is always managed. Only custom
    // locations depend on settings that may have changed since discovery.
    let managed = is_managed_worktree(checkout, home, &Value::Null)
        || is_managed_worktree(
            checkout,
            home,
            settings.get_or_insert_with(|| SettingsStore::open(home).snapshot()),
        );
    managed
        && checkout
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && !is_reparse_or_symlink(&m) && m.len() <= 32768)
        && verify_linked_worktree_sync(project, checkout)
}

fn checkout_path(entry: &Path) -> Option<PathBuf> {
    if !directory(entry) {
        return None;
    }
    let (file, _) = open_regular_nofollow(&entry.join("gitdir")).ok()?;
    let mut text = String::new();
    if file.take(32769).read_to_string(&mut text).ok()? > 32768 {
        return None;
    }
    let marker = entry.join(text.trim());
    if marker.file_name()? != ".git" {
        return None;
    }
    let checkout = marker.parent()?;
    directory(checkout).then_some(())?;
    Some(strip_verbatim(&fs::canonicalize(checkout).ok()?))
}
