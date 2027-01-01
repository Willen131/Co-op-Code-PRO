//! Full-chain HTTP tests for direct exec (run/poll/kill/fold/expand), thread query/read, workspace batch, multi-watch, approvals, and prompt resolution
//! Isolated tempdirs, loopback listeners, zero sleep/polling, zero panic macros

use axum::http::StatusCode;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_gateway::{format_unix_secs_rfc3339, random_hex, unix_now_secs};
use coop_server_runtime::CommitCommandInput;
use reqwest::Client;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::net::SocketAddr;
#[path = "external_mcp/direct_http.rs"]
mod direct_http;
#[path = "external_mcp/pending_request.rs"]
mod pending_request;
use direct_http::*;
use pending_request::seed_pending_request;

struct DirectClient<'a> {
    client: &'a Client,
    addr: SocketAddr,
    token: &'a str,
}

impl<'a> DirectClient<'a> {
    async fn ok(&self, id: u64, name: &str, args: Value) -> TestResult<Value> {
        mcp_ok(self.client, self.addr, self.token, &[], id, name, args).await
    }
    async fn ok_hdr(&self, hdrs: &[(&str, &str)], id: u64, name: &str, args: Value) -> TestResult<Value> {
        mcp_ok(self.client, self.addr, self.token, hdrs, id, name, args).await
    }
    async fn raw(&self, hdrs: &[(&str, &str)], id: u64, name: &str, args: Value) -> TestResult<(StatusCode, Value)> {
        mcp_raw(self.client, self.addr, self.token, hdrs, id, name, args).await
    }
}

fn item_body(row: &Value) -> &Value {
    row.get("result").filter(|v| v.is_object()).unwrap_or(row)
}

fn assert_plan_summary(plan: &Value, completed: u64, total: usize) {
    assert_eq!(plan["completed"], completed, "plan completed: {plan}");
    assert_eq!(plan["total"], total, "plan total: {plan}");
    assert_eq!(plan["steps"].as_array().map(Vec::len), Some(total), "plan steps len: {plan}");
}

fn assert_subagent_meta(subagents: &Value, id: &str, driver: &str, model: &str) {
    let found = subagents.as_array().is_some_and(|rows| {
        rows.iter().any(|s| s["id"] == id && s["driver"] == driver && s["model"] == model)
    });
    assert!(found, "missing subagent ({id}, {driver}, {model}) in {subagents}");
}

async fn seed_subagent(
    shell: &ShellStore, thread_id: &str, run_id: &str, subagent_id: &str, driver: &str, model: &str,
) -> TestResult {
    let stamp = format_unix_secs_rfc3339(unix_now_secs());
    let nonce = format!("fixture-sub:{}", random_hex(12));
    let payload = json!({
        "id": subagent_id, "threadId": thread_id, "runId": run_id, "parentNodeId": "root",
        "origin": "app_owned", "driver": driver, "providerInstanceId": driver,
        "providerThreadId": null, "childThreadId": null, "title": "Seeded Worker",
        "model": model, "modelSelection": { "instanceId": driver, "model": model, "options": [] },
        "status": "running", "result": null,
        "startedAt": stamp, "completedAt": null, "updatedAt": stamp
    });
    let event = OrchestrationDomainEvent {
        base: EventBase {
            id: format!("{nonce}:0"), thread_id: thread_id.to_owned(),
            run_id: Some(run_id.to_owned()), node_id: Some("root".into()),
            driver: Some(driver.to_owned()), provider_instance_id: Some(driver.to_owned()),
            raw_event_id: None, occurred_at: stamp.clone(),
        },
        event_type: "subagent.updated".into(),
        payload,
    };
    shell.event_sink().commit_command(CommitCommandInput {
        command_id: nonce, command_type: "provider.event".into(),
        aggregate_kind: "thread".into(), aggregate_id: thread_id.to_owned(),
        occurred_at: stamp, actor_kind: "provider".into(),
        events: vec![event], effects: vec![], cancel_outbox: None, barrier_threads: vec![],
    }).await?;
    Ok(())
}

#[tokio::test]
async fn direct_exec_run_poll_and_kill_without_polling_loops() -> TestResult {
    let home = TempDir::new("direct-exec")?;
    let workspace = home.0.join("ws");
    std::fs::create_dir_all(&workspace)?;
    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };

    let started = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Exec Runner",
        "prompt": "Run commands", "runtimeMode": "auto"
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;

    #[cfg(windows)]
    let (short_cmd, long_cmd) = (
        "echo DIRECT_OUT_OK & echo DIRECT_ERR_OK 1>&2",
        "echo DIRECT_ACTIVE & powershell.exe -NoLogo -NoProfile -NonInteractive -Command [Threading.ManualResetEvent]::new($false).WaitOne()",
    );
    #[cfg(unix)]
    let (short_cmd, long_cmd) = (
        "echo DIRECT_OUT_OK; echo DIRECT_ERR_OK >&2",
        "echo DIRECT_ACTIVE; mkfifo direct-wait && cat direct-wait",
    );

    let done = dc.ok(2, "coop_direct_exec", json!({
        "threadId": tid, "mode": "run", "command": short_cmd, "waitMs": 5000
    })).await?;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["exitCode"], 0);
    assert!(done["commandId"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(done["stdout"].as_str().is_some_and(|s| s.contains("DIRECT_OUT_OK")), "{done}");
    assert!(done["stderr"].as_str().is_some_and(|s| s.contains("DIRECT_ERR_OK")), "{done}");

    let running = dc.ok(3, "coop_direct_exec", json!({
        "threadId": tid, "mode": "run", "command": long_cmd, "waitMs": 0
    })).await?;
    assert_eq!(running["status"], "running");
    let cmd_id = running["commandId"].as_str().ok_or("missing commandId")?;
    assert!(running["stdout"].is_string() && running["stderr"].is_string());

    let polled = tokio::time::timeout(std::time::Duration::from_secs(5), dc.ok(4, "coop_direct_exec", json!({
        "threadId": tid, "mode": "poll", "commandId": cmd_id, "waitMs": 15000
    }))).await??;
    assert_eq!(polled["commandId"], cmd_id);
    assert_eq!(polled["status"], "running");
    assert!(polled["stdout"].as_str().is_some_and(|out| out.contains("DIRECT_ACTIVE")), "{polled}");
    let drained = dc.ok(7, "coop_direct_exec", json!({
        "threadId": tid, "mode": "poll", "commandId": cmd_id, "waitMs": 0
    })).await?;
    assert_eq!(drained["stdout"], "");
    assert_eq!(drained["dietRef"], polled["dietRef"]);

    let killed = dc.ok(5, "coop_direct_exec", json!({
        "threadId": tid, "mode": "kill", "commandId": cmd_id, "waitMs": 5000
    })).await?;
    assert_eq!(killed["commandId"], cmd_id);
    assert_eq!(killed["status"], "cancelled");

    let (st_bad, body_bad) = dc.raw(&[], 6, "coop_direct_exec", json!({
        "threadId": tid, "mode": "poll", "commandId": "direct-command:missing"
    })).await?;
    assert_rejected(st_bad, &body_bad, "poll unknown commandId");
    Ok(())
}

#[tokio::test]
async fn read_thread_messages_pagination_and_pending_prompts() -> TestResult {
    let home = TempDir::new("direct-read")?;
    let workspace = home.0.join("ws");
    std::fs::create_dir_all(&workspace)?;
    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "approval-required").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };

    let started = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Read Thread",
        "prompt": "MSG_ONE_INITIAL", "runtimeMode": "approval-required"
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;

    srv.shell.dispatch_command(&json!({
        "type": "message.dispatch", "threadId": tid, "commandId": random_hex(16),
        "messageId": random_hex(16), "text": "MSG_TWO_DESKTOP",
        "attachments": [], "dispatchMode": { "type": "queue_after_active" }
    }))?;
    dc.ok(2, "coop_direct_session", json!({
        "action": "progress", "threadId": tid, "message": "MSG_THREE_PROGRESS"
    })).await?;

    let pending = dc.ok(3, "coop_direct_edit", json!({
        "threadId": tid, "waitMs": 0,
        "operations": [{ "op": "write", "path": "pending.txt", "content": "wait" }]
    })).await?;
    assert_eq!(pending["status"], "approval_pending");
    let req_id = pending["requestId"].as_str().ok_or("missing requestId")?;

    let page1 = dc.ok(4, "coop_read_thread", json!({
        "threadId": tid, "offset": 0, "limit": 2
    })).await?;
    assert_eq!(page1["threadId"], tid);
    assert_eq!(page1["offset"], 0);
    assert_eq!(page1["limit"], 2);
    assert_eq!(page1["returned"], 2);
    assert_eq!(page1["totalMessages"], 3);
    assert_eq!(page1["hasMore"], true);
    assert_eq!(page1["nextOffset"], 2);
    assert!(page1["pendingPrompts"].as_array().is_some_and(|p| {
        p.iter().any(|row| row["requestId"] == req_id && row["status"] == "pending")
    }));
    assert_eq!(page1["pendingPrompts"][0]["options"], json!([
        {"decision":"cancel","label":"Cancel"},
        {"decision":"decline","label":"Decline"},
        {"decision":"accept","label":"Allow once"}
    ]));

    let page2 = dc.ok_hdr(
        &[("Coop-Mode-Limit", "approval-required/plan")],
        5,
        "coop_read_thread",
        json!({ "threadId": tid, "offset": 2, "limit": 2 }),
    ).await?;
    assert_eq!(page2["returned"], 1);
    assert_eq!(page2["hasMore"], false);
    assert!(page2["nextOffset"].is_null());

    let combined = format!("{}{}", page1["messages"], page2["messages"]);
    for needle in ["MSG_ONE_INITIAL", "MSG_TWO_DESKTOP", "MSG_THREE_PROGRESS"] {
        assert!(combined.contains(needle), "missing {needle} in {combined}");
    }

    let (st_missing, body_missing) = dc.raw(&[], 6, "coop_read_thread", json!({
        "threadId": "thread_missing_404", "offset": 0, "limit": 5
    })).await?;
    assert_rejected(st_missing, &body_missing, "read missing thread");
    Ok(())
}

#[tokio::test]
async fn direct_pending_approval_blocks_self_approval_and_allows_exact_retry() -> TestResult {
    // 1. approval-required: edit returns approval_pending, self-approve returns 403, exact retry succeeds.
    let home1 = TempDir::new("direct-appr-req")?;
    let ws1 = home1.0.join("ws");
    std::fs::create_dir_all(&ws1)?;
    let tok1 = random_hex(24);
    let srv1 = spawn_direct_mcp(&home1.0, vec![ws1.clone()], &tok1, "approval-required").await?;
    let client = no_redirect_client()?;
    let dc1 = DirectClient { client: &client, addr: srv1.addr, token: &tok1 };

    let s1 = dc1.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": ws1, "title": "Supervised Edit",
        "prompt": "Wait for approval", "runtimeMode": "approval-required"
    })).await?;
    let tid1 = s1["threadId"].as_str().ok_or("missing tid1")?;
    let edit_args = json!({
        "threadId": tid1, "waitMs": 0,
        "operations": [{ "op": "write", "path": "approved.txt", "content": "ok" }]
    });
    let pending1 = dc1.ok(2, "coop_direct_edit", edit_args.clone()).await?;
    assert_eq!(pending1["status"], "approval_pending");
    let req1 = pending1["requestId"].as_str().ok_or("missing req1")?;
    assert!(!ws1.join("approved.txt").exists());

    let (st_self1, body_self1) = dc1.raw(&[], 3, "coop_resolve_prompt", json!({
        "threadId": tid1, "requestId": req1, "decision": "accept"
    })).await?;
    assert_forbidden(st_self1, &body_self1, "approval-required self-approval");

    for decision in ["acceptForSession", "acceptAlways"] {
        assert!(srv1.shell.dispatch_command(&json!({
            "type":"runtime-request.respond", "commandId":random_hex(16),
            "threadId":tid1, "requestId":req1, "decision":decision
        })).is_err());
    }

    srv1.shell.dispatch_command(&json!({
        "type": "runtime-request.respond", "threadId": tid1,
        "commandId": random_hex(16), "requestId": req1, "decision": "accept"
    }))?;
    let mut retry_edit = edit_args;
    retry_edit["requestId"] = json!(req1);
    let mut altered = retry_edit.clone();
    altered["operations"][0]["content"] = json!("tampered");
    let (st_alt, body_alt) = dc1.raw(&[], 4, "coop_direct_edit", altered).await?;
    assert_forbidden(st_alt, &body_alt, "altered args with approved requestId");
    assert!(!ws1.join("approved.txt").exists());

    dc1.ok(5, "coop_direct_edit", retry_edit).await?;
    assert_eq!(std::fs::read_to_string(ws1.join("approved.txt"))?, "ok");

    // 2. auto-accept-edits: edit auto-runs, command needs approval, self-approve returns 403.
    let home2 = TempDir::new("direct-auto-edits")?;
    let ws2 = home2.0.join("ws");
    std::fs::create_dir_all(&ws2)?;
    let tok2 = random_hex(24);
    let srv2 = spawn_direct_mcp(&home2.0, vec![ws2.clone()], &tok2, "auto-accept-edits").await?;
    let dc2 = DirectClient { client: &client, addr: srv2.addr, token: &tok2 };

    let s2 = dc2.ok(6, "coop_direct_session", json!({
        "action": "start", "workspacePath": ws2, "title": "Edits Only",
        "prompt": "Edits allowed, commands gated", "runtimeMode": "auto-accept-edits"
    })).await?;
    let tid2 = s2["threadId"].as_str().ok_or("missing tid2")?;
    dc2.ok(7, "coop_direct_edit", json!({
        "threadId": tid2, "operations": [{ "op": "write", "path": "auto.txt", "content": "yes" }]
    })).await?;
    assert_eq!(std::fs::read_to_string(ws2.join("auto.txt"))?, "yes");

    let exec_args = json!({ "threadId": tid2, "mode": "run", "command": "echo CMD_OK", "waitMs": 0 });
    let pending2 = dc2.ok(8, "coop_direct_exec", exec_args.clone()).await?;
    assert_eq!(pending2["status"], "approval_pending");
    let req2 = pending2["requestId"].as_str().ok_or("missing req2")?;

    let (st_self2, body_self2) = dc2.raw(&[], 9, "coop_resolve_prompt", json!({
        "threadId": tid2, "requestId": req2, "decision": "accept"
    })).await?;
    assert_forbidden(st_self2, &body_self2, "auto-accept-edits command self-approval");

    srv2.shell.dispatch_command(&json!({
        "type": "runtime-request.respond", "threadId": tid2,
        "commandId": random_hex(16), "requestId": req2, "decision": "accept"
    }))?;
    let mut retry_exec = exec_args;
    retry_exec["requestId"] = json!(req2);
    retry_exec["waitMs"] = json!(5000);
    let ran = dc2.ok(10, "coop_direct_exec", retry_exec).await?;
    assert_eq!(ran["status"], "completed");
    assert!(ran["stdout"].as_str().is_some_and(|s| s.contains("CMD_OK")), "{ran}");
    Ok(())
}

#[tokio::test]
async fn resolve_prompt_enforces_mode_ceilings_and_resolves_within_authority() -> TestResult {
    let home = TempDir::new("direct-resolve")?;
    let workspace = home.0.join("ws");
    std::fs::create_dir_all(&workspace)?;
    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };

    let project_id = format!("proj_{}", random_hex(8));
    srv.shell.mutate_project(&json!({
        "type": "project.create", "commandId": format!("cmd_{}", random_hex(8)),
        "projectId": project_id, "title": "Resolve WS",
        "workspaceRoot": workspace.display().to_string()
    }))?;
    let created = srv.shell.launch_thread(&json!({
        "projectId": project_id, "title": "Worker Thread", "runtimeMode": "auto",
        "interactionMode": "default", "workspaceStrategy": { "type": "root" }
    }))?;
    let tid = created["threadId"].as_str().ok_or("missing threadId")?;

    let req_cmd = format!("req-cmd-{}", random_hex(6));
    let req_q = format!("req-q-{}", random_hex(6));
    seed_pending_request(&srv.shell, tid, "node-cmd", &req_cmd, "command", 0).await?;
    seed_pending_request(&srv.shell, tid, "node-q", &req_q, "user_input", 1).await?;
    let req_cancel = format!("req-cancel-{}", random_hex(6));
    seed_pending_request(&srv.shell, tid, "node-cancel", &req_cancel, "user_input", 2).await?;

    // Over-privileged approvals narrowed below command requirement must fail with HTTP 403.
    for (label, limit) in [
        ("approval-required ceiling", "approval-required/default"),
        ("auto-accept-edits ceiling on command", "auto-accept-edits/default"),
        ("plan mode ceiling", "auto/plan"),
    ] {
        let (st, body) = dc.raw(&[("Coop-Mode-Limit", limit)], 1, "coop_resolve_prompt", json!({
            "threadId": tid, "requestId": req_cmd, "decision": "accept"
        })).await?;
        assert_forbidden(st, &body, label);
    }

    // Wrong response kind (answers for command approval, decision for user_input) -> HTTP 403.
    let (st_w1, body_w1) = dc.raw(&[], 2, "coop_resolve_prompt", json!({
        "threadId": tid, "requestId": req_cmd, "answers": { "q1": "yes" }
    })).await?;
    assert_forbidden(st_w1, &body_w1, "answers for approval prompt");
    let (st_w2, body_w2) = dc.raw(&[], 3, "coop_resolve_prompt", json!({
        "threadId": tid, "requestId": req_q, "decision": "accept"
    })).await?;
    assert_forbidden(st_w2, &body_w2, "decision for user_input prompt");
    for (rpc_id, value, reason) in [
        (13, json!(["yes", "no"]), "multiple answers to single question"),
        (14, json!({"answers":["   "]}), "answers must be non-blank strings"),
    ] {
        let (status, body) = dc.raw(&[], rpc_id, "coop_resolve_prompt", json!({
            "threadId": tid, "requestId": req_q, "answers": {"q1": value}
        })).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["isError"], true, "{body}");
        assert_eq!(body["result"]["content"][0]["text"], format!("invalid JSON-RPC request: {reason}"));
    }
    let projection = srv.shell.thread_projection(tid)?;
    let pending = projection["runtimeRequests"].as_array().ok_or("missing requests")?;
    assert!(pending.iter().any(|r| r["id"] == req_q && r["status"] == "pending"));
    let cancel = json!({"threadId":tid,"requestId":req_cancel,"decision":"cancel"});
    let mut mixed = cancel.clone();
    mixed["answers"] = json!({"q1":"yes"});
    let (st, body) = dc.raw(&[], 10, "coop_resolve_prompt", mixed).await?;
    assert_forbidden(st, &body, "mixed cancellation and answers");
    let (st, body) = dc.raw(&[("Coop-Mode-Limit", "auto/plan")], 11, "coop_resolve_prompt", cancel.clone()).await?;
    assert_forbidden(st, &body, "question cancellation above ceiling");
    let dismissed = dc.ok(12, "coop_resolve_prompt", cancel).await?;
    assert_eq!(dismissed["decision"], "cancel");

    // Direct local approvals must be desktop-approved even when caller holds an auto ceiling.
    let ds = dc.ok(7, "coop_direct_session", json!({
        "action": "start", "projectId": project_id, "title": "Desktop Only",
        "prompt": "Direct approval check", "runtimeMode": "approval-required"
    })).await?;
    let d_tid = ds["threadId"].as_str().ok_or("missing direct tid")?;
    let d_pend = dc.ok(8, "coop_direct_edit", json!({
        "threadId": d_tid, "waitMs": 0,
        "operations": [{ "op": "write", "path": "gated.txt", "content": "x" }]
    })).await?;
    assert_eq!(d_pend["status"], "approval_pending");
    let (st_direct, body_direct) = dc.raw(&[], 9, "coop_resolve_prompt", json!({
        "threadId": d_tid, "requestId": d_pend["requestId"], "decision": "accept"
    })).await?;
    assert_forbidden(st_direct, &body_direct, "direct local approval requires desktop");

    // Within auto ceiling: resolving both command decision and user_input answers succeeds.
    let res_cmd = dc.ok(4, "coop_resolve_prompt", json!({
        "threadId": tid, "requestId": req_cmd, "decision": "accept"
    })).await?;
    assert_eq!(res_cmd["status"], "resolved");
    assert_eq!(res_cmd["decision"], "accept");

    let res_q = dc.ok(5, "coop_resolve_prompt", json!({
        "threadId": tid, "requestId": req_q, "answers": { "q1": "yes" }
    })).await?;
    assert_eq!(res_q["status"], "resolved");
    assert_eq!(res_q["kind"], "user_input");

    let read_after = dc.ok(6, "coop_read_thread", json!({
        "threadId": tid, "offset": 0, "limit": 10
    })).await?;
    assert_eq!(read_after["pendingPrompts"], json!([]));
    let proj = srv.shell.thread_projection(tid)?;
    let reqs = proj["runtimeRequests"].as_array().ok_or("runtimeRequests")?;
    assert!(reqs.iter().any(|r| r["id"] == req_cmd && r["status"] == "resolved"));
    assert!(reqs.iter().any(|r| r["id"] == req_q && r["status"] == "resolved"));
    assert!(reqs.iter().any(|r| r["id"] == req_cancel && r["decision"] == "cancel"));
    Ok(())
}

#[tokio::test]
async fn direct_exec_folds_large_output_and_expands_diet_ref() -> TestResult {
    let home = TempDir::new("direct-exec-diet")?;
    let workspace = home.0.join("ws");
    std::fs::create_dir_all(&workspace)?;
    let mut log_body = String::new();
    for i in 1..=220 {
        if i == 110 {
            log_body.push_str("LINE_110_NEEDLE_D1_TOKEN_0123456789abcdefghijklmnopqrstuvwxyz\n");
        } else {
            let _ = writeln!(
                log_body,
                "LINE_{i:03}_PADDING_0123456789abcdefghijklmnopqrstuvwxyz0123456789"
            );
        }
    }
    std::fs::write(workspace.join("big.log"), &log_body)?;

    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };

    let started = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Diet Exec",
        "prompt": "Fold large output", "runtimeMode": "auto"
    })).await?;
    let tid = started["threadId"].as_str().ok_or("missing threadId")?;

    #[cfg(windows)]
    let cmd = "type big.log & echo ERR_TAIL_D1 1>&2";
    #[cfg(unix)]
    let cmd = "cat big.log; echo ERR_TAIL_D1 >&2";

    let done = dc.ok(2, "coop_direct_exec", json!({
        "threadId": tid, "mode": "run", "command": cmd, "waitMs": 5000
    })).await?;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["exitCode"], 0);
    let stdout = done["stdout"].as_str().ok_or("missing stdout")?;
    let stderr = done["stderr"].as_str().ok_or("missing stderr")?;
    assert!(
        stdout.len() + stderr.len() <= 6 * 1024,
        "folded stdout+stderr exceeded 6 KiB: {} + {}",
        stdout.len(),
        stderr.len()
    );
    let diet_ref = done["dietRef"]
        .as_str()
        .filter(|s| s.trim_start_matches('#').starts_with("ref_"))
        .ok_or_else(|| format!("missing dietRef in {done}"))?;

    let grep_res = dc.ok(3, "coop_direct_exec", json!({
        "threadId": tid, "mode": "expand", "dietRef": diet_ref,
        "grep": "NEEDLE_D1_TOKEN", "startLine": 100, "endLine": 120
    })).await?;
    let grep_text = grep_res["text"].as_str().ok_or("missing expand grep text")?;
    assert!(grep_text.contains("NEEDLE_D1_TOKEN"), "{grep_res}");
    assert!(!grep_text.contains("LINE_001_"), "{grep_res}");

    let page1 = dc.ok(4, "coop_direct_exec", json!({
        "threadId": tid, "mode": "expand", "dietRef": diet_ref,
        "offset": 0, "maxBytes": 256
    })).await?;
    let page1_text = page1["text"].as_str().ok_or("missing expand page1 text")?;
    assert!(!page1_text.is_empty() && page1_text.len() <= 256, "{page1}");
    assert!(page1_text.contains("LINE_001_"), "{page1}");

    let next_offset = page1["nextOffset"].as_u64().ok_or("missing nextOffset")?;
    assert_eq!(next_offset, page1_text.len() as u64);
    let page2 = dc.ok(5, "coop_direct_exec", json!({
        "threadId": tid, "mode": "expand", "dietRef": diet_ref,
        "offset": next_offset, "maxBytes": 256
    })).await?;
    let page2_text = page2["text"].as_str().ok_or("missing expand page2 text")?;
    assert!(!page2_text.is_empty() && page2_text.len() <= 256, "{page2}");
    assert_ne!(page2_text, page1_text);

    let (st_bad, body_bad) = dc.raw(&[], 6, "coop_direct_exec", json!({
        "threadId": tid, "mode": "expand", "dietRef": "ref_deadbeef",
        "offset": 0, "maxBytes": 128
    })).await?;
    assert_rejected(st_bad, &body_bad, "expand unknown dietRef");

    let huge = format!("FIRST_LINE\n{}\nLAST_LINE\n", "x".repeat(5 * 1024 * 1024));
    std::fs::write(workspace.join("big.log"), huge)?;
    let large = dc.ok(7, "coop_direct_exec", json!({
        "threadId": tid, "mode": "run", "command": cmd, "waitMs": 20000
    })).await?;
    assert_eq!(large["status"], "completed", "{large}");
    assert_eq!(large["clamped"], true);
    assert_eq!(large["truncated"], true);
    assert!(large["stdoutBytes"].is_null());
    let preview = large["stdout"].as_str().ok_or("missing preview")?;
    assert!(preview.len() <= 3072 && preview.starts_with("FIRST_LINE") && preview.contains("LAST_LINE"));
    let first = dc.ok(8, "coop_direct_exec", json!({
        "threadId": tid, "mode": "expand", "dietRef": large["dietRef"], "maxBytes": 128
    })).await?;
    assert_eq!(first["clamped"], true);
    assert!(first["text"].as_str().is_some_and(|s| s.starts_with("FIRST_LINE")));
    let total = first["totalBytes"].as_u64().ok_or("missing size")?;
    assert!((128..=4 * 1024 * 1024).contains(&total));
    let last = dc.ok(9, "coop_direct_exec", json!({
        "threadId": tid, "mode": "expand", "dietRef": large["dietRef"], "offset": total - 128
    })).await?;
    let tail = last["text"].as_str().ok_or("missing end")?;
    assert!(tail.contains("LAST_LINE") && tail.contains("ERR_TAIL_D1"), "{last}");
    let drained = dc.ok(10, "coop_direct_exec", json!({
        "threadId": tid, "mode": "poll", "commandId": large["commandId"], "waitMs": 15000
    })).await?;
    assert_eq!(drained["status"], "completed");
    assert_eq!(drained["stdout"], "");
    assert_eq!(drained["stderr"], "");
    assert_eq!(drained["dietRef"], large["dietRef"]);
    Ok(())
}

#[tokio::test]
async fn read_thread_query_plan_subagents_workspace_batch_and_multi_watch() -> TestResult {
    let home = TempDir::new("direct-d3-d4")?;
    let workspace = home.0.join("ws");
    let outside = home.0.join("outside");
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(&outside)?;
    std::fs::write(workspace.join("notes.txt"), "L1_BATCH_ALPHA\nL2_BATCH_NEEDLE\nL3_BATCH_OMEGA\n")?;
    std::fs::write(outside.join("secret.txt"), "TOP_SECRET_OUTSIDE\n")?;

    let token = random_hex(24);
    let srv = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "auto").await?;
    let client = no_redirect_client()?;
    let dc = DirectClient { client: &client, addr: srv.addr, token: &token };

    let s1 = dc.ok(1, "coop_direct_session", json!({
        "action": "start", "workspacePath": workspace, "title": "Inspect UNIQUE_D3_QUERY",
        "prompt": "Track UNIQUE_D3_QUERY", "runtimeMode": "auto",
        "plan": [
            { "step": "Inspect files", "status": "in_progress", "subtitle": "Scan" },
            { "step": "Verify output", "status": "pending" }
        ]
    })).await?;
    let tid1 = s1["threadId"].as_str().ok_or("missing tid1")?;
    let run1 = s1["runId"].as_str().ok_or("missing run1")?;
    let project_id = s1["projectId"].as_str().ok_or("missing projectId")?;
    dc.ok(2, "coop_direct_session", json!({
        "action": "progress", "threadId": tid1, "message": "Step 1 complete",
        "plan": [
            { "step": "Inspect files", "status": "completed", "subtitle": "Done" },
            { "step": "Verify output", "status": "in_progress" }
        ]
    })).await?;
    let sub_id = format!("sub_{}", random_hex(8));
    seed_subagent(&srv.shell, tid1, run1, &sub_id, "codex", "gpt-5.4").await?;

    let s2 = dc.ok(3, "coop_direct_session", json!({
        "action": "start", "projectId": project_id, "title": "Second Worker",
        "prompt": "Track second", "runtimeMode": "auto",
        "plan": [{ "step": "Standby", "status": "pending" }]
    })).await?;
    let tid2 = s2["threadId"].as_str().ok_or("missing tid2")?;

    let found = dc.ok(4, "coop_read_thread", json!({ "query": "UNIQUE_D3_QUERY" })).await?;
    assert!(found["threads"].as_array().is_some_and(|rows| rows.iter().any(|t| t["threadId"] == tid1)), "{found}");

    let read1 = dc.ok(5, "coop_read_thread", json!({ "threadId": tid1, "offset": 0, "limit": 10 })).await?;
    assert_plan_summary(&read1["plan"], 1, 2);
    assert_subagent_meta(&read1["subagents"], &sub_id, "codex", "gpt-5.4");

    let batch = dc.ok(6, "coop_read_workspace", json!({
        "projectId": project_id, "mode": "batch",
        "requests": [
            { "mode": "list" },
            { "mode": "search", "query": "BATCH_NEEDLE", "regex": false },
            { "mode": "read", "path": "notes.txt", "startLine": 1, "endLine": 2 }
        ]
    })).await?;
    let results = batch["results"].as_array().ok_or("missing batch results")?;
    assert_eq!(results.len(), 3, "{batch}");
    assert!(item_body(&results[0]).to_string().contains("notes.txt"), "{batch}");
    assert!(item_body(&results[1]).to_string().contains("BATCH_NEEDLE"), "{batch}");
    let r2 = item_body(&results[2]).to_string();
    assert!(r2.contains("L1_BATCH_ALPHA") && r2.contains("L2_BATCH_NEEDLE") && !r2.contains("L3_BATCH_OMEGA"), "{r2}");
    for bad_reqs in [json!([]), Value::Array(vec![json!({ "mode": "list" }); 9])] {
        let (st, body) = dc.raw(&[], 7, "coop_read_workspace", json!({
            "projectId": project_id, "mode": "batch", "requests": bad_reqs
        })).await?;
        assert_rejected(st, &body, "batch requests bounds");
    }
    let (st_tr, body_tr) = dc.raw(&[], 8, "coop_read_workspace", json!({
        "projectId": project_id, "mode": "batch",
        "requests": [{ "mode": "read", "path": "../outside/secret.txt" }]
    })).await?;
    assert!(!body_tr.to_string().contains("TOP_SECRET_OUTSIDE"), "{body_tr}");
    let item_err = body_tr.pointer("/result/structuredContent/results/0")
        .is_some_and(|r| r["ok"] == false || r.get("error").is_some_and(|e| !e.is_null()));
    if !item_err { assert_rejected(st_tr, &body_tr, "batch traversal"); }

    let w_one = dc.ok(9, "coop_watch_thread", json!({ "threadId": tid1, "waitMs": 0 })).await?;
    assert_plan_summary(&w_one["plan"], 1, 2);
    assert_subagent_meta(&w_one["subagents"], &sub_id, "codex", "gpt-5.4");

    let w_multi = dc.ok(10, "coop_watch_thread", json!({ "threadIds": [tid1, tid2], "waitMs": 0 })).await?;
    let threads = w_multi["threads"].as_array().ok_or("missing watch threads")?;
    assert_eq!(threads.len(), 2, "{w_multi}");
    let t1 = threads.iter().find(|t| t["threadId"] == tid1).ok_or("missing tid1 in watch")?;
    assert_plan_summary(&t1["plan"], 1, 2);
    assert_subagent_meta(&t1["subagents"], &sub_id, "codex", "gpt-5.4");
    let t2 = threads.iter().find(|t| t["threadId"] == tid2).ok_or("missing tid2 in watch")?;
    assert_plan_summary(&t2["plan"], 0, 1);
    assert!(t2["subagents"].is_array());
    let cursor = w_multi["sequence"].as_u64().ok_or("no batch cursor")?;
    dc.ok(12, "coop_direct_session", json!({
        "action":"progress","threadId":tid2,"message":"Only the second thread changed"
    })).await?;
    let one = dc.ok(13, "coop_watch_thread", json!({
        "threadId":tid1,"waitMs":0,"afterSequence":cursor
    })).await?;
    assert_eq!(one["changed"], false);
    assert_eq!(one["sequence"], t1["sequence"]);
    let both = dc.ok(14, "coop_watch_thread", json!({
        "threadIds":[tid1,tid2],"waitMs":0,"afterSequence":cursor
    })).await?;
    assert_eq!(both["changed"], true);
    assert_eq!(both["threads"][0]["changed"], false);
    assert_eq!(both["threads"][1]["changed"], true);
    for bad_ids in [json!([]), Value::Array(vec![json!(tid1); 9])] {
        let (st, body) = dc.raw(&[], 11, "coop_watch_thread", json!({ "threadIds": bad_ids, "waitMs": 0 })).await?;
        assert_rejected(st, &body, "watch threadIds bounds");
    }
    Ok(())
}
