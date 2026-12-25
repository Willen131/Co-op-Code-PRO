//! @layer L2
//! @purpose Read-only path guards, empty-workspace sandboxes, shadow home sync and storage cleanup
//! @invariants Deny-by-default path guard; never imports another L2 crate
//! @public-surface ReadOnlyGuard, EmptySandboxManager, ShadowHomeSynchronizer, StorageCleaner, SandboxError, canonical_path_key, is_managed_worktree_checkout, unlink_internal_links

pub mod cleanup;
pub mod empty_workspace;
mod fs_util;
pub mod readonly_guard;
pub mod shadow_home;

use std::path::PathBuf;

pub use cleanup::{
    AttachmentSweepReport, CheckpointRefSweepReport, FileSweepReport, RemovalRetryPolicy,
    StorageCleaner, TombstonedCheckpointTarget, WorktreeCandidate, WorktreeCleanupRules,
    WorktreeDecision, canonical_path_key, is_managed_worktree_checkout, unlink_internal_links,
};
pub use empty_workspace::{EmptySandboxManager, resolve_read_only_empty_workspace_path};
pub use readonly_guard::{
    ReadOnlyGuard, ReadOnlyToolRequestCheckInput, ToolRequestKind,
    extract_candidate_paths_from_tool_input, is_allowed_read_only_shell_command,
    is_allowed_segment, is_blocked_read_only_path_access, is_blocked_read_only_tool_request,
    is_path_inside_dir, normalize_path_for_guard, parse_command_segments,
};
pub use shadow_home::{
    HealReport, SHADOW_MANIFEST_FILE, ShadowFileStamp, ShadowHomeSynchronizer, ShadowLinkKind,
    ShadowLinkResult, ShadowManifest, ShadowMirrorRefresh, ShadowSyncReport,
    is_shadow_local_database_entry, is_shadow_transient_entry, is_shadow_unlinkable_entry,
    sanitize_codex_config_toml,
};

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("path denied by sandbox policy: {path}")]
    DeniedPath { path: String },
    #[error("command denied by read-only sandbox policy: {command} ({reason})")]
    DeniedCommand { command: String, reason: String },
    #[error("unsafe read-only empty workspace path '{path}': {reason}")]
    UnsafeWorkspacePath { path: String, reason: String },
    #[error("shadow home path '{shadow_home}' conflicts with shared home '{shared_home}'")]
    ShadowHomePathConflict {
        shared_home: PathBuf,
        shadow_home: PathBuf,
    },
    #[error(
        "shadow home entry '{entry_name}' at '{link_path}' already exists and is not a symlink (target '{target_path}')"
    )]
    ShadowHomeEntryConflict {
        entry_name: String,
        link_path: PathBuf,
        target_path: PathBuf,
    },
    #[error("shadow home private entry '{entry_name}' at '{path}' must be a real file, not a link")]
    ShadowHomePrivateEntrySymlink { entry_name: String, path: PathBuf },
    #[error("invalid shadow home manifest entry name: '{entry_name}'")]
    ShadowHomeInvalidEntryName { entry_name: String },
    #[error("cleanup failed for '{path}' after {attempts} attempts: {reason}")]
    CleanupRetryExhausted {
        path: PathBuf,
        attempts: usize,
        reason: String,
    },
    #[error("git command '{command}' failed: {detail}")]
    GitCommandFailed { command: String, detail: String },
    #[error("filesystem operation '{operation}' failed for '{path}': {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("json codec error: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Vcs(#[from] coop_vcs::VcsError),
    #[error(transparent)]
    Process(#[from] coop_process_guard::ProcessGuardError),
}
