//! @layer L1
//! @purpose Read-only git object access, checkpoint capture and worktree management
//! @invariants Depends only on L0; never imports another L1 crate such as coop-sqlite or coop-process-guard
//! @public-surface VcsEngine, checkpoint_ref_for_scope, has_git_root_marker, resolve_git_dir_layout, GitDirLayout, HeadSnapshot, WorkspaceStatus, StatusEntry, CapturedCheckpoint, CheckpointDiff, DiffFileStat, DirtySyncReport, BaselineFileEntry, VcsError, CoopProjectConfig, CoopProjectScript, ThreadEnvMode, WorktreeSubmodules, load_coop_project_config, parse_coop_project_config, load_sparse_patterns_from_ref, COOP_PROJECT_FILE_NAME

mod checkpoint;
mod diff_restore;
mod dirty_sync;
mod error;
mod fast_read;
mod json_parse;
mod process;
pub mod project_config;
mod status;
mod types;

use std::path::Path;

pub use crate::checkpoint::checkpoint_ref_for_scope;
pub use crate::error::VcsError;
pub use crate::fast_read::{has_git_root_marker, resolve_git_dir_layout};
pub use crate::project_config::{
    COOP_PROJECT_FILE_MAX_BYTES, COOP_PROJECT_FILE_MAX_SCRIPTS, COOP_PROJECT_FILE_NAME,
    COOP_PROJECT_FILE_PATH_MAX_LENGTH, CoopProjectConfig, CoopProjectScript, ThreadEnvMode,
    WorktreeSubmodules, load_coop_project_config, load_sparse_patterns_from_ref,
    parse_coop_project_config,
};
pub use crate::types::{
    BaselineFileEntry, CapturedCheckpoint, CheckpointDiff, DiffFileStat, DirtySyncReport,
    GitDirLayout, HeadSnapshot, StatusEntry, WorkspaceStatus,
};

use crate::process::GitRunner;

#[derive(Clone, Debug, Default)]
pub struct VcsEngine {
    runner: GitRunner,
}

impl VcsEngine {
    pub fn new() -> Self {
        Self {
            runner: GitRunner::default(),
        }
    }

    pub fn fast_read_head_and_ref(
        repo_dir: &Path,
        ref_name: Option<&str>,
    ) -> Result<HeadSnapshot, VcsError> {
        fast_read::fast_read_head_and_ref(repo_dir, ref_name)
    }

    pub fn resolve_git_dir_layout(path: &Path) -> Result<GitDirLayout, VcsError> {
        fast_read::resolve_git_dir_layout(path)
    }

    pub fn has_git_root_marker(dir: &Path) -> bool {
        fast_read::has_git_root_marker(dir)
    }

    pub fn is_git_repository_fast(path: &Path) -> bool {
        fast_read::resolve_git_dir_layout(path).is_ok()
    }

    pub fn load_coop_project_config(
        repo_dir: &Path,
        git_ref: Option<&str>,
    ) -> Result<Option<CoopProjectConfig>, VcsError> {
        project_config::load_coop_project_config(repo_dir, git_ref)
    }

    pub async fn is_git_repository(&self, cwd: &Path) -> Result<bool, VcsError> {
        self.runner.is_git_repository(cwd).await
    }

    pub async fn read_porcelain_status(&self, cwd: &Path) -> Result<WorkspaceStatus, VcsError> {
        status::read_porcelain_status(&self.runner, cwd).await
    }

    pub async fn capture_checkpoint(
        &self,
        cwd: &Path,
        scope_id: &str,
        ordinal: u64,
    ) -> Result<CapturedCheckpoint, VcsError> {
        checkpoint::capture_checkpoint(&self.runner, cwd, scope_id, ordinal).await
    }

    pub async fn diff_checkpoints(
        &self,
        cwd: &Path,
        from_ref: &str,
        to_ref: &str,
    ) -> Result<CheckpointDiff, VcsError> {
        diff_restore::diff_checkpoints(&self.runner, cwd, from_ref, to_ref).await
    }

    pub async fn restore_checkpoint(
        &self,
        cwd: &Path,
        checkpoint_ref: &str,
    ) -> Result<(), VcsError> {
        diff_restore::restore_checkpoint(&self.runner, cwd, checkpoint_ref).await
    }

    pub async fn delete_checkpoint_ref(
        &self,
        cwd: &Path,
        scope_id: &str,
        ordinal: u64,
    ) -> Result<(), VcsError> {
        let reference = checkpoint_ref_for_scope(scope_id, ordinal);
        if let Some(oid) = self.runner.rev_parse_opt(cwd, &reference, &[]).await? {
            self.runner
                .run_git(
                    cwd,
                    &["update-ref".into(), "--no-deref".into(), "-d".into(), reference, oid],
                    &[],
                    false,
                )
                .await?;
        }
        Ok(())
    }

    pub async fn sync_dirty_worktree(
        &self,
        parent_cwd: &Path,
        child_cwd: &Path,
    ) -> Result<DirtySyncReport, VcsError> {
        dirty_sync::sync_dirty_worktree(&self.runner, parent_cwd, child_cwd).await
    }
}

#[cfg(test)]
mod tests;
