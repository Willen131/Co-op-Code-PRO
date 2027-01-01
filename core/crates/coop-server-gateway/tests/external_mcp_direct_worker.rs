//! Full-chain HTTP tests for direct sessions, atomic edits, autoCheckpoint/verify, batch dispatch, native plan projection, checkpoints, and rollback
//! Isolated tempdirs, loopback listeners, zero sleep/polling, zero panic macros

use axum::http::StatusCode;
use coop_server_gateway::random_hex;
use reqwest::Client;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
#[path = "external_mcp/direct_http.rs"]
mod direct_http;
use direct_http::*;

struct DirectClient<'a> {
    client: &'a Client,
    addr: SocketAddr,
    token: &'a str,
}

impl<'a> DirectClient<'a> {
    async fn ok(&self, id: u64, name: &str, args: Value) -> TestResult<Value> {
        mcp_ok(self.client, self.addr, self.token, &[], id, name, args).await
    }

    async fn raw(
        &self,
        headers: &[(&str, &str)],
        id: u64,
        name: &str,
        args: Value,
    ) -> TestResult<(StatusCode, Value)> {
        mcp_raw(self.client, self.addr, self.token, headers, id, name, args).await
    }
}

fn item_body(row: &Value) -> &Value {
    row.get("result").filter(|v| v.is_object()).unwrap_or(row)
}

fn git_cmd(dir: &Path, args: &[&str]) -> TestResult {
    let status = std::process::Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "core.hooksPath="])
        .args(args)
        .status()?;
    assert!(status.success(), "git {args:?} failed");
    Ok(())
}

#[tokio::test]
async fn direct_session_lifecycle_without_provider_root_and_worktree() -> TestResult {
    let home = TempDir::new("direct-life")?;
    let workspace = home.0.join("repo");
    std::fs::create_dir_all(&workspace)?;
    git_cmd(&workspace, &["init", "--quiet"])?;
    git_cmd(&workspace, &["commit", "--quiet", "--allow-empty", "-m", "init"])?;

    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };

    let before = srv.shell.current_sequence();
    let (status, body) = dc.raw(&[], 100, "coop_direct_session", json!({
        "action":"start","workspacePath":workspace,"title":"Invalid override","prompt":"Run",
        "modelSelection":{"instanceId":"codex","model":"custom","options":{"thinking":true}}
    })).await?;
    assert_rejected(status, &body, "direct sessions cannot override the external model");
    assert_eq!(srv.shell.current_sequence(), before);

    // 1. Start root session via workspacePath with zero attached provider runtimes.
    let started = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Root Session",
        "prompt": "Build without provider", "runtimeMode": "auto", "isolation": "root"
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;
    let project_id = started["projectId"].as_str().ok_or("missing projectId")?;
    assert_eq!(started["status"], "running");
    assert_eq!(started["isolation"], "root");
    assert_eq!(started["runtimeMode"], "auto");
    assert_eq!(started["title"], "[Gemini Direct] Root Session");
    assert!(started["checkpointId"].is_string());

    let proj = srv.shell.thread_projection(tid)?;
    assert_eq!(proj["runs"].as_array().ok_or("runs")?.len(), 1);
    assert_eq!(proj["runs"][0]["status"], "running");

    srv.shell.dispatch_command(&json!({
        "type": "message.dispatch", "threadId": tid, "commandId": random_hex(16),
        "messageId": random_hex(16), "text": "Desktop steering note",
        "attachments": [], "dispatchMode": { "type": "queue_after_active" }
    }))?;
    let prog = dc.ok(2, "coop_direct_session", json!({
        "action": "progress", "threadId": tid, "message": "Step 1 done"
    })).await?;
    assert_eq!(prog["status"], "running");
    assert_eq!(prog["stopped"], false);
    assert!(prog["userMessages"].as_array().is_some_and(|m| m.iter().any(|v| v["text"] == "Desktop steering note")));

    let (st_lim, body_lim) = dc.raw(&[("Coop-Mode-Limit", "approval-required/default")], 3, "coop_direct_edit", json!({
        "threadId": tid, "operations": [{ "op": "write", "path": "x.txt", "content": "no" }]
    })).await?;
    assert_forbidden(st_lim, &body_lim, "narrowed mode limit on auto direct session");
    assert!(!workspace.join("x.txt").exists());

    let done = dc.ok(4, "coop_direct_session", json!({
        "action": "complete", "threadId": tid, "summary": "Completed root work"
    })).await?;
    assert_eq!(done["status"], "completed");
    assert_eq!(srv.shell.thread_projection(tid)?["runs"][0]["status"], "completed");
    let (st_done, body_done) = dc.raw(&[], 5, "coop_direct_edit", json!({
        "threadId": tid, "operations": [{ "op": "write", "path": "late.txt", "content": "no" }]
    })).await?;
    assert_forbidden(st_done, &body_done, "edit after session complete");

    // 2. Start worktree session via projectId; requested full-access clamps to auto ceiling.
    let wt_start = dc.ok(6, "coop_direct_session", json!({
        "action": "start", "projectId": project_id, "title": "Worktree Fail",
        "prompt": "Check worktree", "runtimeMode": "full-access", "isolation": "worktree"
    })).await?;
    let wt_tid = wt_start["threadId"].as_str().ok_or("missing worktree threadId")?;
    assert_eq!(wt_start["isolation"], "worktree");
    assert_eq!(wt_start["runtimeMode"], "auto");
    let wt_path = Path::new(wt_start["worktreePath"].as_str().ok_or("missing worktreePath")?);
    assert_ne!(wt_path.canonicalize()?, workspace.canonicalize()?);

    dc.ok(7, "coop_direct_edit", json!({
        "threadId": wt_tid, "operations": [{ "op": "write", "path": "wt.txt", "content": "isolated" }]
    })).await?;
    assert_eq!(std::fs::read_to_string(wt_path.join("wt.txt"))?, "isolated");
    assert!(!workspace.join("wt.txt").exists());

    let failed = dc.ok(8, "coop_direct_session", json!({
        "action": "fail", "threadId": wt_tid, "summary": "Reported failure"
    })).await?;
    assert_eq!(failed["status"], "failed");
    assert_eq!(srv.shell.thread_projection(wt_tid)?["runs"][0]["status"], "failed");
    let (st_fail, body_fail) = dc.raw(&[], 9, "coop_direct_edit", json!({
        "threadId": wt_tid, "operations": [{ "op": "write", "path": "after_fail.txt", "content": "no" }]
    })).await?;
    assert_forbidden(st_fail, &body_fail, "edit after session fail");
    Ok(())
}

#[tokio::test]
async fn direct_edit_commit_failure_restores_readonly_files_and_verify_respects_zero_wait() -> TestResult {
    use std::fs;
    let home = TempDir::new("direct-transaction")?;
    let workspace = home.0.join("repo");
    fs::create_dir(&workspace)?;
    git_cmd(&workspace, &["init", "--quiet"])?;
    git_cmd(&workspace, &["commit", "--quiet", "--allow-empty", "-m", "init"])?;
    let token = random_hex(24);
    let mode = "auto-accept-edits";
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, mode).await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };
    let started = dc.ok(1, "coop_direct_session", json!({
        "action":"start","workspacePath":workspace,"title":"Edit transaction",
        "prompt":"Test edit rollback","runtimeMode":mode
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;
    let file = workspace.join("source.txt");
    fs::write(&file, "original")?;
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&file, permissions)?;
    let mut edit = json!({"threadId":tid,"operations":[
        {"op":"write","path":"source.txt","content":"updated"},
        {"op":"move","path":"source.txt","to":"nested/target.txt"}
    ]});
    // Force the activity commit to fail after both disk operations succeeded.
    srv.shell.sqlite().submit_write(|tx| {
        tx.execute_batch("CREATE TRIGGER reject_edit BEFORE INSERT ON orchestration_v2_projection_turn_items
            WHEN NEW.type='file_change' BEGIN SELECT RAISE(ABORT,'reject edit activity'); END;")?;
        Ok(())
    })?;
    let sequence = srv.shell.current_sequence();
    let (status, body) = dc.raw(&[], 2, "coop_direct_edit", edit.clone()).await?;
    assert_rejected(status, &body, "activity commit failure");
    assert_eq!(srv.shell.current_sequence(), sequence);
    assert_eq!(fs::read_to_string(&file)?, "original");
    assert!(file.metadata()?.permissions().readonly());
    assert!(!workspace.join("nested").exists());
    assert_eq!(fs::read_dir(&workspace)?.count(), 2);
    srv.shell.sqlite().submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER reject_edit")?;
        Ok(())
    })?;

    edit["waitMs"] = json!(0);
    edit["verify"] = json!({"command":"git","args":["status"],"waitMs":25000});
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        dc.ok(3, "coop_direct_edit", edit),
    ).await??;
    assert_eq!(result["verify"]["status"], "approval_pending");
    assert_eq!(result["verify"]["retryTool"], "coop_direct_exec");
    assert!(result["verify"]["requestId"].is_string());
    let target = workspace.join("nested/target.txt");
    assert_eq!(fs::read_to_string(&target)?, "updated");
    assert!(target.metadata()?.permissions().readonly());
    assert!(!file.exists());
    assert_eq!(fs::read_dir(&workspace)?.count(), 2);
    dc.ok(4, "coop_direct_edit", json!({"threadId":tid,"operations":[
        {"op":"delete","path":"nested/target.txt"}
    ]})).await?;
    assert_eq!(fs::read_dir(workspace.join("nested"))?.count(), 0);
    Ok(())
}

#[tokio::test]
async fn direct_edit_atomic_batch_limits_and_path_protection() -> TestResult {
    let home = TempDir::new("direct-edit")?;
    let workspace = home.0.join("ws");
    let outside = home.0.join("outside");
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(&outside)?;
    git_cmd(&workspace, &["init", "--quiet"])?;
    git_cmd(&workspace, &["commit", "--quiet", "--allow-empty", "-m", "init"])?;
    std::fs::write(workspace.join(".env"), "SECRET=keep")?;
    let outside_secret = outside.join("secret.txt");
    std::fs::write(&outside_secret, "outside-keep")?;
    let git_cfg_before = std::fs::read_to_string(workspace.join(".git/config"))?;

    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };
    let started = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Edit Guard",
        "prompt": "Test batch edits", "runtimeMode": "auto"
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;

    // Valid multi-op batch covering write, patch (single + replaceAll), move, and delete.
    dc.ok(2, "coop_direct_edit", json!({
        "threadId": tid,
        "operations": [
            { "op": "write", "path": "a.txt", "content": "foo\nfoo\n" },
            { "op": "write", "path": "b.txt", "content": "hello world" },
            { "op": "write", "path": "drop.txt", "content": "gone" }
        ]
    })).await?;
    dc.ok(3, "coop_direct_edit", json!({
        "threadId": tid,
        "operations": [
            { "op": "patch", "path": "a.txt", "oldText": "foo", "newText": "bar", "replaceAll": true },
            { "op": "patch", "path": "b.txt", "oldText": "hello", "newText": "hi" },
            { "op": "move", "path": "b.txt", "to": "nested/moved.txt" },
            { "op": "delete", "path": "drop.txt" }
        ]
    })).await?;
    assert_eq!(std::fs::read_to_string(workspace.join("a.txt"))?, "bar\nbar\n");
    assert!(!workspace.join("b.txt").exists());
    assert_eq!(std::fs::read_to_string(workspace.join("nested/moved.txt"))?, "hi world");
    assert!(!workspace.join("drop.txt").exists());

    // Atomic batch failure: earlier write/delete must not touch disk when a later op fails.
    let (st, body) = dc.raw(&[], 4, "coop_direct_edit", json!({
        "threadId": tid,
        "operations": [
            { "op": "write", "path": "ghost.txt", "content": "never" },
            { "op": "write", "path": "a.txt", "content": "corrupted" },
            { "op": "delete", "path": "nested/moved.txt" },
            { "op": "patch", "path": "a.txt", "oldText": "NONEXISTENT", "newText": "fail" }
        ]
    })).await?;
    assert_rejected(st, &body, "atomic batch patch miss");
    assert!(!workspace.join("ghost.txt").exists());
    assert_eq!(std::fs::read_to_string(workspace.join("a.txt"))?, "bar\nbar\n");
    assert_eq!(std::fs::read_to_string(workspace.join("nested/moved.txt"))?, "hi world");

    // Batch count bounds (0 and 21) and 2 MiB single-file limit.
    let (st_empty, body_empty) = dc.raw(&[], 5, "coop_direct_edit", json!({ "threadId": tid, "operations": [] })).await?;
    assert_rejected(st_empty, &body_empty, "empty operations");

    let too_many: Vec<Value> = (0..21)
        .map(|i| json!({ "op": "write", "path": format!("over_{i}.txt"), "content": "x" }))
        .collect();
    let (st_many, body_many) = dc.raw(&[], 6, "coop_direct_edit", json!({ "threadId": tid, "operations": too_many })).await?;
    assert_rejected(st_many, &body_many, "21 operations");
    assert!(!workspace.join("over_0.txt").exists());

    let oversized = "x".repeat(2 * 1024 * 1024 + 1);
    dc.ok(100, "coop_direct_edit", json!({
        "threadId": tid, "operations": [{ "op": "write", "path": "limit.txt", "content": &oversized[1..] }]
    })).await?;
    assert_eq!(std::fs::metadata(workspace.join("limit.txt"))?.len(), 2 * 1024 * 1024);
    let (st_big, body_big) = dc.raw(&[], 7, "coop_direct_edit", json!({
        "threadId": tid, "operations": [{ "op": "write", "path": "big.txt", "content": oversized }]
    })).await?;
    assert_rejected(st_big, &body_big, "2 MiB + 1 write");
    assert!(!workspace.join("big.txt").exists());

    // Path protection: traversal, absolute path, .git, .env, .ssh, protected move target, symlink.
    let (st_mix, body_mix) = dc.raw(&[], 8, "coop_direct_edit", json!({
        "threadId": tid,
        "operations": [
            { "op": "write", "path": "unwritten.txt", "content": "no" },
            { "op": "write", "path": ".env", "content": "PWN=1" }
        ]
    })).await?;
    assert_forbidden(st_mix, &body_mix, "atomic batch hitting .env");
    assert!(!workspace.join("unwritten.txt").exists());
    assert_eq!(std::fs::read_to_string(workspace.join(".env"))?, "SECRET=keep");

    for (label, op) in [
        ("traversal", json!({ "op": "write", "path": "../outside/pwn.txt", "content": "no" })),
        ("absolute", json!({ "op": "write", "path": outside.join("abs.txt"), "content": "no" })),
        ("dot-git", json!({ "op": "write", "path": ".git/config", "content": "no" })),
        ("dot-ssh", json!({ "op": "write", "path": ".ssh/id_ed25519", "content": "no" })),
        ("move-escape", json!({ "op": "move", "path": "a.txt", "to": "../outside/escaped.txt" })),
    ] {
        let (st_bad, body_bad) = dc.raw(&[], 9, "coop_direct_edit", json!({
            "threadId": tid, "operations": [op]
        })).await?;
        assert_forbidden(st_bad, &body_bad, label);
    }
    assert!(!outside.join("pwn.txt").exists());
    assert!(!outside.join("abs.txt").exists());
    assert!(!outside.join("escaped.txt").exists());
    assert_eq!(std::fs::read_to_string(workspace.join(".git/config"))?, git_cfg_before);
    assert_eq!(std::fs::read_to_string(workspace.join("a.txt"))?, "bar\nbar\n");

    std::fs::hard_link(&outside_secret, workspace.join("alias.txt"))?;
    for op in [
        json!({"op":"patch","path":"alias.txt","oldText":"outside","newText":"copy"}),
        json!({"op":"move","path":"alias.txt","to":"copy.txt"}),
        json!({"op":"delete","path":"alias.txt"}),
        json!({"op":"write","path":"alias.txt","content":"replacement"}),
    ] {
        let (status, body) = dc.raw(&[], 20, "coop_direct_edit", json!({
            "threadId": tid, "operations":[{"op":"write","path":"first.txt","content":"x"},op]
        })).await?;
        assert_forbidden(status, &body, "hardlinked source");
        assert!(!body.to_string().contains("outside-keep"));
        assert!(!workspace.join("first.txt").exists());
        assert!(!workspace.join("copy.txt").exists());
        assert_eq!(std::fs::read_to_string(workspace.join("alias.txt"))?, "outside-keep");
        assert_eq!(std::fs::read_to_string(&outside_secret)?, "outside-keep");
    }
    let link_path = workspace.join("link.txt");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&outside_secret, &link_path).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&outside_secret, &link_path).is_ok();
    if linked {
        let (st_sym, body_sym) = dc.raw(&[], 10, "coop_direct_edit", json!({
            "threadId": tid, "operations": [{ "op": "write", "path": "link.txt", "content": "pwn" }]
        })).await?;
        assert_forbidden(st_sym, &body_sym, "symlink escape");
        assert_eq!(std::fs::read_to_string(&outside_secret)?, "outside-keep");
    }
    Ok(())
}

#[tokio::test]
async fn direct_session_checkpoint_and_rollback_restore_workspace() -> TestResult {
    let home = TempDir::new("direct-ckpt")?;
    let workspace = home.0.join("repo");
    std::fs::create_dir_all(&workspace)?;
    std::fs::write(workspace.join("base.txt"), "base\n")?;
    git_cmd(&workspace, &["init", "--quiet"])?;
    // Compare exact LF bytes without depending on the machine's Git checkout policy.
    git_cmd(&workspace, &["config", "--local", "core.autocrlf", "false"])?;
    std::fs::write(workspace.join(".env"), "initial\n")?;
    git_cmd(&workspace, &["add", "-f", ".env"])?;
    git_cmd(&workspace, &["add", "base.txt"])?;
    git_cmd(&workspace, &["commit", "--quiet", "-m", "initial"])?;

    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };

    let started = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Checkpoint Test",
        "prompt": "Verify checkpoint and rollback", "runtimeMode": "auto"
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;

    dc.ok(2, "coop_direct_edit", json!({
        "threadId": tid,
        "operations": [
            { "op": "write", "path": "base.txt", "content": "v1\n" },
            { "op": "write", "path": "v1_only.txt", "content": "keep-v1\n" }
        ]
    })).await?;

    let cp1 = dc.ok(3, "coop_direct_session", json!({ "action": "checkpoint", "threadId": tid })).await?;
    assert_eq!(cp1["status"], "ready");
    let cp1_id = cp1["checkpointId"].as_str().ok_or("missing checkpointId")?;
    let proj = srv.shell.thread_projection(tid)?;
    assert!(proj["checkpoints"].as_array().is_some_and(|rows| rows.iter().any(|c| c["id"] == cp1_id)));

    dc.ok(4, "coop_direct_edit", json!({
        "threadId": tid,
        "operations": [
            { "op": "write", "path": "base.txt", "content": "v2\n" },
            { "op": "delete", "path": "v1_only.txt" },
            { "op": "write", "path": "v2_extra.txt", "content": "extra\n" }
        ]
    })).await?;
    assert_eq!(std::fs::read_to_string(workspace.join("base.txt"))?, "v2\n");
    assert!(!workspace.join("v1_only.txt").exists());
    assert!(workspace.join("v2_extra.txt").exists());

    // Unknown checkpointId must be refused with HTTP 403 and leave workspace untouched.
    let (st_bad, body_bad) = dc.raw(&[], 5, "coop_direct_session", json!({
        "action": "rollback", "threadId": tid, "checkpointId": "checkpoint:unknown:99"
    })).await?;
    assert_forbidden(st_bad, &body_bad, "unknown checkpointId rollback");
    assert_eq!(std::fs::read_to_string(workspace.join("base.txt"))?, "v2\n");

    for name in [".env", ".env.local", ".gitattributes"] {
        let path = workspace.join(name);
        std::fs::write(&path, "must survive\n")?;
        let (status, body) = dc.raw(&[], 21, "coop_direct_session", json!({
            "action":"rollback", "threadId":tid, "checkpointId":cp1_id
        })).await?;
        assert_forbidden(status, &body, "unsafe rollback");
        assert_eq!(std::fs::read_to_string(&path)?, "must survive\n");
        assert_eq!(std::fs::read_to_string(workspace.join("base.txt"))?, "v2\n");
        assert!(workspace.join("v2_extra.txt").exists());
        if name == ".env" {
            std::fs::write(path, "initial\n")?;
            git_cmd(&workspace, &["add", "-f", ".env"])?;
        } else {
            std::fs::remove_file(path)?;
        }
    }
    let restored = dc.ok(6, "coop_direct_session", json!({
        "action": "rollback", "threadId": tid, "checkpointId": cp1_id
    })).await?;
    assert_eq!(restored["status"], "restored");
    assert_eq!(restored["checkpointId"], cp1_id);
    assert_eq!(std::fs::read_to_string(workspace.join("base.txt"))?, "v1\n");
    assert_eq!(std::fs::read_to_string(workspace.join("v1_only.txt"))?, "keep-v1\n");
    assert!(!workspace.join("v2_extra.txt").exists());
    // An untracked secret present in the checkpoint must not become a restore target.
    std::fs::write(workspace.join(".env.local"), "snapshot secret")?;
    let cp = dc.ok(22, "coop_direct_session", json!({"action":"checkpoint","threadId":tid})).await?;
    std::fs::write(workspace.join(".env.local"), "new secret")?;
    let (status, body) = dc.raw(&[], 23, "coop_direct_session", json!({
        "action":"rollback", "threadId":tid, "checkpointId":cp["checkpointId"]
    })).await?;
    assert_forbidden(status, &body, "protected checkpoint entry");
    assert_eq!(std::fs::read_to_string(workspace.join(".env.local"))?, "new secret");
    Ok(())
}

#[tokio::test]
async fn direct_edit_auto_checkpoint_verify_and_dispatch_task_batch() -> TestResult {
    let home = TempDir::new("direct-d2")?;
    let workspace = home.0.join("repo");
    std::fs::create_dir_all(workspace.join("sub"))?;
    std::fs::write(workspace.join("base.txt"), "base\n")?;
    git_cmd(&workspace, &["init", "--quiet"])?;
    git_cmd(&workspace, &["add", "base.txt"])?;
    git_cmd(&workspace, &["commit", "--quiet", "-m", "initial"])?;

    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };

    let started = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Verify Session",
        "prompt": "Edit with autoCheckpoint and verify", "runtimeMode": "auto"
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;
    let project_id = started["projectId"].as_str().ok_or("missing projectId")?;

    let edited = dc.ok(2, "coop_direct_edit", json!({
        "threadId": tid,
        "operations": [{ "op": "write", "path": "sub/verified.txt", "content": "checked\n" }],
        "autoCheckpoint": true,
        "verify": {
            "command": "git", "args": ["rev-parse", "--show-prefix"],
            "cwd": "sub", "waitMs": 5000
        }
    })).await?;
    assert_eq!(edited["status"], "applied");
    assert_eq!(std::fs::read_to_string(workspace.join("sub/verified.txt"))?, "checked\n");
    let cp_id = edited["checkpointId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing checkpointId in {edited}"))?;
    let proj = srv.shell.thread_projection(tid)?;
    let checkpoint = proj["checkpoints"].as_array()
        .and_then(|rows| rows.iter().find(|c| c["id"] == cp_id))
        .ok_or_else(|| format!("autoCheckpoint {cp_id} missing from projection"))?;
    assert_eq!(checkpoint["files"], json!([]), "autoCheckpoint must precede the edit");
    let verify = &edited["verify"];
    assert!(verify.is_object(), "missing verify object: {edited}");
    assert_eq!(verify["status"], "completed", "{verify}");
    assert_eq!(verify["exitCode"], 0, "{verify}");
    assert!(verify["stdout"].as_str().is_some_and(|s| s.contains("sub/")), "{verify}");

    let (st_cwd, body_cwd) = dc.raw(&[], 3, "coop_direct_edit", json!({
        "threadId": tid,
        "operations": [{ "op": "write", "path": "sub/blocked.txt", "content": "no\n" }],
        "verify": { "command": "git", "args": ["status"], "cwd": "../outside", "waitMs": 5000 }
    })).await?;
    assert_rejected(st_cwd, &body_cwd, "verify cwd traversal");
    assert!(!workspace.join("sub/blocked.txt").exists());

    let mut invalid_verify = vec![json!({"command":"git","cwd":"sub/verified.txt"})];
    if cfg!(windows) {
        invalid_verify.push(json!({"command":"build.cmd","args":["unsafe"]}));
    }
    for (i, verify) in invalid_verify.into_iter().enumerate() {
        let (status, body) = dc.raw(&[], 30 + i as u64, "coop_direct_edit", json!({
            "threadId": tid,
            "operations": [{"op":"write","path":"sub/blocked.txt","content":"no"}],
            "verify":verify
        })).await?;
        assert_rejected(status, &body, "invalid verify invocation");
        assert!(!workspace.join("sub/blocked.txt").exists());
    }

    // Batch concurrent dispatch_task via `tasks` array (1..8).
    std::fs::create_dir_all(home.0.join("caches"))?;
    std::fs::write(home.0.join("caches/claudeAgent.json"), json!({
        "installed": true, "auth": {"status": "authenticated"},
        "models": [{"slug": "claude-sonnet-4-6", "isDefault": true}]
    }).to_string())?;
    let dispatched = dc.ok(4, "coop_dispatch_task", json!({
        "tasks": [
            {
                "projectId": project_id, "title": "Batch A", "prompt": "Run task A",
                "isolation": "root", "runtimeMode": "full-access"
            },
            {
                "projectId": project_id, "title": "Batch B", "prompt": "Run task B",
                "isolation": "root", "runtimeMode": "auto"
            }
        ]
    })).await?;
    let results = dispatched["results"].as_array().ok_or("missing results array")?;
    assert_eq!(results.len(), 2, "{dispatched}");
    let r0 = item_body(&results[0]);
    let r1 = item_body(&results[1]);
    let t0 = r0["threadId"].as_str().filter(|s| !s.is_empty()).ok_or("missing results[0].threadId")?;
    let t1 = r1["threadId"].as_str().filter(|s| !s.is_empty()).ok_or("missing results[1].threadId")?;
    assert_ne!(t0, t1);
    for r in [r0, r1] {
        assert_eq!(r["projectId"], project_id);
        assert_eq!(r["runtimeMode"], "auto");
    }
    assert_eq!(srv.shell.thread_projection(t0)?["thread"]["title"], "[Gemini] Batch A");
    assert_eq!(srv.shell.thread_projection(t1)?["thread"]["title"], "[Gemini] Batch B");

    let nine: Vec<Value> = (0..9)
        .map(|i| json!({ "projectId": project_id, "title": format!("T{i}"), "prompt": "P" }))
        .collect();
    for bad_tasks in [json!([]), Value::Array(nine)] {
        let (st, body) = dc.raw(&[], 5, "coop_dispatch_task", json!({ "tasks": bad_tasks })).await?;
        assert_rejected(st, &body, "dispatch_task tasks bounds");
    }
    Ok(())
}

#[tokio::test]
async fn direct_session_plan_updates_native_events_and_projection() -> TestResult {
    let home = TempDir::new("direct-plan")?;
    let workspace = home.0.join("ws");
    std::fs::create_dir_all(&workspace)?;
    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };
    let mut stream = srv.shell.event_sink().subscribe_all();

    let started = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Native Plan",
        "prompt": "Track plan natively", "runtimeMode": "auto",
        "plan": [
            { "step": "Inspect files", "status": "in_progress", "subtitle": "Read gateway" },
            { "step": "Verify tests", "status": "pending" }
        ]
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;

    let mut start_events = Vec::new();
    while !stream.is_empty() {
        let ev = stream.try_recv()?;
        if ev.event.base.thread_id == tid {
            start_events.push(ev.event.clone());
        }
    }
    let start_plan_ev = start_events
        .iter()
        .find(|e| e.event_type == "plan.updated")
        .ok_or("missing native plan.updated event on start")?;
    assert_eq!(start_plan_ev.payload["kind"], "todo_list");
    assert_eq!(start_plan_ev.payload["threadId"], tid);
    let s_steps = start_plan_ev.payload["steps"].as_array().ok_or("missing start steps")?;
    assert_eq!(s_steps.len(), 2);
    assert!(s_steps[0]["text"].as_str().is_some_and(|t| t.contains("Inspect files")));
    assert_eq!(s_steps[0]["status"], "running");
    assert!(s_steps[1]["text"].as_str().is_some_and(|t| t.contains("Verify tests")));
    assert_eq!(s_steps[1]["status"], "pending");
    assert!(start_events.iter().any(|e| {
        e.event_type == "turn-item.updated"
            && e.payload["type"] == "todo_list"
            && e.payload["planId"].as_str().is_some_and(|s| !s.is_empty())
            && e.payload["steps"].as_array().map(Vec::len) == Some(2)
    }));

    let proj1 = srv.shell.thread_projection(tid)?;
    let todo1 = proj1["plans"]
        .as_array()
        .and_then(|rows| rows.iter().find(|p| p["kind"] == "todo_list"))
        .ok_or("missing todo_list plan in thread projection")?;
    assert_eq!(todo1["steps"][0]["status"], "running");
    assert_eq!(todo1["steps"][1]["status"], "pending");
    assert!(proj1["turnItems"].as_array().is_some_and(|items| {
        items.iter().any(|i| i["type"] == "todo_list" && i["steps"].as_array().map(Vec::len) == Some(2))
    }));

    dc.ok(2, "coop_direct_session", json!({
        "action": "progress", "threadId": tid, "message": "Finished step 1",
        "plan": [
            { "step": "Inspect files", "status": "completed", "subtitle": "Done" },
            { "step": "Verify tests", "status": "in_progress" }
        ]
    })).await?;

    let mut prog_events = Vec::new();
    while !stream.is_empty() {
        let ev = stream.try_recv()?;
        if ev.event.base.thread_id == tid {
            prog_events.push(ev.event.clone());
        }
    }
    let prog_plan_ev = prog_events
        .iter()
        .find(|e| e.event_type == "plan.updated")
        .ok_or("missing native plan.updated event on progress")?;
    assert_eq!(prog_plan_ev.payload["steps"][0]["status"], "completed");
    assert_eq!(prog_plan_ev.payload["steps"][1]["status"], "running");
    assert!(prog_events.iter().any(|e| {
        e.event_type == "turn-item.updated"
            && e.payload["type"] == "todo_list"
            && e.payload["steps"][0]["status"] == "completed"
            && e.payload["steps"][1]["status"] == "running"
    }));

    let proj2 = srv.shell.thread_projection(tid)?;
    let todo2 = proj2["plans"]
        .as_array()
        .and_then(|rows| rows.iter().find(|p| p["kind"] == "todo_list"))
        .ok_or("missing updated todo_list plan in projection")?;
    assert_eq!(todo2["steps"][0]["status"], "completed");
    assert_eq!(todo2["steps"][1]["status"], "running");

    let (st_bad, body_bad) = dc.raw(&[], 3, "coop_direct_session", json!({
        "action": "progress", "threadId": tid, "message": "Bad plan",
        "plan": [{ "step": "Invalid", "status": "unknown_status" }]
    })).await?;
    assert_rejected(st_bad, &body_bad, "invalid plan status");
    dc.ok(4, "coop_direct_session", json!({
        "action": "complete", "threadId": tid, "summary":"Done"
    })).await?;
    let final_view = srv.shell.thread_projection(tid)?;
    assert!(final_view["plans"].as_array().is_some_and(|rows| rows.iter().any(|p|
        p["kind"]=="todo_list" && p["status"]=="completed" && p["steps"][1]["status"]=="completed")));
    assert!(final_view["turnItems"].as_array().is_some_and(|rows| rows.iter().any(|i|
        i["type"]=="todo_list" && i["status"]=="completed" && i["completedAt"].is_string())));
    Ok(())
}
