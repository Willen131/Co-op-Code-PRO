//! Checkout and worktree setup script execution
//! Restricted external launches cannot run repository scripts outside provider approval
use super::*;
use crate::scheduled::worktree;
use crate::vcs_rpc::worktree_setup::{self, SetupRun};
use rusqlite::OptionalExtension;
use std::collections::HashSet;
use std::path::Path;

pub(super) struct Checkout {
    pub(super) root: PathBuf,
    pub(super) path: String,
    pub(super) branch: String,
    pub(super) sha: String,
}

#[derive(Clone)]
pub(super) struct SetupScriptSpec {
    name: String,
    pub(super) command: String,
    pub(super) async_run: bool,
}

fn run<T: Send>(task: impl Future<Output = T> + Send) -> Result<T, GatewayError> {
    crate::workspace_roots::block_on_runtime(task).map_err(bad)
}

impl Checkout {
    pub(super) fn rollback(&self) {
        let _ = run(worktree::rollback(
            &self.root,
            &self.path,
            &self.branch,
            &self.sha,
        ));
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
    let scripts: Vec<Value> =
        serde_json::from_str(db_scripts_json).map_err(|e| bad(e.to_string()))?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in scripts.iter().filter(|s| s["runOnWorktreeCreate"] == true) {
        let cmd = required_str(s, "command")?;
        if seen.insert(cmd.clone()) {
            out.push(SetupScriptSpec {
                name: s["name"].as_str().unwrap_or_default().to_owned(),
                command: cmd,
                async_run: s["async"].as_bool().unwrap_or(false),
            });
        }
    }
    let repo_cfg = coop_vcs::load_coop_project_config(root, git_ref)
        .ok()
        .flatten()
        .or_else(|| {
            coop_vcs::load_coop_project_config(root, None)
                .ok()
                .flatten()
        });
    if let Some(cfg) = repo_cfg {
        for s in cfg.worktree_create_scripts() {
            if seen.insert(s.command.clone()) {
                out.push(SetupScriptSpec {
                    name: s.name.clone(),
                    command: s.command.clone(),
                    async_run: s.is_async(),
                });
            }
        }
    }
    Ok(out)
}

pub(super) async fn run_setup_scripts(
    scripts: &[SetupScriptSpec],
    project_root: &Path,
    worktree_path: &str,
    run: Option<&SetupRun>,
) -> Result<(), &'static str> {
    for script in scripts {
        use coop_process_guard::SpawnSpec;
        #[cfg(windows)]
        let (program, args) = ("cmd.exe", vec!["/D", "/S", "/C", script.command.as_str()]);
        #[cfg(not(windows))]
        let (program, args) = ("/bin/sh", vec!["-c", script.command.as_str()]);
        let cwd = crate::workspace_roots::strip_verbatim(Path::new(worktree_path));
        let spec = SpawnSpec {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: Some(cwd.clone()),
            env_clear: false,
            envs: vec![
                (
                    "COOP_CODE_PROJECT_ROOT".into(),
                    crate::workspace_roots::strip_verbatim(project_root).into_os_string(),
                ),
                ("COOP_CODE_WORKTREE_PATH".into(), cwd.into_os_string()),
            ],
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        };
        let name = if script.name.trim() == script.command.trim() {
            ""
        } else {
            &script.name
        };
        let task = worktree_setup::start_script(spec, run, name)?;
        if script.async_run {
            tokio::spawn(task);
        } else {
            task.await?;
        }
    }
    Ok(())
}

pub(super) struct WorktreePrepSpec {
    skip_setup_scripts: bool,
    pub(super) root: PathBuf,
    db_scripts: String,
    pub(super) branch: String,
    pub(super) base_ref: String,
    pub(super) start_from_origin: bool,
    sync_dirty: bool,
}

impl WorktreePrepSpec {
    fn setup_scripts(&self, sha: &str) -> Result<Vec<SetupScriptSpec>, GatewayError> {
        if self.skip_setup_scripts {
            return Ok(Vec::new());
        }
        collect_setup_scripts(&self.db_scripts, &self.root, Some(sha))
    }
}

impl ShellStore {
    pub(super) fn launch_replay(
        &self,
        command: &str,
        tid: &str,
        request: &Value,
        source: CommandSource,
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
        let (receipt, _) = self.dispatch_with_trust(request, source, false)?;
        Ok(Some(json!({
            "threadId": tid,
            "projection": self.thread_projection(tid)?,
            "resumed": false,
            "sequence": receipt["sequence"]
        })))
    }

    pub(super) fn validate_worktree_prep(
        &self,
        request: &Value,
    ) -> Result<WorktreePrepSpec, GatewayError> {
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
        if [strategy, request].iter().any(|v| {
            v.get("syncDirtyWorktree")
                .is_some_and(|flag| !flag.is_boolean())
        }) {
            return Err(bad("invalid syncDirtyWorktree"));
        }
        let base_ref = required_str(strategy, "baseRef")?;
        let skip_setup_scripts =
            request["creationSource"] == "mcp" && request["runtimeMode"] != "full-access";
        if !skip_setup_scripts {
            collect_setup_scripts(&db_scripts, &root, None)?;
        }
        Ok(WorktreePrepSpec {
            skip_setup_scripts,
            root,
            db_scripts,
            branch,
            base_ref,
            sync_dirty: strategy["syncDirtyWorktree"] == true
                || request["syncDirtyWorktree"] == true,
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
            branch: spec.branch.clone(),
            sha,
        };
        if spec.sync_dirty
            && let Err(e) = run(coop_vcs::VcsEngine::new()
                .sync_dirty_worktree(&spec.root, Path::new(&checkout.path)))?
        {
            checkout.rollback();
            return Err(bad(e.to_string()));
        }
        let scripts = match spec.setup_scripts(&checkout.sha) {
            Ok(s) => s,
            Err(e) => {
                checkout.rollback();
                return Err(e);
            }
        };
        if let Err(err) = run(run_setup_scripts(
            &scripts,
            &spec.root,
            &checkout.path,
            None,
        ))? {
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
        tokio::spawn(async move {
            let preparation = match SetupRun::begin(&shell, &thread_id, &run_id) {
                Ok(Some(run)) => Arc::new(run),
                Ok(None) => return,
                Err(_) => {
                    emit_prep_fail(&shell, &thread_id, &run_id, "Cannot read setup state", None)
                        .await;
                    return;
                }
            };
            let cancel = &preparation.cancel;
            emit_prep_progress(&shell, &thread_id, &run_id, "worktree").await;
            if cancel.is_cancelled() {
                return;
            }
            // Once Git starts we must collect its result to retain rollback ownership.
            let checked = worktree::checkout(
                shell.home_dir(),
                &spec.root,
                &spec.branch,
                &spec.base_ref,
                spec.start_from_origin,
            )
            .await;
            let (path, sha, fetched) = match checked {
                Ok(v) => v,
                Err(msg) => {
                    if !cancel.is_cancelled() {
                        emit_prep_fail(&shell, &thread_id, &run_id, msg, Some(preparation.clone()))
                            .await;
                    }
                    return;
                }
            };
            let checkout = Checkout {
                root: spec.root.clone(),
                path,
                branch: spec.branch.clone(),
                sha,
            };
            if cancel.is_cancelled() {
                checkout.rollback_async().await;
                return;
            }
            let scripts = spec.setup_scripts(&checkout.sha);
            let submodules = coop_vcs::load_coop_project_config(&spec.root, Some(&checkout.sha))
                .ok()
                .flatten()
                .and_then(|c| c.worktree_submodules)
                .is_some_and(|mode| mode != coop_vcs::WorktreeSubmodules::None);
            worktree_setup::checked_out(
                &run_id,
                &checkout.path,
                fetched,
                submodules,
                scripts.as_ref().is_ok_and(|s| !s.is_empty()),
            );
            let setup = async {
                if spec.sync_dirty {
                    coop_vcs::VcsEngine::new()
                        .sync_dirty_worktree(&spec.root, Path::new(&checkout.path))
                        .await
                        .map_err(|_| "Could not sync dirty worktree")?;
                }
                let scripts = scripts.map_err(|_| "Invalid worktree setup scripts")?;
                if !scripts.is_empty() {
                    emit_prep_progress(&shell, &thread_id, &run_id, "setup").await;
                    run_setup_scripts(&scripts, &spec.root, &checkout.path, Some(&preparation))
                        .await?;
                }
                Ok::<_, &'static str>(())
            }
            .await;
            if let Err(msg) = setup {
                if !cancel.is_cancelled() {
                    let store = Arc::clone(&shell);
                    let bind = json!({"type":"thread.metadata.update",
                        "commandId":format!("prep-preserve:{}", random_hex(12)),
                        "threadId":thread_id,"branch":checkout.branch,"worktreePath":checkout.path});
                    let current = preparation.clone();
                    let bound = tokio::task::spawn_blocking(move || {
                        current.while_active(|| store.dispatch_command(&bind))
                    })
                    .await;
                    if cancel.is_cancelled() && !matches!(bound, Ok(Some(Ok(_)))) {
                        checkout.rollback_async().await;
                        return;
                    }
                    emit_prep_fail(&shell, &thread_id, &run_id, msg, Some(preparation.clone()))
                        .await;
                } else {
                    checkout.rollback_async().await;
                }
                return;
            }
            if cancel.is_cancelled() {
                checkout.rollback_async().await;
                return;
            }
            let committed = bind_and_release_worktree(
                preparation.clone(),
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

async fn emit_prep_fail(
    shell: &Arc<ShellStore>,
    tid: &str,
    run_id: &str,
    msg: &str,
    preparation: Option<Arc<SetupRun>>,
) {
    let shell = Arc::clone(shell);
    let payload = json!({
        "type": "prepared-run.fail",
        "commandId": format!("prep-fail:{}", random_hex(12)),
        "threadId": tid,
        "runId": run_id,
        "failure": {"class": "unknown", "message": msg, "retryable": true, "code": null}
    });
    let _ = tokio::task::spawn_blocking(move || {
        let fail = || shell.dispatch_command(&payload);
        match preparation {
            Some(run) => run.while_active(fail),
            None => Some(fail()),
        }
    })
    .await;
}

async fn bind_and_release_worktree(
    preparation: Arc<SetupRun>,
    shell: Arc<ShellStore>,
    tid: String,
    run_id: String,
    branch: String,
    worktree_path: String,
) -> bool {
    tokio::task::spawn_blocking(move || preparation.while_active(|| {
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
    }).unwrap_or(false))
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stage3_setup_failure_preserves_checkout() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("setup-{}", random_hex(12)));
        std::fs::create_dir(&root)?;
        #[cfg(windows)]
        let command = "echo ready>marker.txt && exit /b 7";
        #[cfg(not(windows))]
        let command = "echo ready >marker.txt && exit 7";
        let scripts = [SetupScriptSpec {
            name: "test".into(),
            command: command.into(),
            async_run: false,
        }];
        let path = root.to_str().ok_or("invalid path")?;
        let result = run_setup_scripts(&scripts, &root, path, None).await;
        let marker = std::fs::read_to_string(root.join("marker.txt"));
        std::fs::remove_dir_all(root)?;
        assert_eq!(result, Err("Worktree setup script failed"));
        assert_eq!(marker?.trim(), "ready");
        Ok(())
    }
}
