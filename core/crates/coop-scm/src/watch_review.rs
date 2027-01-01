use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::core::{PullRequestState, ScmError};
use coop_vcs::{CheckpointDiff, VcsEngine};

pub const SLOW_SYNC_INTERVAL_MS: u64 = 15 * 60 * 1_000;
pub const QUIET_AFTER_MS: u64 = 30 * 60 * 1_000;
pub const QUIET_SYNC_INTERVAL_MS: u64 = 5 * 60 * 1_000;
pub const CLOSED_FINAL_AFTER_MS: u64 = 24 * 60 * 60 * 1_000;
pub const FAILED_READ_BACKOFF_MS: u64 = 60 * 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrWatchUntil {
    Checks,
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRollupState {
    Pending,
    Passing,
    Failing,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrWatchWakeReason {
    ChecksSettled,
    ChecksFailed,
    Merged,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellSyncAction {
    CreatePr,
    Push,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrWatchRequest {
    pub thread_id: String,
    pub pr_url: String,
    pub is_subagent: bool,
    pub state: PullRequestState,
    pub checks_pending: bool,
    pub until: PrWatchUntil,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrWatchRecord {
    pub thread_id: String,
    pub pr_url: String,
    pub until: PrWatchUntil,
    pub checks_pending_at_start: bool,
    pub last_state: PullRequestState,
    pub last_updated_ms: u64,
    pub closed_at_ms: Option<u64>,
    pub consecutive_failures: u32,
    pub next_poll_ms: u64,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrWatchSnapshot {
    pub state: PullRequestState,
    pub checks_state: CheckRollupState,
    pub updated_ms: u64,
    pub now_ms: u64,
}

#[derive(Debug, Default)]
pub struct PrWatchEngine {
    watches: Arc<Mutex<HashMap<(String, String), PrWatchRecord>>>,
}

impl PrWatchEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn poll_interval_ms(last_updated_ms: u64, now_ms: u64) -> u64 {
        if now_ms.saturating_sub(last_updated_ms) > QUIET_AFTER_MS {
            QUIET_SYNC_INTERVAL_MS
        } else {
            SLOW_SYNC_INTERVAL_MS
        }
    }

    pub fn should_sweep(state: PullRequestState, closed_at_ms: Option<u64>, now_ms: u64) -> bool {
        match state {
            PullRequestState::Merged => false,
            PullRequestState::Closed => closed_at_ms
                .map(|at| now_ms.saturating_sub(at) < CLOSED_FINAL_AFTER_MS)
                .unwrap_or(true),
            PullRequestState::Open | PullRequestState::Draft => true,
        }
    }

    pub fn register_watch(&self, req: PrWatchRequest) -> Result<PrWatchRecord, ScmError> {
        if req.is_subagent {
            return Err(ScmError::WatchFromSubagent);
        }
        if req.state == PullRequestState::Merged {
            return Err(ScmError::PullRequestNotOpen { url: crate::transport_safe_scm_error_value(&req.pr_url) });
        }
        let key = (req.thread_id.clone(), req.pr_url.clone());
        let record = PrWatchRecord {
            thread_id: req.thread_id,
            pr_url: req.pr_url,
            until: req.until,
            checks_pending_at_start: req.checks_pending,
            last_state: req.state,
            last_updated_ms: req.now_ms,
            closed_at_ms: (req.state == PullRequestState::Closed).then_some(req.now_ms),
            consecutive_failures: 0,
            next_poll_ms: req.now_ms.saturating_add(SLOW_SYNC_INTERVAL_MS),
            active: true,
        };
        self.watches.lock().insert(key, record.clone());
        Ok(record)
    }
}

impl PrWatchEngine {
    pub fn unwatch(&self, thread_id: &str, pr_url: &str) -> bool {
        self.watches
            .lock()
            .remove(&(thread_id.to_string(), pr_url.to_string()))
            .is_some()
    }

    pub fn get_watch(&self, thread_id: &str, pr_url: &str) -> Option<PrWatchRecord> {
        self.watches
            .lock()
            .get(&(thread_id.to_string(), pr_url.to_string()))
            .cloned()
    }

    pub fn record_read_failure(&self, thread_id: &str, pr_url: &str, now_ms: u64) -> Option<u64> {
        let mut map = self.watches.lock();
        let rec = map.get_mut(&(thread_id.to_string(), pr_url.to_string()))?;
        rec.consecutive_failures = rec.consecutive_failures.saturating_add(1);
        let shift = rec.consecutive_failures.saturating_sub(1).min(10);
        let delay = FAILED_READ_BACKOFF_MS
            .saturating_mul(1u64 << shift)
            .min(SLOW_SYNC_INTERVAL_MS);
        rec.next_poll_ms = now_ms.saturating_add(delay);
        Some(rec.next_poll_ms)
    }

    pub fn evaluate_snapshot(
        &self,
        thread_id: &str,
        pr_url: &str,
        snap: &PrWatchSnapshot,
    ) -> Option<PrWatchWakeReason> {
        let mut map = self.watches.lock();
        let rec = map.get_mut(&(thread_id.to_string(), pr_url.to_string()))?;
        if !rec.active {
            return None;
        }
        rec.consecutive_failures = 0;
        rec.last_state = snap.state;
        rec.last_updated_ms = rec.last_updated_ms.max(snap.updated_ms);
        rec.next_poll_ms = snap
            .now_ms
            .saturating_add(Self::poll_interval_ms(rec.last_updated_ms, snap.now_ms));

        if snap.state == PullRequestState::Merged {
            rec.active = false;
            return Some(PrWatchWakeReason::Merged);
        }
        if snap.state == PullRequestState::Closed {
            if rec.closed_at_ms.is_none() {
                rec.closed_at_ms = Some(snap.now_ms);
            }
            if !Self::should_sweep(snap.state, rec.closed_at_ms, snap.now_ms)
                || rec.until == PrWatchUntil::Checks
            {
                rec.active = false;
                return Some(PrWatchWakeReason::Closed);
            }
            return None;
        }
        if rec.until == PrWatchUntil::Checks {
            match snap.checks_state {
                CheckRollupState::Failing => {
                    rec.active = false;
                    return Some(PrWatchWakeReason::ChecksFailed);
                }
                CheckRollupState::Passing | CheckRollupState::None
                    if rec.checks_pending_at_start =>
                {
                    rec.active = false;
                    return Some(PrWatchWakeReason::ChecksSettled);
                }
                _ => {}
            }
        }
        None
    }
}

pub fn unwrap_shell_script(input: &str) -> String {
    let Ok(wrapper) = Regex::new(r#"(?s)^\s*(?:\S*/)?(?:ba|z|da|k)?sh\s+-l?c\s+(.*)$"#) else {
        return input.to_string();
    };
    let Some(caps) = wrapper.captures(input) else {
        return input.to_string();
    };
    let raw = caps.get(1).map(|m| m.as_str()).unwrap_or(input);
    let Ok(piece) = Regex::new(r#"(?s)"((?:\\[\s\S]|[^"\\])*)"|'([^']*)'|\\([\s\S])|(\S)"#) else {
        return raw.to_string();
    };
    let mut out = String::new();
    for m in piece.captures_iter(raw) {
        if let Some(d) = m.get(1) {
            out.push_str(&d.as_str().replace("\\\"", "\"").replace("\\\\", "\\"));
        } else if let Some(s) = m.get(2) {
            out.push_str(s.as_str());
        } else if let Some(e) = m.get(3) {
            out.push_str(e.as_str());
        } else if let Some(b) = m.get(4) {
            out.push_str(b.as_str());
        }
    }
    if out.is_empty() { raw.to_string() } else { out }
}

pub fn detect_shell_sync_command(raw_command: &str) -> Option<ShellSyncAction> {
    let script = unwrap_shell_script(raw_command);
    let cleaned = strip_quotes_and_comments(&script);
    let prefix = r#"(?:^|[;&|({\n]|\b(?:do|then|else)\s)\s*(?:(?:\w+=\S*|env|time|nohup|timeout\s+\S+)\s+)*"#;
    let create_re = Regex::new(&format!(r#"{prefix}(?:gh\s+pr\s+create|glab\s+mr\s+create)(?:$|[\s;&|)])"#)).ok()?;
    let push_re = Regex::new(&format!(
        r#"{prefix}(?:git(?:\s+-[cC]\s+\S+)*\s+push|gh\s+stack\s+(?:push|submit)|cafe\s+stack\s+submit|jj\s+git\s+push)(?:$|[\s;&|)])"#
    )).ok()?;
    if create_re.is_match(&cleaned) {
        Some(ShellSyncAction::CreatePr)
    } else if push_re.is_match(&cleaned) {
        Some(ShellSyncAction::Push)
    } else {
        None
    }
}

fn strip_quotes_and_comments(script: &str) -> String {
    Regex::new(r#"(?m)'[^']*'|"(?:\\[\s\S]|[^"\\])*"|(?:^|[\s;&|(])#[^\n]*"#)
        .map(|re| re.replace_all(script, " ").into_owned())
        .unwrap_or_else(|_| script.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCommitEntry {
    pub sha: String,
    pub author: String,
    pub timestamp_secs: i64,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFileContents {
    pub path: String,
    pub git_ref: Option<String>,
    pub contents: String,
}

#[derive(Debug, Default)]
pub struct WorkspaceReviewService {
    allowed_roots: Vec<PathBuf>,
    vcs: VcsEngine,
}

fn review_git(cwd: &Path) -> tokio::process::Command {
    let mut command = coop_process_guard::silent_tokio_command("git");
    command
        .current_dir(cwd)
        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_QUARANTINE_PATH",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ] {
        command.env_remove(key);
    }
    command
}

impl WorkspaceReviewService {
    pub fn new(allowed_roots: Vec<PathBuf>) -> Self {
        Self {
            allowed_roots,
            vcs: VcsEngine::new(),
        }
    }

    pub fn allowed_roots(&self) -> &[PathBuf] {
        &self.allowed_roots
    }

    pub fn assert_workspace_bound_cwd(&self, candidate: &Path) -> Result<PathBuf, ScmError> {
        let canonical_candidate = canonicalize_with_fallback(candidate)?;
        for root in &self.allowed_roots {
            if let Ok(canonical_root) = canonicalize_with_fallback(root)
                && canonical_candidate.starts_with(&canonical_root)
            {
                return Ok(canonical_candidate);
            }
        }
        Err(ScmError::WorkspaceEscape {
            path: candidate.display().to_string(),
        })
    }

    pub async fn get_branch_commits(
        &self,
        cwd: &Path,
        base_ref: &str,
        head_ref: &str,
        max_count: usize,
    ) -> Result<Vec<ReviewCommitEntry>, ScmError> {
        let bound_cwd = self.assert_workspace_bound_cwd(cwd)?;
        if !self.vcs.is_git_repository(&bound_cwd).await.unwrap_or(false) {
            return Ok(Vec::new());
        }
        let range = format!("{}..{}", base_ref.trim(), head_ref.trim());
        let limit = format!("--max-count={}", max_count.clamp(1, 500));
        let output = review_git(&bound_cwd)
            .args(["log", &limit, "--format=%H%x1f%an%x1f%at%x1f%s", "--end-of-options", &range, "--"])
            .output()
            .await
            .map_err(|err| ScmError::Transport {
                forge: "git".into(),
                detail: err.to_string(),
            })?;
        if !output.status.success() {
            return Err(ScmError::Transport {
                forge: "git".into(),
                detail: crate::transport_safe_scm_error_value(&String::from_utf8_lossy(&output.stderr)),
            });
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let commits = stdout
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(4, '\x1f');
                let sha = fields.next()?.trim().to_string();
                let author = fields.next()?.to_string();
                let timestamp_secs = fields.next()?.trim().parse::<i64>().ok()?;
                let subject = fields.next().unwrap_or_default().to_string();
                (!sha.is_empty()).then_some(ReviewCommitEntry {
                    sha,
                    author,
                    timestamp_secs,
                    subject,
                })
            })
            .collect();
        Ok(commits)
    }

    pub async fn get_diff_preview(
        &self,
        cwd: &Path,
        from_ref: &str,
        to_ref: &str,
    ) -> Result<CheckpointDiff, ScmError> {
        let bound_cwd = self.assert_workspace_bound_cwd(cwd)?;
        if !self.vcs.is_git_repository(&bound_cwd).await.unwrap_or(false) {
            return Err(ScmError::InvalidInput {
                forge: "git".into(),
                reason: "review diff preview requires a git repository".into(),
            });
        }
        self.vcs
            .diff_checkpoints(&bound_cwd, from_ref, to_ref)
            .await
            .map_err(|err| ScmError::Transport {
                forge: "git".into(),
                detail: err.to_string(),
            })
    }
}

impl WorkspaceReviewService {
    pub async fn get_diff_file_contents(
        &self,
        cwd: &Path,
        relative_path: &str,
        git_ref: Option<&str>,
    ) -> Result<ReviewFileContents, ScmError> {
        let bound_cwd = self.assert_workspace_bound_cwd(cwd)?;
        let rel = Path::new(relative_path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
        {
            return Err(ScmError::WorkspaceEscape {
                path: relative_path.to_string(),
            });
        }
        let target = bound_cwd.join(rel);
        let canonical_target = canonicalize_with_fallback(&target)?;
        if !canonical_target.starts_with(&bound_cwd) {
            return Err(ScmError::WorkspaceEscape {
                path: relative_path.to_string(),
            });
        }
        let contents = match git_ref.map(str::trim).filter(|r| !r.is_empty()) {
            Some(rev) => {
                let spec = format!("{rev}:{relative_path}");
                let out = review_git(&bound_cwd)
                    .args(["show", "--end-of-options", &spec, "--"])
                    .output()
                    .await
                    .map_err(|err| ScmError::Transport {
                        forge: "git".into(),
                        detail: err.to_string(),
                    })?;
                if !out.status.success() {
                    return Err(ScmError::NotFound {
                        forge: "git".into(),
                        resource: spec,
                    });
                }
                String::from_utf8_lossy(&out.stdout).into_owned()
            }
            None => tokio::fs::read_to_string(&canonical_target)
                .await
                .map_err(|err| ScmError::NotFound {
                    forge: "git".into(),
                    resource: format!("{relative_path}: {err}"),
                })?,
        };
        Ok(ReviewFileContents {
            path: relative_path.to_string(),
            git_ref: git_ref.map(ToOwned::to_owned),
            contents,
        })
    }
}

fn canonicalize_with_fallback(path: &Path) -> Result<PathBuf, ScmError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|err| ScmError::Transport {
                forge: "fs".into(),
                detail: err.to_string(),
            })?
    };
    if abs.exists() {
        return std::fs::canonicalize(&abs).map_err(|err| ScmError::WorkspaceEscape {
            path: format!("{}: {err}", abs.display()),
        });
    }
    let mut existing = abs.clone();
    let mut tail = Vec::new();
    while !existing.exists() {
        if let Some(name) = existing.file_name() {
            tail.push(name.to_os_string());
        } else {
            return Ok(abs);
        }
        if !existing.pop() {
            return Ok(abs);
        }
    }
    let mut base = std::fs::canonicalize(&existing).map_err(|err| ScmError::WorkspaceEscape {
        path: format!("{}: {err}", existing.display()),
    })?;
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn review_commands_disable_hooks_prompts_and_lazy_fetches() -> Result<(), Box<dyn std::error::Error>> {
        let output = review_git(&std::env::temp_dir())
            .args([
                "-c",
                r#"alias.coop-probe=!echo "$GIT_TERMINAL_PROMPT $GIT_NO_LAZY_FETCH" && git config --get core.hooksPath"#,
                "coop-probe",
            ])
            .output()
            .await?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(std::str::from_utf8(&output.stdout)?.lines().collect::<Vec<_>>(), ["0 1", "/dev/null"]);
        Ok(())
    }

    fn req(is_subagent: bool, state: PullRequestState, checks_pending: bool, until: PrWatchUntil) -> PrWatchRequest {
        PrWatchRequest {
            thread_id: "t-1".into(),
            pr_url: "https://github.com/org/repo/pull/1".into(),
            is_subagent,
            state,
            checks_pending,
            until,
            now_ms: 1_000,
        }
    }

    #[test]
    fn rejects_subagent_and_merged_watches_and_seeds_pending() -> Result<(), ScmError> {
        let engine = PrWatchEngine::new();
        assert_eq!(engine.register_watch(req(true, PullRequestState::Open, true, PrWatchUntil::Checks)), Err(ScmError::WatchFromSubagent));
        assert!(matches!(engine.register_watch(req(false, PullRequestState::Merged, false, PrWatchUntil::Merged)), Err(ScmError::PullRequestNotOpen { .. })));
        let rec = engine.register_watch(req(false, PullRequestState::Open, true, PrWatchUntil::Checks))?;
        assert!(rec.checks_pending_at_start);
        Ok(())
    }

    #[test]
    fn evaluates_wake_triggers_cadences_and_closed_sweep_cutoff() -> Result<(), ScmError> {
        let engine = PrWatchEngine::new();
        engine.register_watch(req(false, PullRequestState::Open, true, PrWatchUntil::Checks))?;
        let snap = PrWatchSnapshot { state: PullRequestState::Open, checks_state: CheckRollupState::Passing, updated_ms: 1_000, now_ms: 2_000 };
        assert_eq!(engine.evaluate_snapshot("t-1", "https://github.com/org/repo/pull/1", &snap), Some(PrWatchWakeReason::ChecksSettled));
        assert_eq!(PrWatchEngine::poll_interval_ms(0, QUIET_AFTER_MS), SLOW_SYNC_INTERVAL_MS);
        assert_eq!(PrWatchEngine::poll_interval_ms(0, QUIET_AFTER_MS + 1), QUIET_SYNC_INTERVAL_MS);
        assert!(PrWatchEngine::should_sweep(PullRequestState::Closed, Some(0), CLOSED_FINAL_AFTER_MS - 1));
        assert!(!PrWatchEngine::should_sweep(PullRequestState::Closed, Some(0), CLOSED_FINAL_AFTER_MS));
        assert!(!PrWatchEngine::should_sweep(PullRequestState::Merged, None, 0));
        Ok(())
    }

    #[test]
    fn detects_shell_sync_commands_and_ignores_quoted_text() {
        assert_eq!(detect_shell_sync_command("gh pr create --title test"), Some(ShellSyncAction::CreatePr));
        assert_eq!(detect_shell_sync_command("glab mr create"), Some(ShellSyncAction::CreatePr));
        assert_eq!(detect_shell_sync_command("git -C repo push origin HEAD"), Some(ShellSyncAction::Push));
        assert_eq!(detect_shell_sync_command("gh stack submit"), Some(ShellSyncAction::Push));
        assert_eq!(detect_shell_sync_command("cafe stack submit"), Some(ShellSyncAction::Push));
        assert_eq!(detect_shell_sync_command("jj git push"), Some(ShellSyncAction::Push));
        assert_eq!(detect_shell_sync_command(r#"/bin/zsh -lc "echo 'gh pr create'""#), None);
        assert_eq!(detect_shell_sync_command(r#"/bin/zsh -lc "git push origin main""#), Some(ShellSyncAction::Push));
    }

    #[tokio::test]
    async fn review_service_blocks_workspace_escape() -> Result<(), Box<dyn std::error::Error>> {
        let base = std::env::temp_dir().join(format!("coop-review-test-{}", std::process::id()));
        let inside = base.join("ws");
        let outside = base.join("outside");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&inside)?;
        std::fs::create_dir_all(&outside)?;
        std::fs::write(inside.join("ok.txt"), "hello")?;
        std::fs::write(outside.join("secret.txt"), "nope")?;
        let svc = WorkspaceReviewService::new(vec![inside.clone()]);
        assert!(svc.assert_workspace_bound_cwd(&inside).is_ok());
        assert!(matches!(svc.assert_workspace_bound_cwd(&outside), Err(ScmError::WorkspaceEscape { .. })));
        let ok = svc.get_diff_file_contents(&inside, "ok.txt", None).await?;
        assert_eq!(ok.contents, "hello");
        assert!(matches!(svc.get_diff_file_contents(&inside, "../outside/secret.txt", None).await, Err(ScmError::WorkspaceEscape { .. })));
        let _ = std::fs::remove_dir_all(&base);
        Ok(())
    }
}
