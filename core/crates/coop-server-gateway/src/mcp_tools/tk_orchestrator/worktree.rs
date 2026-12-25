//! Git preparation runs outside the receipt transaction. Release checks the exact bound path.
use super::*;
use crate::scheduled::worktree::{checkout, git, rollback};
use std::path::{Path, PathBuf};

type Checked<T> = Result<T, McpError>;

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
    let list = git(root, &["worktree", "list", "--porcelain", "-z"])
        .await
        .map_err(invalid)?;
    if !list
        .split('\0')
        .filter_map(|s| s.strip_prefix("worktree "))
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

    // A failed dispatch can still leave edits, ignored files or a checkout adopted by another thread.
    async fn discard_unbound(&self, shell: &ShellStore) {
        if self.verify(shell.home_dir()).await.is_err() {
            return;
        }
        let clean = git(
            Path::new(&self.dest),
            &[
                "status",
                "--porcelain",
                "--ignored",
                "--untracked-files=all",
            ],
        )
        .await
        .is_ok_and(|s| s.is_empty());
        if clean && matches!(shell.sqlite().read(|db| Ok(db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                WHERE deleted_at IS NULL AND json_extract(payload_json,'$.worktreePath')=?1)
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

pub(super) async fn dispatch(
    shell: &ShellStore,
    parent: &Value,
    mut cmd: Value,
    sync: bool,
) -> Checked<()> {
    let key = required(&cmd, "commandId")?.to_owned();
    let child = format!("thread:delegated-task:{key}");
    let run = format!("run:{key}");
    let replay =
        || {
            shell
                .sqlite()
                .read(|db| {
                    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1
         AND command_type='delegated_task.request' AND aggregate_id=?2 AND status='accepted')",
        (&key,cmd["parentThreadId"].as_str()), |r| r.get::<_,bool>(0))?)
                })
                .map_err(|_| denied())
        };
    if replay()? {
        return Ok(());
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
    let dest = match checkout(shell.home_dir(), &root, &branch, &base, false).await {
        Ok((dest, _, _)) => dest,
        Err(_) if replay()? => return Ok(()),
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
    if shell.dispatch_command(&cmd).is_err() {
        tree.discard_unbound(shell).await;
        return Err(invalid(
            "Isolated delegation refused. Check the active parent run and permissions.",
        ));
    }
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
        .map_err(|_| denied())?;
    if assigned != tree.dest {
        tree.discard_unbound(shell).await;
        return Ok(());
    }
    let bind = json!({"type":"thread.metadata.update","commandId":format!("{key}:bind"),
        "threadId":child,"expectedBranch":null,"expectedWorktreePath":null,
        "branch":tree.branch,"worktreePath":tree.dest});
    let release = json!({"type":"prepared-run.release","commandId":format!("{key}:release"),
        "threadId":child,"runId":run});
    if shell
        .dispatch_command(&bind)
        .and_then(|_| shell.dispatch_command(&release))
        .is_err()
    {
        let _ = shell.dispatch_command(
            &json!({"type":"prepared-run.fail","commandId":format!("{key}:fail"),
            "threadId":child,"runId":run,"failure":{"class":"validation_error","code":null,
            "message":"Could not bind the isolated checkout.","retryable":false}}),
        );
        tree.discard_unbound(shell).await;
        return Err(invalid("Could not start the isolated child."));
    }
    Ok(())
}
