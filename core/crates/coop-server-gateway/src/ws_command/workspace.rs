//! Checkout and worktree setup script execution, supporting `coop-code.json` and async setup streams.
use super::*;
use crate::scheduled::worktree;
use rusqlite::OptionalExtension;
use std::collections::HashSet;
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub(super) struct Checkout {
    pub(super) root: PathBuf,
    pub(super) path: String,
    pub(super) branch: String,
    pub(super) sha: String,
}

#[derive(Clone)]
pub(super) struct SetupScriptSpec {
    pub(super) command: String,
    pub(super) async_run: bool,
}

fn run<T: Send>(task: impl Future<Output = T> + Send) -> Result<T, GatewayError> {
    crate::workspace_roots::block_on_runtime(task).map_err(bad)
}

impl Checkout {
    pub(super) fn rollback(&self) {
        let _ = run(worktree::rollback(&self.root, &self.path, &self.branch, &self.sha));
    }

    pub(super) async fn rollback_async(&self) {
        worktree::rollback(&self.root, &self.path, &self.branch, &self.sha).await;
    }
}

pub(super) fn collect_setup_scripts(
    db_scripts_json: &str,
    root: &Path,
    git_ref: Option<&str>,
) -> Result<Vec<SetupScriptSpec>, GatewayError> {
    let scripts: Vec<Value> = serde_json::from_str(db_scripts_json).map_err(|e| bad(e.to_string()))?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in scripts.iter().filter(|s| s["runOnWorktreeCreate"] == true) {
        let cmd = required_str(s, "command")?;
        if seen.insert(cmd.clone()) {
            out.push(SetupScriptSpec {
                command: cmd,
                async_run: s["async"].as_bool().unwrap_or(false),
            });
        }
    }
    let repo_cfg = coop_vcs::load_coop_project_config(root, git_ref)
        .ok()
        .flatten()
        .or_else(|| coop_vcs::load_coop_project_config(root, None).ok().flatten());
    if let Some(cfg) = repo_cfg {
        for s in cfg.worktree_create_scripts() {
            if seen.insert(s.command.clone()) {
                out.push(SetupScriptSpec {
                    command: s.command.clone(),
                    async_run: s.is_async(),
                });
            }
        }
    }
    Ok(out)
}

fn build_setup_command(command: &str, project_root: &Path, worktree_path: &str) -> tokio::process::Command {
    #[cfg(windows)]
    let mut process = {
        let mut p = coop_process_guard::silent_tokio_command("cmd.exe");
        // Outer quotes prevent `/S` from stripping quotes around quoted executables/arguments.
        p.args(["/D", "/S", "/C"]).raw_arg(format!("\"{command}\""));
        p
    };
    #[cfg(not(windows))]
    let mut process = {
        let mut p = coop_process_guard::silent_tokio_command("/bin/sh");
        p.args(["-c", command]);
        p
    };
    let root_str = crate::workspace_roots::strip_verbatim(project_root)
        .display()
        .to_string();
    let wt_str = crate::workspace_roots::strip_verbatim(Path::new(worktree_path))
        .display()
        .to_string();
    process
        .current_dir(&wt_str)
        .env("COOP_CODE_PROJECT_ROOT", root_str)
        .env("COOP_CODE_WORKTREE_PATH", wt_str)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    process
}

pub(super) async fn run_setup_scripts(
    scripts: &[SetupScriptSpec],
    project_root: &Path,
    worktree_path: &str,
    cancel: Option<&CancellationToken>,
) -> Result<(), &'static str> {
    for script in scripts {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err("Workspace setup cancelled.");
        }
        let mut process = build_setup_command(&script.command, project_root, worktree_path);
        if script.async_run {
            if let Ok(mut child) = process.kill_on_drop(false).spawn() {
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(600), child.wait()).await;
                });
            }
            continue;
        }
        let status = match cancel {
            Some(token) => tokio::select! {
                _ = token.cancelled() => return Err("Workspace setup cancelled."),
                res = tokio::time::timeout(std::time::Duration::from_secs(600), process.status()) => res,
            },
            None => tokio::time::timeout(std::time::Duration::from_secs(600), process.status()).await,
        };
        if !matches!(status, Ok(Ok(s)) if s.success()) {
            return Err("Worktree setup script failed");
        }
    }
    Ok(())
}

pub(super) struct WorktreePrepSpec {
    pub(super) root: PathBuf,
    pub(super) db_scripts: String,
    pub(super) branch: String,
    pub(super) base_ref: String,
    pub(super) start_from_origin: bool,
}

impl ShellStore {
    pub(super) fn launch_replay(
        &self,
        command: &str,
        tid: &str,
        request: &Value,
    ) -> Result<Option<Value>, GatewayError> {
        let exists = self
            .sqlite
            .read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1)",
                    [command],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .map_err(|e| bad(e.to_string()))?;
        if !exists {
            return Ok(None);
        }
        let receipt = self.dispatch_command(request)?;
        Ok(Some(json!({
            "threadId": tid,
            "projection": self.thread_projection(tid)?,
            "resumed": false,
            "sequence": receipt["sequence"]
        })))
    }

    pub(super) fn validate_worktree_prep(&self, request: &Value) -> Result<WorktreePrepSpec, GatewayError> {
        let project = required_str(request, "projectId")?;
        let (dir, db_scripts) = self
            .sqlite
            .read(|db| {
                Ok(db
                    .query_row(
                        "SELECT workspace_root, scripts_json FROM projection_projects \
                         WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",
                        [project],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                    )
                    .optional()?)
            })
            .map_err(|e| bad(e.to_string()))?
            .ok_or_else(|| bad("Project unavailable"))?;
        let root = PathBuf::from(dir);
        if !root.is_absolute() || !coop_vcs::has_git_root_marker(&root) {
            return Err(bad("Project requires a Git repository"));
        }
        let strategy = &request["workspaceStrategy"];
        let branch = strategy["branch"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("coop/{}", random_hex(8)));
        if branch.starts_with('-') || branch.starts_with("refs/") {
            return Err(bad("Invalid branch"));
        }
        let base_ref = required_str(strategy, "baseRef")?;
        let _ = collect_setup_scripts(&db_scripts, &root, None)?;
        Ok(WorktreePrepSpec {
            root,
            db_scripts,
            branch,
            base_ref,
            start_from_origin: strategy["startFromOrigin"] == true,
        })
    }

    pub(super) fn checkout(&self, request: &mut Value) -> Result<Checkout, GatewayError> {
        let spec = self.validate_worktree_prep(request)?;
        let (path, sha, _) = run(worktree::checkout(
            &self.home_dir,
            &spec.root,
            &spec.branch,
            &spec.base_ref,
            spec.start_from_origin,
        ))?
        .map_err(bad)?;
        let checkout = Checkout {
            root: spec.root.clone(),
            path,
            branch: spec.branch,
            sha,
        };
        let scripts = collect_setup_scripts(&spec.db_scripts, &spec.root, Some(&checkout.sha))?;
        if let Err(err) = run(run_setup_scripts(&scripts, &spec.root, &checkout.path, None))? {
            checkout.rollback();
            return Err(bad(err));
        }
        request["worktreePath"] = json!(checkout.path);
        request["branch"] = json!(checkout.branch);
        Ok(checkout)
    }

    pub(super) fn spawn_worktree_preparation(
        self: &Arc<Self>,
        thread_id: String,
        run_id: String,
        spec: WorktreePrepSpec,
    ) {
        let shell = Arc::clone(self);
        let cancel = self.register_worktree_cancel(&thread_id);
        tokio::spawn(async move {
            emit_prep_progress(&shell, &thread_id, &run_id, "worktree").await;
            let checked = tokio::select! {
                _ = cancel.cancelled() => Err("Workspace setup cancelled."),
                res = worktree::checkout(
                    shell.home_dir(),
                    &spec.root,
                    &spec.branch,
                    &spec.base_ref,
                    spec.start_from_origin,
                ) => res,
            };
            let (path, sha, _) = match checked {
                Ok(v) => v,
                Err(msg) => {
                    emit_prep_fail(&shell, &thread_id, &run_id, msg).await;
                    shell.clear_worktree_cancel(&thread_id);
                    return;
                }
            };
            let checkout = Checkout {
                root: spec.root.clone(),
                path,
                branch: spec.branch.clone(),
                sha,
            };
            let scripts = collect_setup_scripts(&spec.db_scripts, &spec.root, Some(&checkout.sha))
                .unwrap_or_default();
            if !scripts.is_empty() {
                emit_prep_progress(&shell, &thread_id, &run_id, "setup").await;
                if let Err(msg) =
                    run_setup_scripts(&scripts, &spec.root, &checkout.path, Some(&cancel)).await
                {
                    checkout.rollback_async().await;
                    emit_prep_fail(&shell, &thread_id, &run_id, msg).await;
                    shell.clear_worktree_cancel(&thread_id);
                    return;
                }
            }
            if cancel.is_cancelled() {
                checkout.rollback_async().await;
                shell.clear_worktree_cancel(&thread_id);
                return;
            }
            let committed = bind_and_release_worktree(
                Arc::clone(&shell),
                thread_id.clone(),
                run_id.clone(),
                checkout.branch.clone(),
                checkout.path.clone(),
            )
            .await;
            if !committed {
                checkout.rollback_async().await;
            }
            shell.clear_worktree_cancel(&thread_id);
        });
    }
}

async fn emit_prep_progress(shell: &Arc<ShellStore>, tid: &str, run_id: &str, phase: &str) {
    let shell = Arc::clone(shell);
    let payload = json!({
        "type": "prepared-run.progress",
        "commandId": format!("prep-{phase}:{}", random_hex(12)),
        "threadId": tid,
        "runId": run_id,
        "phase": phase
    });
    let _ = tokio::task::spawn_blocking(move || shell.dispatch_command(&payload)).await;
}

async fn emit_prep_fail(shell: &Arc<ShellStore>, tid: &str, run_id: &str, msg: &str) {
    let shell = Arc::clone(shell);
    let payload = json!({
        "type": "prepared-run.fail",
        "commandId": format!("prep-fail:{}", random_hex(12)),
        "threadId": tid,
        "runId": run_id,
        "failure": {"class": "unknown", "message": msg, "retryable": true, "code": null}
    });
    let _ = tokio::task::spawn_blocking(move || shell.dispatch_command(&payload)).await;
}

async fn bind_and_release_worktree(
    shell: Arc<ShellStore>,
    tid: String,
    run_id: String,
    branch: String,
    worktree_path: String,
) -> bool {
    tokio::task::spawn_blocking(move || {
        let still_preparing = shell
            .sqlite
            .read(|db| {
                Ok(db
                    .query_row(
                        "SELECT status='preparing' FROM orchestration_v2_projection_runs \
                         WHERE thread_id=?1 AND run_id=?2",
                        (&tid, &run_id),
                        |r| r.get::<_, bool>(0),
                    )
                    .optional()?
                    .unwrap_or(false))
            })
            .unwrap_or(false);
        if !still_preparing {
            return false;
        }
        let bind = shell.dispatch_command(&json!({
            "type": "thread.metadata.update",
            "commandId": format!("prep-bind:{}", random_hex(12)),
            "threadId": tid,
            "branch": branch,
            "worktreePath": worktree_path
        }));
        let release = bind.and_then(|_| {
            shell.dispatch_command(&json!({
                "type": "prepared-run.release",
                "commandId": format!("prep-release:{}", random_hex(12)),
                "threadId": tid,
                "runId": run_id
            }))
        });
        if let Err(err) = release {
            let _ = shell.dispatch_command(&json!({
                "type": "prepared-run.fail",
                "commandId": format!("prep-fail:{}", random_hex(12)),
                "threadId": tid,
                "runId": run_id,
                "failure": {"class": "unknown", "message": err.to_string(), "retryable": true, "code": null}
            }));
            return false;
        }
        true
    })
    .await
    .unwrap_or(false)
}
