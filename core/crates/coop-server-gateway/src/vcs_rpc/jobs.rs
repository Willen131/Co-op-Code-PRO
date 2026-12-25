use super::*;
use crate::ws_rpc_shell_store::ShellStore;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[path = "clone.rs"]
mod clone;

fn now() -> String {
    crate::auth_schema::format_unix_secs_rfc3339(crate::auth::unix_now_secs())
}

#[derive(Clone)]
struct Task {
    remote: String,
    destination: PathBuf,
    local: bool,
    snapshot: Value,
    stop: CancellationToken,
    finished: CancellationToken,
}

struct Registry {
    tasks: BTreeMap<String, Task>,
    snapshots: watch::Sender<Value>,
    sequence: u64,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            tasks: BTreeMap::new(),
            snapshots: watch::channel(json!([])).0,
            sequence: 0,
        }
    }
}

impl Registry {
    fn notify(&mut self, id: &str) {
        self.sequence += 1;
        if let Some(task) = self.tasks.get_mut(id) {
            task.snapshot["sequence"] = json!(self.sequence);
        }
        self.snapshots.send_replace(Value::Array(
            self.tasks.values().map(|t| t.snapshot.clone()).collect(),
        ));
    }
}

#[derive(Default, Clone)]
pub(crate) struct Jobs(Arc<Mutex<Registry>>);

impl Jobs {
    pub(crate) fn supports(method: &str) -> bool {
        matches!(
            method,
            "projectClone.start"
                | "git.preparePullRequestThread"
                | "projectClone.cancel"
                | "projectClone.retry"
                | "subscribeProjectClones"
                | "subscribeWorktreeSetup"
                | "worktreeSetup.cancel"
        )
    }

    pub(crate) fn check_project(&self, payload: &Value) -> RpcResult<()> {
        if let Some(id) = payload["projectId"].as_str()
            && self
                .0
                .lock()
                .tasks
                .get(id)
                .is_some_and(|t| t.snapshot["phase"] != "done")
        {
            return Err(bad("clone has not completed"));
        }
        Ok(())
    }

    pub(crate) async fn dispatch(
        &self,
        method: &str,
        payload: &Value,
        session: &AuthenticatedSession,
        db: &Arc<SqliteKernel>,
        shell: &Arc<ShellStore>,
    ) -> RpcResult<WsRpcOutcome> {
        if session.is_mcp_client
            || session.is_mobile_access
            || !session.has_scope("orchestration:read")
            || method.starts_with("projectClone.") && !session.has_scope("source-control:write")
            || method == "worktreeSetup.cancel" && !session.has_scope("orchestration:operate")
        {
            return Err(denied());
        }
        let result = match method {
            "git.preparePullRequestThread" => {
                if !session.has_scope("source-control:write")
                    || payload["mode"] == "worktree"
                        && payload.get("threadId").is_some()
                        && !session.has_scope("orchestration:operate")
                {
                    return Err(denied());
                }
                super::hosted::prepare(db, shell.home_dir(), payload).await?
            }
            "subscribeWorktreeSetup" | "worktreeSetup.cancel" => {
                return super::worktree_setup::dispatch(method, payload, shell);
            }
            "subscribeProjectClones" => return Ok(self.subscribe()),
            "projectClone.start" => self.start(payload, db, shell).await?,
            "projectClone.cancel" => {
                let id = required(payload, "projectId")?;
                let finish = {
                    let registry = self.0.lock();
                    registry
                        .tasks
                        .get(id)
                        .filter(|task| {
                            task.snapshot["phase"] == "running" && !task.stop.is_cancelled()
                        })
                        .map(|task| {
                            task.stop.cancel();
                            task.finished.clone()
                        })
                };
                let applied = finish.is_some();
                if let Some(finish) = finish {
                    finish.cancelled().await;
                }
                json!({"applied":applied})
            }
            "projectClone.retry" => {
                let id = required(payload, "projectId")?;
                let mut registry = self.0.lock();
                let Some(task) = registry.tasks.get_mut(id).filter(|t| {
                    matches!(t.snapshot["phase"].as_str(), Some("failed" | "cancelled"))
                }) else {
                    return Ok(WsRpcOutcome::Unary(json!({"applied":false})));
                };
                task.stop = CancellationToken::new();
                task.finished = CancellationToken::new();
                for key in ["endedAt", "percent", "error", "detail"] {
                    task.snapshot[key] = Value::Null;
                }
                task.snapshot["startedAt"] = json!(now());
                task.snapshot["phase"] = json!("running");
                task.snapshot["stage"] = json!("connecting");
                let task = task.clone();
                registry.notify(id);
                self.launch(id.to_owned(), task, shell.clone());
                json!({"applied":true})
            }
            _ => return Err(bad("unknown job method")),
        };
        Ok(WsRpcOutcome::Unary(result))
    }

    fn subscribe(&self) -> WsRpcOutcome {
        let mut changes = self.0.lock().snapshots.subscribe();
        let initial = changes.borrow_and_update().clone();
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            loop {
                tokio::select! {_ = tx.closed()=>break,result=changes.changed()=>if result.is_err(){break;}}
                let latest = changes.borrow_and_update().clone();
                if tx.send(latest).await.is_err() {
                    break;
                }
            }
        });
        WsRpcOutcome::LiveStream {
            initial_chunks: vec![initial],
            rx,
            is_terminal: false,
        }
    }

    async fn start(
        &self,
        p: &Value,
        db: &Arc<SqliteKernel>,
        shell: &Arc<ShellStore>,
    ) -> RpcResult<Value> {
        let id = required(p, "projectId")?;
        let title = required(p, "title")?;
        let created = required(p, "createdAt")?;
        let (remote, repository, local) = clone::source(p, db).await?;
        let destination = clone::destination(Path::new(required(p, "destinationPath")?))?;
        let cwd = git::display(&destination);
        let clash=db.read(|conn|Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 OR (workspace_root=?2 AND deleted_at IS NULL))
                OR julianday(?3) IS NULL",(id,&cwd,created),|r|r.get::<_,bool>(0))?)).map_err(|_|unavailable())?;
        if clash {
            return Err(bad("invalid date or destination already registered"));
        }
        let snapshot = json!({"projectId":id,"destinationPath":cwd,"remoteUrl":remote,"repository":repository,
            "phase":"running","stage":"connecting","percent":null,"detail":null,"error":null,"stalled":false,
            "startedAt":now(),"endedAt":null,"sequence":0});
        let task = Task {
            remote: remote.clone(),
            destination,
            local,
            snapshot,
            stop: CancellationToken::new(),
            finished: CancellationToken::new(),
        };
        {
            let mut registry = self.0.lock();
            if registry.tasks.contains_key(id)
                || registry
                    .tasks
                    .values()
                    .any(|t| t.destination == task.destination)
            {
                return Err(bad("project or destination already claimed"));
            }
            registry.tasks.insert(id.into(), task.clone());
        }
        let mutation = shell.mutate_project(
            &json!({"type":"project.create","commandId":format!("project-clone-create:{id}"),
            "projectId":id,"title":title,"workspaceRoot":cwd,"createWorkspaceRootIfMissing":true}),
        );
        let mut registry = self.0.lock();
        if let Err(e) = mutation {
            task.finished.cancel();
            registry.tasks.remove(id);
            registry.notify(id);
            return Err(e);
        }
        registry.notify(id);
        self.launch(id.into(), task, shell.clone());
        Ok(json!({"projectId":id,"cwd":cwd,"remoteUrl":remote,"repository":repository}))
    }

    fn launch(&self, id: String, task: Task, shell: Arc<ShellStore>) {
        let jobs = self.clone();
        tokio::spawn(async move {
            let result = clone::execute(&jobs, &id, &task, &shell).await;
            drop(shell);
            let done = result.is_ok();
            {
                let mut registry = jobs.0.lock();
                let Some(t) = registry.tasks.get_mut(&id) else {
                    return;
                };
                let snapshot = &mut t.snapshot;
                snapshot["phase"] = if done {
                    snapshot["percent"] = json!(100);
                    snapshot["stage"] = json!("checkout");
                    json!("done")
                } else if task.stop.is_cancelled() {
                    json!("cancelled")
                } else {
                    snapshot["error"] = json!(
                        "Git clone failed. Check the source, destination and repository access."
                    );
                    json!("failed")
                };
                snapshot["endedAt"] = json!(now());
                snapshot["stalled"] = json!(false);
                registry.notify(&id);
            }
            task.finished.cancel();
            if done {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let mut registry = jobs.0.lock();
                registry.tasks.remove(&id);
                registry.notify(&id);
            }
        });
    }
}
