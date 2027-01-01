//! Workspace-authorized Git RPCs and bounded status subscriptions
//! Never run Git against a caller-supplied unregistered workspace

mod actions;
mod flight;
pub(crate) use flight::worktrees;
mod git;
mod hosted;
mod jobs;
mod locks;
pub(crate) use jobs::Jobs;
mod pr;
mod refs;
mod review;
mod status;
#[cfg(test)]
mod tests;
#[path = "worktree_setup.rs"]
pub(crate) mod worktree_setup;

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
fn forbidden(reason: &str) -> GatewayError {
    GatewayError::Forbidden {
        reason: reason.into(),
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
            "vcs.status"
                | "vcs.listRefs"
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
    Box::pin(status::snapshot(Some(dir), true, false)).await
}

pub async fn dispatch(
    method: &str,
    payload: Value,
    session: &AuthenticatedSession,
    sqlite: Arc<SqliteKernel>,
    home: &Path,
    settings: &crate::ws_rpc_settings::SettingsStore,
) -> RpcResult<WsRpcOutcome> {
    if !supports(method) {
        return Err(GatewayError::UnknownMethod {
            method: method.into(),
        });
    }
    let needs_write = writes(method)
        || (method == "vcs.listRefs" && payload["refresh"] == true)
        || (method == "vcs.refreshStatus"
            && payload["fetch"] == true
            && payload["localOnly"] != true);
    let mobile_read = matches!(
        method,
        "vcs.status"
            | "vcs.refreshStatus"
            | "vcs.listRefs"
            | "review.getBranchCommits"
            | "review.getDiffPreview"
            | "review.getDiffFileContents"
    );
    if session.is_mcp_client
        || (session.is_mobile_access && (!mobile_read || needs_write))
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
    let dir = root.unwrap_or(&workspace.cwd);
    let lock = locks::repository(dir).await?;
    let (_reader, _writer);
    if needs_write {
        let guard = lock.write_owned().await;
        if matches!(method, "vcs.switchRef" | "vcs.pull")
            || (method == "vcs.createRef" && flag(&payload, "switchRef")?)
            || (method == "git.runStackedAction" && flag(&payload, "featureBranch")?)
        {
            locks::ensure_idle(&sqlite, dir).await?;
        }
        if method == "git.runStackedAction" {
            return actions::stream(root.ok_or_else(denied)?, payload, guard);
        }
        _writer = guard;
    } else {
        _reader = lock.read_owned().await;
    }
    let response = match method {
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
            let include_remote = flag(&payload, "includeRemote")?;
            let branch_only = method == "subscribeVcsBranch";
            let initial = if branch_only {
                branch_snapshot_fast(root).await?
            } else {
                Box::pin(status::snapshot(root, false, include_remote)).await?
            };
            let (tx, rx) = mpsc::channel(4);
            let mut changes = wake.ok_or_else(unavailable)?;
            let mut previous = initial.clone();
            let watched = workspace.repo.unwrap_or_else(|| workspace.cwd.clone());
            tokio::spawn(async move {
                let mut stamp = flight::stamp(&watched).await;
                loop {
                    tokio::select! {
                        _ = tx.closed() => break,
                        change = changes.recv() => {
                            if let Ok(path) = change && path != watched { continue; }
                            stamp = flight::stamp(&watched).await;
                        }
                        _ = crate::client_activity::foreground_notified() => {
                            let next = flight::stamp(&watched).await;
                            if next == stamp { continue; }
                            stamp = next;
                        }
                    }
                    let current = match git::authorize(&sqlite, &workspace.cwd).await {
                        Ok(w) => w,
                        Err(_) => {
                            if !workspace.cwd.exists()
                                && let Ok(removed) =
                                    Box::pin(status::snapshot(None, branch_only, false)).await
                            {
                                let _ = tx.send(removed).await;
                            }
                            break;
                        }
                    };
                    let Ok(lock) =
                        locks::repository(current.repo.as_deref().unwrap_or(&current.cwd)).await
                    else {
                        break;
                    };
                    let guard = lock.read().await;
                    let next_res = if branch_only {
                        branch_snapshot_fast(current.repo.as_deref()).await
                    } else {
                        Box::pin(status::snapshot(
                            current.repo.as_deref(),
                            false,
                            include_remote,
                        ))
                        .await
                    };
                    drop(guard);
                    let Ok(next) = next_res else {
                        continue;
                    };
                    if branch_only {
                        if previous != next && tx.send(next.clone()).await.is_err() {
                            break;
                        }
                    } else {
                        for (field, tag) in [("local", "localUpdated"), ("remote", "remoteUpdated")]
                        {
                            if previous[field] != next[field]
                                && tx
                                    .send(json!({"_tag":tag,(field):next[field]}))
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                        }
                    }
                    previous = next;
                }
            });
            return Ok(WsRpcOutcome::LiveStream {
                initial_chunks: vec![initial],
                rx,
                is_terminal: false,
            });
        }
        "vcs.status" => {
            return Box::pin(status::combined(root, true))
                .await
                .map(WsRpcOutcome::Unary);
        }
        "vcs.refreshStatus" => {
            if flag(&payload, "fetch")?
                && !flag(&payload, "localOnly")?
                && let Some(dir) = root
            {
                if !session.has_scope("source-control:write") {
                    return Err(denied());
                }
                flight::fetch(dir).await?;
            }
            WsRpcOutcome::Unary(
                Box::pin(status::combined(root, !flag(&payload, "localOnly")?)).await?,
            )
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
                    let target = remove_worktree_guarded(
                        dir,
                        &workspace.cwd,
                        &payload,
                        &sqlite,
                        home,
                        settings,
                    )
                    .await?;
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

mod removal;
pub(crate) use removal::{clean_linked_checkout, sanitize_worktree_settings};
use removal::{has_active_worktree_thread, remove_worktree_guarded};
