use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use coop_sqlite::SqliteKernel;
use serde_json::json;

use crate::attachments::AttachmentStore;
use crate::auth::random_hex;
use crate::ws_rpc_settings::{SettingsStore, build_server_config_snapshot};
use crate::ws_rpc_shell_store::{
    ShellStore, driver_allowed_by_policy, registered_checkout, resolve_real_model,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        Self::new_in(std::env::temp_dir(), tag)
    }

    fn scratch(tag: &str) -> TestResult<Self> {
        let base = std::env::var_os("COOP_TEST_SCRATCH_ROOT")
            .filter(|path| !path.is_empty())
            .map_or_else(std::env::temp_dir, PathBuf::from);
        Self::new_in(base, tag)
    }

    fn new_in(base: PathBuf, tag: &str) -> TestResult<Self> {
        let dir = base.join(format!("coop-fix10b-{tag}-{}", random_hex(8)));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> TestResult {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .status()?;
    if !status.success() {
        return Err(format!("git {:?} failed in {}", args, dir.display()).into());
    }
    Ok(())
}

fn init_repo(dir: &Path) -> TestResult {
    fs::create_dir_all(dir)?;
    git(dir, &["init", "-b", "main"])?;
    fs::write(dir.join("README.md"), "hello\n")?;
    git(dir, &["add", "."])?;
    git(dir, &["commit", "-m", "init"])?;
    Ok(())
}

fn open_store(home: &Path) -> TestResult<Arc<ShellStore>> {
    let sqlite = Arc::new(SqliteKernel::open(&home.join("state.sqlite"))?);
    Ok(Arc::new(ShellStore::new(sqlite, home.to_path_buf())))
}

#[test]
fn registered_checkout_covers_scratch_family_custom_worktrees_and_linked_git_files() -> TestResult {
    let home = TempDir::scratch("reg")?;
    let store = open_store(&home.0)?;
    store.allow_unattached_runs();
    let scratch_proj = store.ensure_scratch_project()?;
    let pid = scratch_proj["projectId"].as_str().ok_or("scratch id")?.to_owned();
    let launch = store.launch_thread(&json!({
        "projectId": pid, "threadId": "thr_root_12345678", "title": "Scratch root",
        "commandId": "cmd_root"
    }))?;
    let scratch_dir = launch["projection"]["thread"]["worktreePath"]
        .as_str()
        .ok_or("scratch dir")?
        .to_owned();
    let scratch_root = home.0.join("scratch").to_string_lossy().into_owned();
    assert!(registered_checkout(&home.0, store.sqlite(), &scratch_root, &scratch_dir, "thr_root_12345678"));
    let swapped = scratch_dir.replace('\\', "/");
    assert!(registered_checkout(&home.0, store.sqlite(), &scratch_root, &swapped, "thr_root_12345678"));

    // Register sideChat, subagent, 2-hop fork, and an unrelated thread sharing or probing the dir.
    for (tid, payload) in [
        ("thr_side", json!({"id":"thr_side","worktreePath":scratch_dir,"lineage":{"parentThreadId":"thr_root_12345678","rootThreadId":"thr_root_12345678","sideChat":true}})),
        ("thr_sub", json!({"id":"thr_sub","worktreePath":scratch_dir,"lineage":{"parentThreadId":"thr_root_12345678","rootThreadId":"thr_root_12345678","relationshipToParent":"subagent"}})),
        ("thr_fork1", json!({"id":"thr_fork1","worktreePath":scratch_dir,"forkedFrom":{"type":"run","threadId":"thr_root_12345678","runId":"r1"}})),
        ("thr_fork2", json!({"id":"thr_fork2","worktreePath":scratch_dir,"forkedFrom":{"type":"run","threadId":"thr_fork1","runId":"r2"}})),
        ("thr_other", json!({"id":"thr_other","worktreePath":scratch_dir,"lineage":{"rootThreadId":"thr_other"}})),
    ] {
        store.dispatch_command(&json!({
            "type": "thread.create", "commandId": format!("c_{tid}"),
            "threadId": tid, "projectId": pid, "title": tid
        }))?;
        let raw = payload.to_string();
        store.sqlite().submit_write(move |db| {
            db.execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json=?2 WHERE thread_id=?1",
                (tid, raw),
            )?;
            Ok(())
        })?;
    }
    for family_tid in ["thr_side", "thr_sub", "thr_fork1", "thr_fork2"] {
        assert!(registered_checkout(&home.0, store.sqlite(), &scratch_root, &scratch_dir, family_tid), "{family_tid}");
    }
    assert!(!registered_checkout(&home.0, store.sqlite(), &scratch_root, &scratch_dir, "thr_other"));
    let evil = home.0.join("scratch/evil-dir");
    fs::create_dir_all(&evil)?;
    assert!(!registered_checkout(&home.0, store.sqlite(), &scratch_root, &evil.to_string_lossy(), "thr_root_12345678"));
    Ok(())
}

#[test]
fn registered_checkout_allows_custom_worktrees_dir_and_linked_git_root() -> TestResult {
    let home = TempDir::new("wt-reg")?;
    let repo = home.0.join("repo");
    init_repo(&repo)?;
    let custom_wt = home.0.join("custom-wts");
    fs::create_dir_all(&custom_wt)?;
    let settings = SettingsStore::open(&home.0);
    settings.apply_patch(&json!({ "worktreesDirectory": custom_wt.to_string_lossy() }))?;
    let store = open_store(&home.0)?;
    store.allow_unattached_runs();
    let wt_path = custom_wt.join("repo/feat-1234");
    fs::create_dir_all(wt_path.parent().ok_or("parent")?)?;
    git(&repo, &["worktree", "add", "-b", "feat/reg", &wt_path.to_string_lossy(), "HEAD"])?;
    assert!(registered_checkout(
        &home.0,
        store.sqlite(),
        &repo.to_string_lossy(),
        &wt_path.to_string_lossy(),
        "t1"
    ));
    // A linked worktree (.git as a file) used as project root must also recognize sibling worktrees.
    let wt_two = custom_wt.join("repo/feat-5678");
    git(&repo, &["worktree", "add", "-b", "feat/reg2", &wt_two.to_string_lossy(), "HEAD"])?;
    assert!(coop_vcs::has_git_root_marker(&wt_path));
    assert!(registered_checkout(
        &home.0,
        store.sqlite(),
        &wt_path.to_string_lossy(),
        &wt_two.to_string_lossy(),
        "t2"
    ));
    Ok(())
}

#[test]
fn unattached_provider_fails_start_immediately_without_silent_hang() -> TestResult {
    let home = TempDir::new("failstart")?;
    let store = open_store(&home.0)?; // Default: fail_unattached_start == true!
    let proj_root = home.0.join("proj");
    fs::create_dir_all(&proj_root)?;
    store.mutate_project(&json!({
        "type": "project.create", "projectId": "p1", "title": "P1",
        "workspaceRoot": proj_root.to_string_lossy()
    }))?;
    store.dispatch_command(&json!({
        "type": "thread.create", "commandId": "c1", "threadId": "t1",
        "projectId": "p1", "title": "Fail start"
    }))?;
    store.dispatch_command(&json!({
        "type": "message.dispatch", "commandId": "c2", "threadId": "t1",
        "messageId": "m1", "text": "hello", "attachments": [],
        "dispatchMode": { "type": "start_immediately" }
    }))?;
    let proj = store.thread_projection("t1")?;
    assert_eq!(proj["runs"][0]["status"], "failed");
    assert!(
        proj["turnItems"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["type"] == "error" && item["title"] == "Turn failed to start"),
        "expected Turn failed to start error item: {proj}"
    );
    Ok(())
}

#[test]
fn scratch_disabled_in_git_repo_and_uuid_scratch_downgrades_worktree() -> TestResult {
    let git_home = TempDir::scratch("githome")?;
    init_repo(&git_home.0)?;
    let nested_home = git_home.0.join("nested-home");
    fs::create_dir_all(&nested_home)?;
    let git_store = open_store(&nested_home)?;
    assert!(git_store.ensure_scratch_project().is_err());
    let cfg = build_server_config_snapshot(
        "env_1",
        crate::origin_guard::ServerMode::Desktop,
        "127.0.0.1",
        "coop_session",
        &nested_home,
        &nested_home.to_string_lossy(),
        SettingsStore::open(&nested_home).snapshot(),
    );
    assert!(cfg["scratchWorkspaceRoot"].is_null());

    // UUID-migrated scratch project (not "proj_scratch") still allocates folder & downgrades worktree.
    let home = TempDir::scratch("uuid-scratch")?;
    let store = open_store(&home.0)?;
    store.allow_unattached_runs();
    let scratch_root = home.0.join("scratch");
    fs::create_dir_all(&scratch_root)?;
    store.mutate_project(&json!({
        "type": "project.create", "projectId": "proj_migrated_uuid_99",
        "title": "Scratch", "workspaceRoot": scratch_root.to_string_lossy()
    }))?;
    let launch = store.launch_thread(&json!({
        "projectId": "proj_migrated_uuid_99", "threadId": "thr_abcd1234",
        "commandId": "c_uuid", "title": "Quick idea",
        "workspaceStrategy": { "type": "worktree", "baseRef": "HEAD" }
    }))?;
    assert!(launch["projection"]["thread"]["branch"].is_null());
    let wt = launch["projection"]["thread"]["worktreePath"]
        .as_str()
        .ok_or("allocated scratch folder")?;
    assert!(Path::new(wt).is_dir());
    assert!(wt.contains("quick-idea-abcd1234"), "unexpected scratch folder: {wt}");
    Ok(())
}

#[test]
fn attachments_claim_pending_in_dispatch_edit_and_source_plan_ref() -> TestResult {
    let home = TempDir::new("att-claim")?;
    let store = open_store(&home.0)?;
    store.allow_unattached_runs();
    let attachments = Arc::new(AttachmentStore::open(&home.0)?);
    store.attach_attachments(Arc::clone(&attachments));
    let proj_root = home.0.join("proj");
    fs::create_dir_all(&proj_root)?;
    store.mutate_project(&json!({
        "type": "project.create", "projectId": "p1", "title": "P1",
        "workspaceRoot": proj_root.to_string_lossy()
    }))?;
    // Stage a pending-* PNG directly in attachments dir matching the upload layout.
    let pending_id = "pending-11111111-2222-4333-8444-555555555555";
    let png_bytes = b"\x89PNG\r\n\x1a\nfake";
    let att_dir = home.0.join("userdata/attachments");
    fs::create_dir_all(&att_dir)?;
    fs::write(att_dir.join(format!("{pending_id}.png")), png_bytes)?;

    store.dispatch_command(&json!({
        "type": "thread.create", "commandId": "c_att_create", "threadId": "thr_att",
        "projectId": "p1", "title": "Att",
        "initialMessage": {
            "messageId": "m1", "text": "see img",
            "sourcePlanRef": { "threadId": "thr_plan", "planId": "plan-1" },
            "attachments": [{
                "type": "image", "id": pending_id, "name": "shot.png",
                "mimeType": "IMAGE/PNG", "sizeBytes": png_bytes.len()
            }],
            "context": { "records": [{ "kind": "attachment", "attachmentId": pending_id }] }
        }
    }))?;
    let proj = store.thread_projection("thr_att")?;
    let msg = &proj["messages"][0];
    assert_eq!(proj["runs"][0]["sourcePlanRef"]["planId"], "plan-1");
    let claimed_id = msg["attachments"][0]["id"].as_str().ok_or("claimed id")?;
    assert!(claimed_id.starts_with("thr_att-"), "expected claimed id, got {claimed_id}");
    assert_eq!(msg["attachments"][0]["mimeType"], "image/png");
    assert_eq!(msg["context"]["records"][0]["attachmentId"], claimed_id);
    assert!(attachments.locate(claimed_id).is_some());

    // Queue a second message and edit its attachments with another pending-* file.
    store.dispatch_command(&json!({
        "type": "message.dispatch", "commandId": "c_q", "threadId": "thr_att",
        "messageId": "m2", "text": "queued", "attachments": [],
        "dispatchMode": { "type": "queue_after_active" }
    }))?;
    let qrun_id = store.thread_projection("thr_att")?["runs"][1]["id"]
        .as_str()
        .ok_or("queued run")?
        .to_owned();
    let pending2 = "pending-aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    fs::write(att_dir.join(format!("{pending2}.png")), png_bytes)?;
    store.dispatch_command(&json!({
        "type": "queued-run.edit", "commandId": "c_edit", "threadId": "thr_att",
        "runId": qrun_id, "text": "queued edited",
        "attachments": [{
            "type": "image", "id": pending2, "name": "shot2.png",
            "mimeType": "IMAGE/PNG", "sizeBytes": png_bytes.len()
        }]
    }))?;
    let qmsg = &store.thread_projection("thr_att")?["messages"][1];
    let claimed2 = qmsg["attachments"][0]["id"].as_str().ok_or("claimed2")?;
    assert!(claimed2.starts_with("thr_att-"));
    assert_eq!(qmsg["attachments"][0]["mimeType"], "image/png");
    Ok(())
}

#[test]
fn internal_channel_allows_scheduled_task_and_title_policy_maps_placeholder() -> TestResult {
    let home = TempDir::new("int-title")?;
    let store = open_store(&home.0)?;
    store.allow_unattached_runs();
    let proj_root = home.0.join("proj");
    fs::create_dir_all(&proj_root)?;
    store.mutate_project(&json!({
        "type": "project.create", "projectId": "p1", "title": "P1",
        "workspaceRoot": proj_root.to_string_lossy()
    }))?;
    store.dispatch_command(&json!({
        "type": "thread.create", "commandId": "c1", "threadId": "t1",
        "projectId": "p1", "title": "Sched"
    }))?;
    let msg = json!({
        "type": "message.dispatch", "commandId": "c_pub", "threadId": "t1",
        "messageId": "m1", "text": "run task", "attachments": [],
        "scheduledTaskId": "task_42", "dispatchMode": { "type": "start_immediately" }
    });
    assert!(store.dispatch_command(&msg).is_err());
    let mut internal_msg = msg;
    internal_msg["commandId"] = json!("c_int");
    store.dispatch_internal_command(&internal_msg)?;
    assert_eq!(store.thread_projection("t1")?["messages"][0]["scheduledTaskId"], "task_42");

    // Title policy: null allowedDrivers permits all; explicit array restricts.
    let null_policy = json!({"managedPolicy":{"limits":{"providers":{"allowedDrivers":null}}}});
    assert!(driver_allowed_by_policy(&null_policy, "codex"));
    let restricted = json!({"managedPolicy":{"limits":{"providers":{"allowedDrivers":["claudeAgent"]}}}});
    assert!(!driver_allowed_by_policy(&restricted, "codex"));
    assert!(driver_allowed_by_policy(&restricted, "claudeAgent"));
    // Placeholder "gpt-6-luna" maps to real default provider model.
    let providers = vec![json!({
        "instanceId": "codex",
        "models": [
            {"slug": "gpt-5.3-codex", "isDefault": true},
            {"slug": "gpt-5.2-codex", "isDefault": false}
        ]
    })];
    assert_eq!(
        resolve_real_model(&providers, "codex", "gpt-6-luna").as_deref(),
        Some("gpt-5.3-codex")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worktree_coop_code_json_env_reuse_and_async_prepare() -> TestResult {
    let home = TempDir::new("wt-coopjson")?;
    let repo = home.0.join("repo");
    init_repo(&repo)?;
    let cmd = if cfg!(windows) {
        "echo %COOP_CODE_PROJECT_ROOT%^|%COOP_CODE_WORKTREE_PATH%> setup_env.txt"
    } else {
        "printf '%s|%s' \"$COOP_CODE_PROJECT_ROOT\" \"$COOP_CODE_WORKTREE_PATH\" > setup_env.txt"
    };
    fs::write(
        repo.join("coop-code.json"),
        json!({
            "scripts": [{
                "name": "init", "command": cmd,
                "runOnWorktreeCreate": true, "async": false
            }]
        })
        .to_string(),
    )?;
    git(&repo, &["add", "coop-code.json"])?;
    git(&repo, &["commit", "-m", "add coop-code.json"])?;

    let store = open_store(&home.0)?;
    store.allow_unattached_runs();
    store.mutate_project(&json!({
        "type": "project.create", "projectId": "p_wt", "title": "WT",
        "workspaceRoot": repo.to_string_lossy()
    }))?;
    // 1) reuseExistingThread: true binds worktree onto empty thread and executes coop-code.json script.
    store.dispatch_command(&json!({
        "type": "thread.create", "commandId": "c_empty", "threadId": "thr_reuse",
        "projectId": "p_wt", "title": "Empty"
    }))?;
    let reused = store.launch_thread(&json!({
        "projectId": "p_wt", "threadId": "thr_reuse", "reuseExistingThread": true,
        "commandId": "c_reuse", "title": "Reused WT",
        "workspaceStrategy": { "type": "worktree", "baseRef": "HEAD", "branch": "feat/reuse-env" }
    }))?;
    let wt_path = reused["projection"]["thread"]["worktreePath"]
        .as_str()
        .ok_or("reused worktreePath")?;
    let env_out = fs::read_to_string(Path::new(wt_path).join("setup_env.txt"))?;
    assert!(env_out.contains('|'), "missing separator: {env_out}");
    let parts: Vec<&str> = env_out.trim().splitn(2, '|').collect();
    assert!(crate::workspace_roots::same_path(Path::new(parts[0]), &repo), "COOP_CODE_PROJECT_ROOT mismatch: {env_out}");
    assert!(crate::workspace_roots::same_path(Path::new(parts[1]), Path::new(wt_path)), "COOP_CODE_WORKTREE_PATH mismatch: {env_out}");

    // 2) launch_thread_async commits preparing run + "Preparing workspace" and releases asynchronously.
    let mut rx = store.subscribe_thread("thr_async");
    let launched = store.launch_thread_async(&json!({
        "projectId": "p_wt", "threadId": "thr_async", "commandId": "c_async",
        "title": "Async WT",
        "workspaceStrategy": { "type": "worktree", "baseRef": "HEAD", "branch": "feat/async-prep" },
        "initialMessage": { "messageId": "m_async", "text": "go", "attachments": [] }
    }))?;
    assert_eq!(launched["projection"]["runs"][0]["status"], "preparing");
    let mut released = false;
    while !released {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv()).await??;
        if ev.event.event_type == "run.updated" && ev.event.payload["status"] == "starting" {
            released = true;
        }
    }
    let final_proj = store.thread_projection("thr_async")?;
    let async_wt = final_proj["thread"]["worktreePath"].as_str().ok_or("async wt")?;
    assert!(Path::new(async_wt).join("setup_env.txt").is_file());
    Ok(())
}

#[test]
fn mcp_peer_link_plk_token_and_delegation_briefing_pack() -> TestResult {
    use coop_mcp::oauth::{
        AuthorizeParams, MCP_PEER_LINK_SOFTWARE_ID, McpAccess, McpClientRegistration,
        McpOAuthEngine, McpOAuthUrls, McpTokenRequest, compute_pkce_challenge,
    };
    let engine = Arc::new(McpOAuthEngine::generate_random(true));
    let urls = McpOAuthUrls::from_origin("http://127.0.0.1:4100");
    let client = engine.register(&McpClientRegistration {
        client_name: Some("Peer Node".into()),
        redirect_uris: vec!["http://127.0.0.1:4100/callback".into()],
        software_id: Some(MCP_PEER_LINK_SOFTWARE_ID.into()),
    })?;
    let verifier = "verifier-abcdefghijklmnopqrstuvwxyz-0123456789";
    let challenge = compute_pkce_challenge(verifier);
    let auth = engine.validate_authorization(
        &urls,
        AuthorizeParams {
            response_type: "code",
            client_id: &client.client_id,
            redirect_uri: "http://127.0.0.1:4100/callback",
            code_challenge: &challenge,
            code_challenge_method: "S256",
            state: Some("s1".into()),
            resource: Some(&urls.resource),
        },
    )?;
    let code = engine.approve_access(&auth, McpAccess::Auto);
    let token = engine.exchange_code(
        &urls,
        &McpTokenRequest {
            grant_type: "authorization_code".into(),
            code: Some(code),
            redirect_uri: Some("http://127.0.0.1:4100/callback".into()),
            client_id: Some(client.client_id),
            code_verifier: Some(verifier.into()),
            resource: Some(urls.resource.clone()),
        },
    )?;
    let scope = crate::mcp_tools::authenticate_oauth_for_test(
        "env_local",
        Arc::clone(&engine),
        &token.access_token,
        &urls.resource,
    )
    .ok_or("peer-link token must authenticate")?;
    let client_scope = scope.client.ok_or("client scope")?;
    assert!(client_scope.linked);
    assert!(client_scope.link_expires_at.as_deref().is_some_and(|s| s.ends_with('Z')));

    // Briefing pack enforces workspace containment & resolves agentPresets budgets.
    let home = TempDir::new("briefing")?;
    let ws = home.0.join("ws");
    fs::create_dir_all(ws.join("src"))?;
    fs::write(ws.join("src/lib.rs"), "pub fn compute_answer() -> i32 { 42 }\n")?;
    assert!(
        crate::mcp_tools::tk_orchestrator::delegation::briefing::build_briefing_pack(
            &ws,
            &[String::from("../escape.rs")],
            &[String::from("src")],
        )
        .is_err()
    );
    let pack = crate::mcp_tools::tk_orchestrator::delegation::briefing::build_briefing_pack(
        &ws,
        &[String::from("src/lib.rs")],
        &[String::from("src")],
    )?
    .ok_or("missing briefing pack")?;
    assert!(pack.contains("pub fn compute_answer()"), "{pack}");
    let settings = SettingsStore::open(&home.0);
    settings.apply_patch(&json!({
        "agentPresets": [{
            "id": "preset_fast", "name": "Fast",
            "instructions": "Stay concise.",
            "budget": { "maxToolCalls": 12, "maxContextTokens": 4096 }
        }]
    }))?;
    let preset = crate::agent_presets::resolve_preset(&settings.snapshot(), "preset_fast")?;
    assert_eq!(preset.instructions.as_deref(), Some("Stay concise."));
    assert_eq!(preset.budget.as_ref().and_then(|b| b["maxToolCalls"].as_u64()), Some(12));
    Ok(())
}
