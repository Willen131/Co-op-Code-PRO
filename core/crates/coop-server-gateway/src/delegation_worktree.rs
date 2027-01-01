//! Git preparation runs outside the receipt transaction. Release checks the exact bound path.
use crate::{
    mcp_tools::{denied, invalid},
    scheduled::worktree::{checkout, direct_checkout, git, rollback},
    ws_rpc_shell_store::ShellStore,
};
use coop_mcp::{McpError, registry::sha256_hex};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Weak};
use tokio::sync::Mutex;

#[cfg(test)]
mod tests;

type Checked<T> = Result<T, McpError>;

type ResultValue = Checked<Value>;

fn required<'a>(args: &'a Value, key: &str) -> Checked<&'a str> {
    args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(denied)
}

fn canonical(path: &Path) -> Checked<PathBuf> {
    if !path.is_absolute() || path.parent().is_none() {
        return Err(denied());
    }
    path.canonicalize().map_err(|_| denied())
}

async fn head(path: &Path) -> Checked<String> {
    let sha = git(path, &["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .map_err(|_| invalid("Worktree isolation requires a local commit."))?;
    Ok(sha.trim().to_owned())
}

// Verify registration from the project before invoking Git inside a thread-selected path.
async fn linked(root: &Path, path: &Path) -> Checked<()> {
    let real = canonical(path)?;
    if !real.join(".git").is_file() || real == canonical(root)? {
        return Err(denied());
    }
    let records = if let Ok(list) = git(root, &["worktree", "list", "--porcelain", "-z"]).await {
        crate::workspace_roots::parse_worktree_porcelain_nul(&list)
    } else {
        let list = git(root, &["worktree", "list", "--porcelain"])
            .await
            .map_err(invalid)?;
        crate::workspace_roots::parse_worktree_porcelain_lines(&list)
    };
    if !records
        .iter()
        .skip(1)
        .filter_map(|fields| fields.first()?.strip_prefix("worktree "))
        .any(|p| canonical(Path::new(p)).is_ok_and(|p| p == real))
    {
        return Err(denied());
    }
    let common = git(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    .map_err(invalid)?;
    let root_common = coop_vcs::resolve_git_dir_layout(root)
        .map(|l| l.common_dir)
        .map_err(|_| denied())?;
    if !crate::workspace_roots::same_path(Path::new(common.trim_end()), &root_common) {
        return Err(denied());
    }
    Ok(())
}

struct Checkout {
    root: PathBuf,
    dest: String,
    branch: String,
    base: String,
}

impl Checkout {
    async fn verify(&self, home: &Path) -> Checked<()> {
        let path = Path::new(&self.dest);
        let settings = crate::ws_rpc_settings::SettingsStore::open(home).snapshot();
        if !crate::workspace_roots::is_managed_worktree(path, home, &settings) {
            return Err(denied());
        }
        linked(&self.root, path).await?;
        let branch = git(path, &["symbolic-ref", "HEAD"])
            .await
            .map_err(invalid)?;
        if branch.trim_end() != format!("refs/heads/{}", self.branch)
            || head(path).await? != self.base
        {
            return Err(denied());
        }
        Ok(())
    }

    // Dirty sync belongs to this newly created checkout. A committed binding takes precedence.
    async fn discard_unbound(&self, shell: &ShellStore) {
        if self.verify(shell.home_dir()).await.is_err() {
            return;
        }
        if matches!(shell.sqlite().read(|db| Ok(db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                WHERE deleted_at IS NULL AND
                CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.worktreePath') END=?1)
             AND NOT EXISTS(SELECT 1 FROM projection_projects WHERE deleted_at IS NULL AND workspace_root=?1)",
            [&self.dest], |r| r.get::<_,bool>(0))?)), Ok(true)) {
            rollback(&self.root, &self.dest, &self.branch, &self.base).await;
        }
    }

    async fn prepare(&self, home: &Path, source: &Path, sync: bool) -> ResultValue {
        self.verify(home).await?;
        let mut result = json!({"branch":self.branch,"worktreePath":self.dest,"baseRef":self.base,
            "syncDirtyWorktree":sync});
        if sync {
            let report = coop_vcs::VcsEngine::new()
                .sync_dirty_worktree(source, Path::new(&self.dest))
                .await
                .map_err(|_| invalid("Cannot synchronize the parent checkout."))?;
            if report.baseline_head_oid.as_ref() != Some(&self.base) {
                return Err(denied());
            }
            result["dirtySync"] = json!({"copied":report.synced_files.len(),
                "deleted":report.deleted_files.len(),"skippedLarge":report.skipped_large_files.len(),
                "skippedUnsafe":report.skipped_unsafe_files.len()});
            self.verify(home).await?;
        }
        if head(source).await? != self.base {
            return Err(invalid(
                "Parent commit changed during worktree preparation.",
            ));
        }
        Ok(result)
    }
}

pub(crate) fn dispatch_error(shell: &ShellStore, parent: &str) -> McpError {
    let message = shell
        .sqlite()
        .read(|db| coop_server_runtime::delegation_limit_message(db, parent));
    if let Ok(Some(message)) = message {
        invalid(&message)
    } else {
        invalid("Delegation refused. Check the active run, mode and provider.")
    }
}

// Linked checkouts of one repository share a common Git directory and refs.
fn repository_lock(root: &Path) -> Checked<Arc<Mutex<()>>> {
    type Locks = std::collections::HashMap<PathBuf, Weak<Mutex<()>>>;
    static LOCKS: LazyLock<parking_lot::Mutex<Locks>> = LazyLock::new(Default::default);
    let layout = coop_vcs::resolve_git_dir_layout(root).map_err(|_| denied())?;
    let key = canonical(&layout.common_dir)?;
    let mut locks = LOCKS.lock();
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    Ok(lock)
}

pub(crate) async fn dispatch(
    shell: &ShellStore,
    parent: &Value,
    mut cmd: Value,
    sync: bool,
    direct: Option<&(dyn Fn() -> Checked<()> + Sync)>,
) -> ResultValue {
    let authorize = || direct.map_or(Ok(()), |check| check());
    let key = required(&cmd, "commandId")?.to_owned();
    let parent_id = required(&cmd, "parentThreadId")?.to_owned();
    let replay = || {
        shell
            .sqlite()
            .read(|db| {
                let sql = "SELECT result_sequence FROM orchestration_command_receipts
                    WHERE command_id=?1 AND command_type='delegated_task.request'
                    AND aggregate_id=?2 AND status='accepted'";
                Ok(db
                    .query_row(sql, (&key, &parent_id), |r| r.get::<_, i64>(0))
                    .optional()?)
            })
            .map_err(|_| denied())
    };
    if let Some(sequence) = replay()? {
        return Ok(json!({"sequence":sequence}));
    }
    shell
        .check_delegation(&cmd["modelSelection"])
        .map_err(|_| invalid("Target provider unavailable."))?;
    let project = required(parent, "projectId")?;
    let root = PathBuf::from(shell.sqlite().read(|db| Ok(db.query_row(
        "SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",
        [project], |r| r.get::<_,String>(0))?)).map_err(|_|denied())?);
    if !root.is_absolute()
        || !coop_vcs::has_git_root_marker(&root)
        || canonical(shell.home_dir())?.starts_with(canonical(&root)?)
    {
        return Err(invalid(
            "Isolation requires a Git project and a separate worktree directory.",
        ));
    }
    let lock = repository_lock(&root)?;
    let _serial = lock.lock().await;
    authorize()?;
    if let Some(sequence) = replay()? {
        return Ok(json!({"sequence":sequence}));
    }
    let source = if parent["worktreePath"].is_null() {
        root.as_path()
    } else {
        let path = Path::new(required(parent, "worktreePath")?);
        linked(&root, path).await?;
        path
    };
    let base = head(source).await?;
    // Competing retries cannot create a second dirty checkout for the same command.
    let branch = format!("coop/delegate-{}", &sha256_hex(&key)[..24]);
    let created = if direct.is_some() {
        direct_checkout(shell.home_dir(), source, &branch).await
    } else {
        checkout(shell.home_dir(), &root, &branch, &base, false).await
    };
    let dest = match created {
        Ok((dest, actual, _)) if actual != base => {
            rollback(&root, &dest, &branch, &actual).await;
            return Err(invalid(
                "Parent commit changed during worktree preparation.",
            ));
        }
        Ok((dest, _, _)) => dest,
        Err(err) => return Err(invalid(err)),
    };
    let tree = Checkout {
        root: root.clone(),
        dest,
        branch,
        base,
    };
    let info = match tree.prepare(shell.home_dir(), source, sync).await {
        Ok(info) => info,
        Err(err) => {
            tree.discard_unbound(shell).await;
            return Err(err);
        }
    };
    cmd["workspaceStrategy"] = json!({"type":"existing_worktree","worktreePath":tree.dest,
        "branch":tree.branch, "delegation":{"projectId":project,"workspaceRoot":root,
        "parentWorktreePath":parent["worktreePath"],"checkout":info}});
    let result = tree.commit(shell, &cmd, authorize);
    if !result
        .as_ref()
        .is_ok_and(|receipt| receipt.get("worktree").is_some())
    {
        tree.discard_unbound(shell).await;
    }
    result
}

impl Checkout {
    // Called under the ShellStore mutation lock. A parent stop can interrupt preparation
    // before fail commits. A release (even with a different command ID) creates a scope.
    fn can_unbind(&self, shell: &ShellStore, child: &str, run: &str, failed: bool) -> bool {
        matches!(
            shell.sqlite().read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
                        WHERE thread_id=?1 AND run_id=?2
                          AND (status='interrupted' OR (?3 AND status='failed'))
                          AND json_extract(payload_json,'$.workspacePreparation.type')='existing_worktree'
                          AND json_extract(payload_json,'$.workspacePreparation.worktreePath')=?4
                          AND json_extract(payload_json,'$.workspacePreparation.branch')=?5)
                     AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
                        WHERE thread_id=?1 AND run_id<>?2)
                     AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes
                        WHERE thread_id=?1 AND run_id=?2)",
                    (child, run, failed, &self.dest, &self.branch),
                    |r| r.get::<_, bool>(0),
                )?)
            }),
            Ok(true)
        )
    }

    // A receipt may have won in a different process. Only bind and release the
    // path actually assigned to this run. Discard any losing checkout.
    fn commit(
        &self,
        shell: &ShellStore,
        cmd: &Value,
        authorize: impl Fn() -> Checked<()>,
    ) -> ResultValue {
        let key = required(cmd, "commandId")?;
        let child = format!("thread:delegated-task:{key}");
        let run = format!("run:{key}");
        let parent = required(cmd, "parentThreadId")?;
        authorize()?;
        let receipt = shell
            .dispatch_delegation_checked(cmd, &|| authorize().is_ok())
            .map_err(|_| dispatch_error(shell, parent))?;
        let assigned = shell
            .sqlite()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT json_extract(payload_json,'$.workspacePreparation.worktreePath')
                 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
                    (&child, &run),
                    |r| r.get::<_, String>(0),
                )?)
            })
            .map_err(|_| denied());
        if assigned.as_ref().is_ok_and(|dest| dest != &self.dest) {
            return Ok(receipt);
        }
        let bind = json!({"type":"thread.metadata.update","commandId":format!("{key}:bind"),
            "threadId":child,"expectedBranch":null,"expectedWorktreePath":null,
            "branch":self.branch,"worktreePath":self.dest});
        let release = json!({"type":"prepared-run.release","commandId":format!("{key}:release"),
            "threadId":child,"runId":run});
        let failed = |_| invalid("Could not start the isolated child.");
        let mut bound = false;
        let start = (|| {
            assigned?;
            authorize()?;
            shell.dispatch_command(&bind).map_err(failed)?;
            bound = true;
            authorize()?;
            shell
                .dispatch_delegation_checked(&release, &|| authorize().is_ok())
                .map_err(failed)
        })();
        if start.is_err() {
            let failed = shell.dispatch_command(
                &json!({"type":"prepared-run.fail","commandId":format!("{key}:fail"),
                "threadId":child,"runId":run,"failure":{"class":"validation_error","code":null,
                "message":"Could not bind the isolated checkout.","retryable":false}}),
            );
            if bound {
                let unbind = json!({"type":"thread.metadata.update",
                    "commandId":format!("{key}:unbind"),"threadId":child,
                    "expectedBranch":self.branch,"expectedWorktreePath":self.dest,
                    "worktreePath":null,"branch":null});
                let _ = shell.dispatch_delegation_checked(&unbind, &|| {
                    self.can_unbind(shell, &child, &run, failed.is_ok())
                });
            }
        }
        start.map(|mut result| {
            result["worktree"] = cmd["workspaceStrategy"]["delegation"]["checkout"].clone();
            result
        })
    }
}
