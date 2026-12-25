//! @layer L3
//! @purpose Workspace-authorized Git RPCs and bounded status subscriptions
//! @invariants Never run Git against a caller-supplied unregistered workspace
//! @public-surface supports, dispatch

mod actions;
mod git;
mod hosted;
mod jobs;
pub(crate) use jobs::Jobs;
mod refs;
mod review;
mod status;
#[cfg(test)]
mod tests;
#[path = "worktree_setup.rs"]
mod worktree_setup;

use crate::{GatewayError, WsRpcOutcome, auth::AuthenticatedSession};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::sync::{broadcast, mpsc};

type RpcResult<T> = Result<T, GatewayError>;

fn bad(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn denied() -> GatewayError {
    GatewayError::Forbidden {
        reason: "VCS access denied for this workspace".into(),
    }
}
fn unavailable() -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: "Git operation failed".into(),
    }
}
fn required<'a>(input: &'a Value, key: &str) -> RpcResult<&'a str> {
    input[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0') && s.trim() == *s)
        .ok_or_else(|| bad(&format!("invalid {key}")))
}
fn flag(input: &Value, key: &str) -> RpcResult<bool> {
    match input.get(key) {
        None => Ok(false),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| bad(&format!("invalid {key}"))),
    }
}

fn writes(method: &str) -> bool {
    matches!(
        method,
        "vcs.init"
            | "vcs.createRef"
            | "vcs.switchRef"
            | "vcs.removeWorktree"
            | "vcs.pull"
            | "sourceControl.publishRepository"
            | "git.runStackedAction"
    )
}
pub fn supports(method: &str) -> bool {
    writes(method)
        || matches!(
            method,
            "vcs.listRefs"
                | "server.discoverSourceControl"
                | "sourceControl.lookupRepository"
                | "git.resolvePullRequest"
                | "review.getBranchCommits"
                | "review.getDiffPreview"
                | "review.getDiffFileContents"
                | "vcs.refreshStatus"
                | "vcs.refreshBranch"
                | "subscribeVcsStatus"
                | "subscribeVcsBranch"
        )
}

static CHANGES: LazyLock<broadcast::Sender<PathBuf>> = LazyLock::new(|| broadcast::channel(32).0);

async fn branch_snapshot_fast(root: Option<&Path>) -> RpcResult<Value> {
    let Some(dir) = root else {
        return Ok(json!({"refName": null, "isRepo": false}));
    };
    let owned = dir.to_path_buf();
    let fast = tokio::task::spawn_blocking(move || {
        coop_vcs::VcsEngine::fast_read_head_and_ref(&owned, None)
    })
    .await
    .ok()
    .and_then(Result::ok);
    if let Some(head) = fast {
        let name = head
            .head_ref
            .as_deref()
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .map(str::to_owned);
        return Ok(json!({"refName": name, "isRepo": true}));
    }
    status::snapshot(Some(dir), true).await
}

pub async fn dispatch(
    method: &str,
    payload: Value,
    session: &AuthenticatedSession,
    sqlite: Arc<SqliteKernel>,
) -> RpcResult<WsRpcOutcome> {
    if !supports(method) {
        return Err(GatewayError::UnknownMethod {
            method: method.into(),
        });
    }
    let needs_write = writes(method)
        || (method == "vcs.refreshStatus"
            && payload["fetch"] == true
            && payload["localOnly"] != true);
    // The dispatcher has no mobile shared-folder resolver. Fail closed.
    if session.is_mcp_client
        || session.is_mobile_access
        || !session.has_scope("orchestration:read")
        || (needs_write && !session.has_scope("source-control:write"))
    {
        return Err(denied());
    }
    if method == "server.discoverSourceControl" {
        return Ok(WsRpcOutcome::Unary(git::discover().await));
    }
    if method == "sourceControl.lookupRepository" {
        if payload.get("cwd").is_some() {
            git::authorize(&sqlite, Path::new(required(&payload, "cwd")?)).await?;
        }
        return hosted::lookup(&payload).await.map(WsRpcOutcome::Unary);
    }
    let cwd = PathBuf::from(required(&payload, "cwd")?);
    let subscription = method.starts_with("subscribe");
    let wake = subscription.then(|| CHANGES.subscribe());
    let workspace = git::authorize(&sqlite, &cwd).await?;
    let root = workspace.repo.as_deref();
    let response = match method {
        "git.runStackedAction" => return actions::stream(root.ok_or_else(denied)?, payload),
        "git.resolvePullRequest" => {
            return hosted::resolve(root.ok_or_else(denied)?, &payload)
                .await
                .map(WsRpcOutcome::Unary);
        }
        "sourceControl.publishRepository" => {
            WsRpcOutcome::Unary(hosted::publish(root.ok_or_else(denied)?, &payload).await?)
        }
        "review.getDiffPreview" => {
            return review::preview(root, &payload, &sqlite)
                .await
                .map(WsRpcOutcome::Unary);
        }
        "review.getDiffFileContents" => {
            return review::contents(
                root.ok_or_else(|| bad("not a Git repository"))?,
                &payload,
                &sqlite,
            )
            .await
            .map(WsRpcOutcome::Unary);
        }
        "review.getBranchCommits" => {
            return refs::commits(root, &payload).await.map(WsRpcOutcome::Unary);
        }
        "vcs.listRefs" => {
            return refs::list(&workspace, &payload)
                .await
                .map(WsRpcOutcome::Unary);
        }
        "subscribeVcsBranch" | "subscribeVcsStatus" => {
            flag(&payload, "includeRemote")?;
            let branch_only = method == "subscribeVcsBranch";
            let initial = if branch_only {
                branch_snapshot_fast(root).await?
            } else {
                status::snapshot(root, false).await?
            };
            let (tx, rx) = mpsc::channel(4);
            let mut changes = wake.ok_or_else(unavailable)?;
            let mut previous = initial.clone();
            let watched = workspace.repo.unwrap_or_else(|| workspace.cwd.clone());
            tokio::spawn(async move {
                let mut backoff_secs: u64 = 5;
                loop {
                    if !crate::client_activity::any_foreground_active() {
                        tokio::select! {
                            _ = tx.closed() => break,
                            _ = crate::client_activity::foreground_notified() => {
                                backoff_secs = 5;
                            }
                            change = changes.recv() => {
                                if let Ok(path) = change && path != watched { continue; }
                                backoff_secs = 5;
                            }
                        }
                    } else {
                        let deadline = tokio::time::Instant::now() + Duration::from_secs(backoff_secs);
                        let mut woke_by_change = false;
                        loop {
                            tokio::select! {
                                _ = tx.closed() => return,
                                change = changes.recv() => {
                                    if let Ok(path) = change && path != watched { continue; }
                                    woke_by_change = true;
                                    break;
                                }
                                () = tokio::time::sleep_until(deadline) => break,
                            }
                        }
                        if woke_by_change {
                            backoff_secs = 5;
                        }
                    }
                    let current = match git::authorize(&sqlite, &workspace.cwd).await {
                        Ok(w) => w,
                        Err(_) => {
                            if !workspace.cwd.exists()
                                && let Ok(removed) = status::snapshot(None, branch_only).await
                            {
                                let _ = tx.send(removed).await;
                            }
                            break;
                        }
                    };
                    let next_res = if branch_only {
                        branch_snapshot_fast(current.repo.as_deref()).await
                    } else {
                        status::snapshot(current.repo.as_deref(), false).await
                    };
                    let Ok(next) = next_res else {
                        backoff_secs = (backoff_secs * 2).min(60);
                        continue;
                    };
                    let mut emitted = false;
                    if branch_only {
                        if previous != next {
                            emitted = true;
                            if tx.send(next.clone()).await.is_err() {
                                break;
                            }
                        }
                    } else {
                        for (field, tag) in [("local", "localUpdated"), ("remote", "remoteUpdated")]
                        {
                            if previous[field] != next[field] {
                                emitted = true;
                                if tx
                                    .send(json!({"_tag":tag,(field):next[field]}))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        }
                    }
                    backoff_secs = if emitted { 5 } else { (backoff_secs * 2).min(60) };
                    previous = next;
                }
            });
            return Ok(WsRpcOutcome::LiveStream {
                initial_chunks: vec![initial],
                rx,
                is_terminal: false,
            });
        }
        "vcs.refreshStatus" => {
            if flag(&payload, "fetch")?
                && !flag(&payload, "localOnly")?
                && let Some(dir) = root
            {
                if !session.has_scope("source-control:write") {
                    return Err(denied());
                }
                git::run(dir, &["fetch", "--no-recurse-submodules"]).await?;
            }
            WsRpcOutcome::Unary(status::combined(root).await?)
        }
        "vcs.refreshBranch" => {
            branch_snapshot_fast(root).await?;
            WsRpcOutcome::UnaryVoid
        }
        "vcs.init" => {
            if payload.get("kind").is_some_and(|k| k != "git") {
                return Err(bad("only git is supported"));
            }
            if root.is_some() {
                return Err(bad("already in a repository"));
            }
            git::run(&workspace.cwd, &["init", "."]).await?;
            WsRpcOutcome::UnaryVoid
        }
        _ => {
            let dir = root.ok_or_else(|| bad("not a Git repository"))?;
            match method {
                "vcs.removeWorktree" => {
                    let target = git::remove_worktree(dir, &payload).await?;
                    let _ = CHANGES.send(target);
                    WsRpcOutcome::UnaryVoid
                }
                "vcs.pull" => WsRpcOutcome::Unary(refs::pull(dir).await?),
                _ => WsRpcOutcome::Unary(
                    refs::change(dir, &payload, method == "vcs.createRef").await?,
                ),
            }
        }
    };
    let _ = CHANGES.send(workspace.repo.unwrap_or(workspace.cwd));
    Ok(response)
}
