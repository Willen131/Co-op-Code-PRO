//! Storage cleanup (`storageCleanup.ts` + `attachmentStore.ts`):
//! 5 worktree retention rules, retryable Windows directory removal, log/artifact TTL,
//! pending/partial attachment GC, and tombstoned checkpoint ref GC (`--no-deref`).

#[path = "cleanup_refs.rs"]
mod refs;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use coop_primitives::strip_win32_verbatim_prefix;
use serde::{Deserialize, Serialize};

use crate::SandboxError;
use crate::fs_util::is_symlink_or_reparse_point;
pub use crate::fs_util::{canonical_path_key, is_managed_worktree_checkout, unlink_internal_links};

pub use refs::{
    AttachmentSweepReport, CHECKPOINT_INDEX_DIR, CheckpointRefSweepReport,
    PARTIAL_UPLOAD_MAX_AGE_MS, PENDING_ATTACHMENT_MAX_AGE_MS, TombstonedCheckpointTarget,
    checkpoint_index_directory, clean_tombstoned_checkpoint_refs, is_valid_checkpoint_ordinal,
    sweep_stale_pending_attachments, tombstoned_ref_prefixes,
};

pub const DAY_MS: u64 = 86_400_000;
/// Gives settle scripts time to open terminals that protect the worktree.
pub const SETTLE_SCRIPT_GRACE_MS: u64 = 60_000;
/// Gives newly created worktrees time before their thread row is persisted.
pub const ORPHAN_WORKTREE_GRACE_MS: u64 = 60 * 60 * 1_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CheckpointIndexOwner {
    Live,
    Deleted,
    Orphan,
}

impl CheckpointIndexOwner {
    pub fn eligible(self, meta: &fs::Metadata, now: std::time::SystemTime) -> bool {
        // coop-vcs touches atime only. A fresh capture can precede its scope projection.
        let ttl = match self {
            Self::Live => return false,
            Self::Deleted => Duration::from_secs(60 * 60),
            Self::Orphan => Duration::from_secs(14 * 24 * 60 * 60),
        };
        let (Ok(access), Ok(modified)) = (meta.accessed(), meta.modified()) else {
            return false;
        };
        now.duration_since(access.max(modified))
            .is_ok_and(|age| age > ttl)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeCleanupRules {
    pub after_days: Option<u32>,
    pub settled_after_days: Option<u32>,
    pub on_merge: bool,
    pub on_delete: bool,
    pub unchanged: bool,
}

impl WorktreeCleanupRules {
    pub fn any_enabled(&self) -> bool {
        self.after_days.is_some()
            || self.settled_after_days.is_some()
            || self.on_merge
            || self.on_delete
            || self.unchanged
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeCandidate {
    pub path: PathBuf,
    pub thread_id: String,
    pub deleted: bool,
    pub archived: bool,
    pub branch: Option<String>,
    pub is_scratch: bool,
    pub activity_at_ms: u64,
    pub settled_at_ms: Option<u64>,
    pub updated_at_ms: u64,
    pub is_idle: bool,
    pub has_open_terminal: bool,
    pub protected_by_relay_chain: bool,
    pub shared_without_owner: bool,
    pub is_merged: bool,
    pub is_unchanged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeDecision {
    Remove { reason: String },
    Keep { reason: String, wait_for_stop: bool },
}

pub fn is_orphan_worktree_eligible(mtime_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(mtime_ms) >= ORPHAN_WORKTREE_GRACE_MS
}

pub fn evaluate_worktree_retention(
    candidate: &WorktreeCandidate,
    rules: &WorktreeCleanupRules,
    now_ms: u64,
) -> WorktreeDecision {
    let keep = |reason: &str, wait_for_stop: bool| WorktreeDecision::Keep {
        reason: reason.to_owned(),
        wait_for_stop,
    };
    if candidate.deleted && !rules.on_delete {
        return keep("No rules apply", false);
    }
    if candidate.protected_by_relay_chain {
        return keep("Protected for active relay chain", false);
    }
    if candidate.shared_without_owner {
        return keep("Shared by multiple threads", false);
    }
    if !candidate.is_idle {
        return keep("Thread is running or has pending work", true);
    }
    if candidate.branch.is_none() && !candidate.is_scratch {
        return keep("Thread has no branch", false);
    }
    if candidate.has_open_terminal {
        return keep("Open terminal", true);
    }
    if candidate.settled_at_ms.is_some()
        && now_ms.saturating_sub(candidate.updated_at_ms.max(candidate.activity_at_ms))
            < SETTLE_SCRIPT_GRACE_MS
    {
        return keep("Settled moments ago", true);
    }
    evaluate_five_retention_rules(candidate, rules, now_ms)
}

fn evaluate_five_retention_rules(
    candidate: &WorktreeCandidate,
    rules: &WorktreeCleanupRules,
    now_ms: u64,
) -> WorktreeDecision {
    let inactive_ms = now_ms.saturating_sub(candidate.activity_at_ms);
    let old = !candidate.deleted
        && rules
            .after_days
            .is_some_and(|days| inactive_ms > u64::from(days).saturating_mul(DAY_MS));
    let settled_for_ms = candidate
        .settled_at_ms
        .map(|s| now_ms.saturating_sub(s.max(candidate.activity_at_ms)));
    let settled_due = settled_for_ms
        .zip(rules.settled_after_days)
        .is_some_and(|(elapsed, days)| elapsed >= u64::from(days).saturating_mul(DAY_MS));
    let unchanged_applies =
        rules.unchanged && (candidate.settled_at_ms.is_some() || candidate.archived);

    if candidate.deleted && rules.on_delete {
        return WorktreeDecision::Remove {
            reason: String::from("Thread was deleted"),
        };
    }
    if old {
        return WorktreeDecision::Remove {
            reason: format!("Inactive for {} days", inactive_ms / DAY_MS),
        };
    }
    if settled_due && let Some(elapsed) = settled_for_ms {
        return WorktreeDecision::Remove {
            reason: format!("Settled for {} days", elapsed / DAY_MS),
        };
    }
    if !candidate.is_scratch {
        if rules.on_merge && candidate.is_merged {
            return WorktreeDecision::Remove {
                reason: String::from("Branch was merged"),
            };
        }
        if unchanged_applies && candidate.is_unchanged {
            return WorktreeDecision::Remove {
                reason: String::from("No commits beyond default branch"),
            };
        }
    }
    let reason = if !candidate.deleted
        && let Some(days) = rules.after_days
    {
        format!("Inactive for {} of {days} days", inactive_ms / DAY_MS)
    } else if let Some(days) = rules.settled_after_days {
        match settled_for_ms {
            None => String::from("Not settled"),
            Some(elapsed) => format!("Settled for {} of {days} days", elapsed / DAY_MS),
        }
    } else if !candidate.is_scratch && rules.on_merge {
        String::from("Not merged")
    } else if !candidate.is_scratch && unchanged_applies {
        String::from("Has commits beyond the default branch")
    } else if !candidate.is_scratch && rules.unchanged {
        String::from("Not settled")
    } else {
        String::from("No rules apply")
    };
    WorktreeDecision::Keep {
        reason,
        wait_for_stop: false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemovalRetryPolicy {
    pub max_retries: usize,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for RemovalRetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 14,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(500),
        }
    }
}

pub fn is_permission_removal_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    {
        matches!(err.raw_os_error(), Some(5))
    }
    #[cfg(not(windows))]
    {
        matches!(err.raw_os_error(), Some(1 | 13))
    }
}

/// Classifies `EBUSY`, `EPERM`, `EACCES`, `ENOTEMPTY` (and Win32 equivalents) as retryable.
pub fn is_retryable_removal_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::DirectoryNotEmpty
            | io::ErrorKind::ResourceBusy
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_ACCESS_DENIED(5), ERROR_SHARING_VIOLATION(32), ERROR_LOCK_VIOLATION(33),
        // ERROR_DIR_NOT_EMPTY(145), ERROR_BUSY(170)
        matches!(err.raw_os_error(), Some(5 | 32 | 33 | 145 | 170))
    }
    #[cfg(not(windows))]
    {
        // EPERM(1), EACCES(13), EBUSY(16), ENOTEMPTY(39/66)
        matches!(err.raw_os_error(), Some(1 | 13 | 16 | 39 | 66))
    }
}

fn strip_read_only_attributes(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(meta) = fs::symlink_metadata(&dir) {
            if is_symlink_or_reparse_point(&meta) {
                continue;
            }
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(&dir, perms);
            }
            if meta.is_dir()
                && let Ok(rd) = fs::read_dir(&dir)
            {
                for entry in rd.flatten() {
                    stack.push(entry.path());
                }
            }
        }
    }
}

pub async fn remove_dir_with_retry(
    path: &Path,
    policy: RemovalRetryPolicy,
) -> Result<(), SandboxError> {
    let _ = unlink_internal_links(path);
    let mut backoff = policy.initial_backoff;
    let mut strip_readonly_next = false;
    let total_attempts = policy.max_retries.saturating_add(1);
    for attempt in 1..=total_attempts {
        if strip_readonly_next {
            strip_readonly_next = false;
            strip_read_only_attributes(path);
            let _ = unlink_internal_links(path);
        }
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) if is_retryable_removal_error(&err) && attempt < total_attempts => {
                if is_permission_removal_error(&err) {
                    strip_readonly_next = true;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff.saturating_mul(2)).min(policy.max_backoff);
            }
            Err(err) if is_retryable_removal_error(&err) => {
                return Err(SandboxError::CleanupRetryExhausted {
                    path: path.to_path_buf(),
                    attempts: attempt,
                    reason: err.to_string(),
                });
            }
            Err(source) => {
                return Err(SandboxError::Io {
                    operation: "remove_dir_all",
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSweepReport {
    pub files_removed: usize,
    pub bytes_freed: u64,
}

/// Matches rotated log filenames `*.log.<digits>` and `*.ndjson.<digits>`.
pub fn is_rotated_log_filename(name: &str) -> bool {
    let Some((prefix, digits)) = name.rsplit_once('.') else {
        return false;
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let lower_prefix = prefix.to_ascii_lowercase();
    lower_prefix.ends_with(".log") || lower_prefix.ends_with(".ndjson")
}

fn normalized_real_string(path: &Path) -> String {
    let raw = strip_win32_verbatim_prefix(&path.to_string_lossy()).into_owned();
    let unified = raw.replace('\\', "/");
    if cfg!(windows) {
        unified.to_ascii_lowercase()
    } else {
        unified
    }
}

pub fn clean_expired_files(
    root: &Path,
    days: u32,
    now_ms: u64,
    rotated_logs: bool,
) -> Result<FileSweepReport, SandboxError> {
    let mut report = FileSweepReport::default();
    if !root.exists() {
        return Ok(report);
    }
    let real_root = fs::canonicalize(root).map_err(|source| SandboxError::Io {
        operation: "canonicalize",
        path: root.to_path_buf(),
        source,
    })?;
    let Some(parent) = root.parent() else {
        return Ok(report);
    };
    let Some(file_name) = root.file_name() else {
        return Ok(report);
    };
    let real_parent = fs::canonicalize(parent).map_err(|source| SandboxError::Io {
        operation: "canonicalize",
        path: parent.to_path_buf(),
        source,
    })?;
    if normalized_real_string(&real_root) != normalized_real_string(&real_parent.join(file_name)) {
        return Ok(report);
    }
    let cutoff_ms = now_ms.saturating_sub(u64::from(days).saturating_mul(DAY_MS));
    let real_root_key = normalized_real_string(&real_root);
    let mut dirs = vec![real_root];
    while let Some(dir) = dirs.pop() {
        let rd = fs::read_dir(&dir).map_err(|source| SandboxError::Io {
            operation: "read_dir",
            path: dir.clone(),
            source,
        })?;
        for entry in rd.flatten() {
            let target = entry.path();
            let Ok(meta) = fs::symlink_metadata(&target) else {
                continue;
            };
            if is_symlink_or_reparse_point(&meta) {
                continue;
            }
            let Ok(real_target) = fs::canonicalize(&target) else {
                continue;
            };
            let target_key = normalized_real_string(&real_target);
            if target_key != normalized_real_string(&target)
                || !target_key.starts_with(&format!("{real_root_key}/"))
            {
                continue;
            }
            if meta.is_dir() && rotated_logs {
                dirs.push(real_target);
            } else if meta.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if rotated_logs && !is_rotated_log_filename(&name) {
                    continue;
                }
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .and_then(|d| u64::try_from(d.as_millis()).ok());
                if mtime_ms.is_some_and(|m| m < cutoff_ms) && fs::remove_file(&real_target).is_ok()
                {
                    report.files_removed += 1;
                    report.bytes_freed = report.bytes_freed.saturating_add(meta.len());
                }
            }
        }
    }
    Ok(report)
}

#[derive(Debug, Clone, Default)]
pub struct StorageCleaner {
    retry_policy: RemovalRetryPolicy,
}

impl StorageCleaner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_retry_policy(retry_policy: RemovalRetryPolicy) -> Self {
        Self { retry_policy }
    }

    pub fn evaluate_worktree(
        &self,
        candidate: &WorktreeCandidate,
        rules: &WorktreeCleanupRules,
        now_ms: u64,
    ) -> WorktreeDecision {
        evaluate_worktree_retention(candidate, rules, now_ms)
    }

    pub fn is_orphan_eligible(&self, mtime_ms: u64, now_ms: u64) -> bool {
        is_orphan_worktree_eligible(mtime_ms, now_ms)
    }

    pub async fn remove_directory(&self, path: &Path) -> Result<(), SandboxError> {
        remove_dir_with_retry(path, self.retry_policy).await
    }

    pub fn clean_rotated_logs(
        &self,
        logs_dir: &Path,
        days: u32,
        now_ms: u64,
    ) -> Result<FileSweepReport, SandboxError> {
        clean_expired_files(logs_dir, days, now_ms, true)
    }

    pub fn clean_browser_artifacts(
        &self,
        artifacts_dir: &Path,
        days: u32,
        now_ms: u64,
    ) -> Result<FileSweepReport, SandboxError> {
        clean_expired_files(artifacts_dir, days, now_ms, false)
    }

    pub fn sweep_stale_attachments(
        &self,
        attachments_dir: &Path,
        now_ms: u64,
    ) -> Result<AttachmentSweepReport, SandboxError> {
        sweep_stale_pending_attachments(attachments_dir, now_ms)
    }

    pub async fn clean_tombstoned_checkpoint_refs(
        &self,
        target: &TombstonedCheckpointTarget,
    ) -> Result<CheckpointRefSweepReport, SandboxError> {
        clean_tombstoned_checkpoint_refs(target).await
    }
}
