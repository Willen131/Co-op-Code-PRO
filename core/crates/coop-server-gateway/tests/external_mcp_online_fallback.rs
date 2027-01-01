//! Isolated integration tests for external MCP online provider fallback, priority order, and explicit validation
//! System tempdir only, zero host login reads, zero sleep/polling

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::http::StatusCode;
use coop_server_gateway::external_mcp::router::ExternalMcpRouter;
use coop_server_gateway::external_mcp::{ExternalMcpConfig, ExternalMcpContext};
use coop_server_gateway::random_hex;
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_runtime::provider_execution::programs::{Program, Programs};
use coop_sqlite::SqliteKernel;
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[path = "external_mcp/fixture.rs"]
mod fixture;
#[path = "external_mcp/presets.rs"]
mod presets;
use fixture::{TempDir, TestResult, build_gateway_state};

struct TestEnv {
    addr: SocketAddr,
    token: String,
    shell: Arc<ShellStore>,
    stop: Option<oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl TestEnv {
    async fn shutdown(mut self) -> TestResult {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
        self.shell.shutdown_provider().await;
        let _ = self.shell.sqlite().shutdown();
        Ok(())
    }
}

fn write_json(path: &Path, value: &Value) -> TestResult {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(value)?)?;
    Ok(())
}

/// Managed Codex without an installed binary/profile in `home` stays offline regardless of host `~/.codex`.
fn offline_codex_cfg() -> Value {
    json!({"driver": "codex", "enabled": true, "config": {"setupMode": "managed"}})
}

// Routing checks local availability independently of the cached model list.
// These admission tests never run the selected binary.
fn online_antigravity(home: &Path, id: &str) -> TestResult<Value> {
    let profile = home.join("profiles").join(id);
    write_json(&profile.join("antigravity-acp/state.json"), &json!({}))?;
    Ok(json!({
        "driver":"antigravity", "enabled":true,
        "config":{"binaryPath":std::env::current_exe()?, "homePath":profile}
    }))
}

/// Pointing `homePath` at a nonexistent tempdir isolates Claude auth probing from host `~/.claude`.
fn offline_claude_cfg(home: &Path, enabled: bool) -> Value {
    json!({
        "driver": "claudeAgent",
        "enabled": enabled,
        "config": {"homePath": home.join("offline-claude-home").display().to_string()}
    })
}

async fn spawn_env(home: &Path, allowed_root: &Path) -> TestResult<TestEnv> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let state_dir = home.join("userdata");
    std::fs::create_dir_all(&state_dir)?;
    let sqlite = Arc::new(SqliteKernel::open(&state_dir.join("statev2.sqlite"))?);
    let env_id = format!("env_fb_{}", random_hex(6));
    let token = format!("fb-tok-{}", random_hex(24));
    let state = build_gateway_state(Arc::clone(&sqlite), home, &env_id, addr.port())?;
    let shell = Arc::new(ShellStore::new(Arc::clone(&sqlite), home.to_path_buf()));
    let ctx = Arc::new(ExternalMcpContext {
        env_id,
        state,
        shell: Arc::clone(&shell),
        access: Default::default(),
        telemetry: Default::default(),
        diet: Default::default(),
        config: Arc::new(ExternalMcpConfig {
            enabled: true,
            port: addr.port(),
            static_bearer_token: Some(token.clone()),
            allowed_roots: vec![allowed_root.to_path_buf()],
            default_runtime_mode: String::from("approval-required"),
        }),
    });
    let router = ExternalMcpRouter::build(ctx);
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stop_rx.await;
        })
        .await;
    });
    Ok(TestEnv {
        addr,
        token,
        shell,
        stop: Some(stop_tx),
        handle: Some(handle),
    })
}

fn http_client() -> TestResult<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()?)
}

async fn call_tool(
    client: &Client,
    env: &TestEnv,
    id: u64,
    name: &str,
    arguments: Value,
) -> TestResult<Value> {
    let resp = client
        .post(format!("http://{}/mcp", env.addr))
        .bearer_auth(&env.token)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK, "tool `{name}` HTTP status");
    Ok(resp.json().await?)
}

fn structured_content<'a>(body: &'a Value, label: &str) -> TestResult<&'a Value> {
    assert!(body.get("error").is_none(), "{label}: RPC error {body}");
    assert_ne!(body["result"]["isError"], json!(true), "{label}: tool error {body}");
    body.pointer("/result/structuredContent")
        .filter(|v| v.is_object())
        .ok_or_else(|| format!("{label}: missing structuredContent in {body}").into())
}

fn create_project(env: &TestEnv, project_id: &str, root: &Path, default_model: Value) -> TestResult {
    let mut payload = json!({
        "type": "project.create",
        "commandId": format!("cmd_{}", random_hex(8)),
        "projectId": project_id,
        "title": project_id,
        "workspaceRoot": root.display().to_string(),
    });
    if !default_model.is_null() {
        payload["defaultModelSelection"] = default_model;
    }
    let _ = env.shell.mutate_project(&payload)?;
    Ok(())
}

#[tokio::test]
async fn codex_offline_falls_back_to_online_claude_and_antigravity() -> TestResult {
    // Subcase A: Codex offline, Claude online -> selects Claude default model.
    let dir_a = TempDir::new("fallback-claude")?;
    let root_a = dir_a.0.join("repo");
    std::fs::create_dir_all(&root_a)?;
    write_json(
        &dir_a.0.join("userdata/settings.json"),
        &json!({
            "providerInstances": {
                "codex": offline_codex_cfg(),
                "claudeAgent": {
                    "driver": "claudeAgent",
                    "enabled": true,
                    "config": {"homePath": dir_a.0.join("claude-isolated").display().to_string()}
                }
            }
        }),
    )?;
    write_json(
        &dir_a.0.join("caches/claudeAgent.json"),
        &json!({
            "installed": true,
            "auth": {"status": "authenticated"},
            "models": [
                {"slug": "claude-opus-4-6", "name": "Claude Opus 4.6", "isCustom": false},
                {"slug": "claude-sonnet-4-6", "name": "Claude Sonnet 4.6", "isDefault": true, "isCustom": false}
            ]
        }),
    )?;
    let env_a = spawn_env(&dir_a.0, &root_a).await?;
    create_project(&env_a, "proj_claude", &root_a, Value::Null)?;
    let client = http_client()?;

    let caps_a = call_tool(&client, &env_a, 1, "coop_list_capabilities", json!({"projectId": "proj_claude"})).await?;
    let cap_providers = structured_content(&caps_a, "caps claude")?["providers"]
        .as_array()
        .ok_or("missing providers")?;
    assert!(cap_providers.iter().any(|p| p["providerInstanceId"] == "claudeAgent"));
    assert!(!cap_providers.iter().any(|p| p["providerInstanceId"] == "codex"));

    let disp_a = call_tool(
        &client, &env_a, 2, "coop_dispatch_task",
        json!({"projectId": "proj_claude", "title": "Claude fallback", "prompt": "Check"}),
    ).await?;
    let tid_a = structured_content(&disp_a, "dispatch claude")?["threadId"].as_str().ok_or("threadId")?;
    let proj_a = env_a.shell.thread_projection(tid_a)?;
    assert_eq!(proj_a["thread"]["modelSelection"]["instanceId"], "claudeAgent");
    assert_eq!(proj_a["thread"]["modelSelection"]["model"], "claude-sonnet-4-6");
    env_a.shutdown().await?;

    // Subcase B: Codex and Claude offline, Antigravity online -> skips hidden/legacy models.
    let dir_b = TempDir::new("fallback-ag")?;
    let root_b = dir_b.0.join("repo");
    std::fs::create_dir_all(&root_b)?;
    write_json(
        &dir_b.0.join("userdata/settings.json"),
        &json!({
            "providerInstances": {
                "codex": offline_codex_cfg(),
                "claudeAgent": offline_claude_cfg(&dir_b.0, true),
                "antigravity": online_antigravity(&dir_b.0, "antigravity")?
            },
            "providerModelPreferences": {
                "antigravity": {"hiddenModels": ["gemini-hidden"]}
            }
        }),
    )?;
    write_json(
        &dir_b.0.join("caches/antigravity.json"),
        &json!({
            "installed": true,
            "auth": {"status": "authenticated"},
            "models": [
                {"slug": "gemini-hidden", "isDefault": true, "isCustom": false},
                {"slug": "gemini-legacy", "isLegacy": true, "isCustom": false},
                {"slug": "gemini-4-neon", "isCustom": false}
            ]
        }),
    )?;
    let env_b = spawn_env(&dir_b.0, &root_b).await?;
    create_project(&env_b, "proj_ag", &root_b, Value::Null)?;
    let disp_b = call_tool(
        &client, &env_b, 3, "coop_dispatch_task",
        json!({"projectId": "proj_ag", "title": "Antigravity fallback", "prompt": "Check"}),
    ).await?;
    let tid_b = structured_content(&disp_b, "dispatch ag")?["threadId"].as_str().ok_or("threadId")?;
    let proj_b = env_b.shell.thread_projection(tid_b)?;
    assert_eq!(proj_b["thread"]["modelSelection"]["instanceId"], "antigravity");
    assert_eq!(proj_b["thread"]["modelSelection"]["model"], "gemini-4-neon");
    env_b.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn no_online_provider_returns_clear_error_and_explicit_keeps_validation() -> TestResult {
    let dir = TempDir::new("no-online")?;
    let root = dir.0.join("repo");
    std::fs::create_dir_all(&root)?;
    write_json(
        &dir.0.join("userdata/settings.json"),
        &json!({
            "providerInstances": {
                "codex": offline_codex_cfg(),
                "claudeAgent": offline_claude_cfg(&dir.0, true),
                "antigravity": {"driver": "antigravity", "enabled": true}
            }
        }),
    )?;
    write_json(
        &dir.0.join("caches/antigravity.json"),
        &json!({
            "installed": true,
            "auth": {"status": "unauthenticated"},
            "models": [{
                "slug": "gemini-4-neon",
                "isCustom": false,
                "capabilities": {"optionDescriptors": [
                    {"id": "thought_level", "type": "select", "options": [{"id": "high"}]}
                ]}
            }]
        }),
    )?;
    let env = spawn_env(&dir.0, &root).await?;
    create_project(&env, "proj_none", &root, Value::Null)?;
    let client = http_client()?;

    let implicit = call_tool(
        &client, &env, 1, "coop_dispatch_task",
        json!({"projectId": "proj_none", "title": "Should fail", "prompt": "No online provider"}),
    ).await?;
    let rejected = implicit.get("error").is_some() || implicit["result"]["isError"] == json!(true);
    assert!(rejected, "expected clear error when no provider is online: {implicit}");
    let err_dump = implicit.to_string().to_lowercase();
    assert!(err_dump.contains("no online"), "expected clear online-provider error, got {implicit}");

    let explicit_ok = call_tool(
        &client, &env, 2, "coop_dispatch_task",
        json!({
            "projectId": "proj_none",
            "title": "Explicit valid",
            "prompt": "Explicit still works",
            "modelSelection": {
                "instanceId": "antigravity",
                "model": "gemini-4-neon",
                "options": {"thought_level": "high"}
            }
        }),
    ).await?;
    let tid = structured_content(&explicit_ok, "explicit valid")?["threadId"].as_str().ok_or("threadId")?;
    let proj = env.shell.thread_projection(tid)?;
    assert_eq!(proj["thread"]["modelSelection"]["instanceId"], "antigravity");
    assert_eq!(proj["thread"]["modelSelection"]["model"], "gemini-4-neon");
    assert_eq!(
        proj["thread"]["modelSelection"]["options"],
        json!([{"id": "thought_level", "value": "high"}])
    );

    let explicit_bad = call_tool(
        &client, &env, 3, "coop_dispatch_task",
        json!({
            "projectId": "proj_none",
            "title": "Explicit bad opt",
            "prompt": "Reject invalid explicit option",
            "modelSelection": {
                "instanceId": "antigravity",
                "model": "gemini-4-neon",
                "options": {"thought_level": "invalid-level"}
            }
        }),
    ).await?;
    let bad_rejected =
        explicit_bad.get("error").is_some() || explicit_bad["result"]["isError"] == json!(true);
    assert!(bad_rejected, "expected explicit invalid option rejection: {explicit_bad}");
    env.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn priority_order_respects_project_override_custom_instance_and_hidden_models() -> TestResult {
    let dir = TempDir::new("priority")?;
    let ws = dir.0.join("workspaces");
    let (root_a, root_b, root_c) = (ws.join("a"), ws.join("b"), ws.join("c"));
    for root in [&root_a, &root_b, &root_c] {
        std::fs::create_dir_all(root)?;
    }
    write_json(
        &dir.0.join("userdata/settings.json"),
        &json!({
            "defaultModelSelection": {
                "instanceId": "claude-work",
                "model": "claude-opus-4-6",
                "options": [
                    {"id": "effort", "value": "high"},
                    {"id": "unknown_opt", "value": "strip-me"}
                ]
            },
            "providerInstances": {
                "codex": offline_codex_cfg(),
                "claudeAgent": offline_claude_cfg(&dir.0, false),
                "claude-work": {
                    "driver": "claudeAgent",
                    "enabled": true,
                    "config": {"homePath": dir.0.join("claude-work-home").display().to_string()}
                },
                "antigravity": online_antigravity(&dir.0, "antigravity")?
            },
            "providerModelPreferences": {
                "antigravity": {"hiddenModels": ["gemini-hidden"]}
            },
            "projectSettingsOverrides": {
                "proj_b": {
                    "defaultModelSelection": {"instanceId": "antigravity", "model": "gemini-hidden"}
                },
                "proj_c": {
                    "providerInstances": {"claude-work": {"enabled": false}}
                }
            }
        }),
    )?;
    write_json(
        &dir.0.join("caches/claude-work.json"),
        &json!({
            "installed": true,
            "auth": {"status": "authenticated"},
            "models": [{
                "slug": "claude-opus-4-6",
                "isDefault": true,
                "isCustom": false,
                "capabilities": {"optionDescriptors": [
                    {"id": "effort", "type": "select", "options": [{"id": "low"}, {"id": "high"}]}
                ]}
            }]
        }),
    )?;
    write_json(
        &dir.0.join("caches/antigravity.json"),
        &json!({
            "installed": true,
            "auth": {"status": "authenticated"},
            "models": [
                {"slug": "gemini-hidden", "isCustom": false},
                {"slug": "gemini-4-neon", "isDefault": true, "isCustom": false},
                {"slug": "gemini-3-flash", "isCustom": false}
            ]
        }),
    )?;
    let env = spawn_env(&dir.0, &ws).await?;
    create_project(
        &env, "proj_a", &root_a,
        json!({"instanceId": "antigravity", "model": "gemini-3-flash"}),
    )?;
    create_project(&env, "proj_b", &root_b, Value::Null)?;
    create_project(
        &env, "proj_c", &root_c,
        json!({"instanceId": "codex", "model": "gpt-5.4"}),
    )?;
    let client = http_client()?;

    // 1. Project default wins when online and visible.
    let ra = call_tool(&client, &env, 1, "coop_dispatch_task",
        json!({"projectId": "proj_a", "title": "Project default", "prompt": "Check A"})).await?;
    let ta = structured_content(&ra, "proj_a")?["threadId"].as_str().ok_or("ta")?;
    let pa = env.shell.thread_projection(ta)?;
    assert_eq!(pa["thread"]["modelSelection"]["instanceId"], "antigravity");
    assert_eq!(pa["thread"]["modelSelection"]["model"], "gemini-3-flash");

    // 2. Hidden project default falls through to global default custom instance + sanitized options.
    let rb = call_tool(&client, &env, 2, "coop_dispatch_task",
        json!({"projectId": "proj_b", "title": "Global fallback", "prompt": "Check B"})).await?;
    let tb = structured_content(&rb, "proj_b")?["threadId"].as_str().ok_or("tb")?;
    let pb = env.shell.thread_projection(tb)?;
    assert_eq!(pb["thread"]["modelSelection"]["instanceId"], "claude-work");
    assert_eq!(pb["thread"]["modelSelection"]["model"], "claude-opus-4-6");
    assert_eq!(pb["thread"]["modelSelection"]["options"], json!([{"id": "effort", "value": "high"}]));

    // 3. Offline project default + project-disabled global default -> first online enabled instance.
    let rc = call_tool(&client, &env, 3, "coop_dispatch_task",
        json!({"projectId": "proj_c", "title": "First online", "prompt": "Check C"})).await?;
    let tc = structured_content(&rc, "proj_c")?["threadId"].as_str().ok_or("tc")?;
    let pc = env.shell.thread_projection(tc)?;
    assert_eq!(pc["thread"]["modelSelection"]["instanceId"], "antigravity");
    assert_eq!(pc["thread"]["modelSelection"]["model"], "gemini-4-neon");
    env.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn delegation_check_skips_online_instance_without_active_worker() -> TestResult {
    let dir = TempDir::new("delegation-skip")?;
    let root = dir.0.join("repo");
    std::fs::create_dir_all(&root)?;
    write_json(
        &dir.0.join("userdata/settings.json"),
        &json!({
            "defaultModelSelection": {"instanceId": "antigravity", "model": "gemini-4-neon"},
            "providerInstances": {
                "codex": offline_codex_cfg(),
                "claudeAgent": offline_claude_cfg(&dir.0, false),
                "antigravity": {"driver": "antigravity", "enabled": true},
                "claude-work": {
                    "driver": "claudeAgent",
                    "enabled": true,
                    "config": {"homePath": dir.0.join("claude-work-home").display().to_string()}
                }
            }
        }),
    )?;
    write_json(
        &dir.0.join("caches/antigravity.json"),
        &json!({
            "installed": true,
            "auth": {"status": "authenticated"},
            "models": [{"slug": "gemini-4-neon", "isDefault": true, "isCustom": false}]
        }),
    )?;
    write_json(
        &dir.0.join("caches/claude-work.json"),
        &json!({
            "installed": true,
            "auth": {"status": "authenticated"},
            "models": [{"slug": "claude-sonnet-4-6", "isDefault": true, "isCustom": false}]
        }),
    )?;
    let env = spawn_env(&dir.0, &root).await?;
    let mut programs = Programs::new();
    programs.insert(
        String::from("claude-work"),
        Program {
            driver: "claudeAgent",
            path: dir.0.join("missing-stub-binary"),
            args: Vec::new(),
            auth_method: None,
            environment: Vec::new(),
        },
    );
    env.shell.start_configured(None, None, None, None, programs)?;
    create_project(&env, "proj_del", &root, Value::Null)?;
    let client = http_client()?;

    let resp = call_tool(
        &client, &env, 1, "coop_dispatch_task",
        json!({"projectId": "proj_del", "title": "Delegation fallback", "prompt": "Skip non-delegatable"}),
    ).await?;
    let tid = structured_content(&resp, "delegation fallback")?["threadId"].as_str().ok_or("tid")?;
    let proj = env.shell.thread_projection(tid)?;
    assert_eq!(proj["thread"]["modelSelection"]["instanceId"], "claude-work");
    assert_eq!(proj["thread"]["modelSelection"]["model"], "claude-sonnet-4-6");
    env.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn model_ids_are_resolved_before_external_dispatch_and_default_checks() -> TestResult {
    let dir = TempDir::new("external-ag-ids")?;
    let root = dir.0.join("repo");
    std::fs::create_dir_all(&root)?;
    write_json(
        &dir.0.join("userdata/settings.json"),
        &json!({
            "providerInstances": {
                "codex":offline_codex_cfg(), "claudeAgent":offline_claude_cfg(&dir.0,false),
                "work":online_antigravity(&dir.0,"work")?
            },
            "providerModelPreferences":{"work":{"hiddenModels":["gemini-hidden"]}},
            "defaultModelSelection":{"instanceId":"work","model":"Gemini 4.Neon"}
        }),
    )?;
    write_json(
        &dir.0.join("caches/work.json"),
        &json!({
            "installed":true,"auth":{"status":"authenticated"},
            "models":[
                {"slug":"gemini-first","isDefault":true,"isCustom":false},
                {"slug":"gemini-4-neon","isCustom":false},
                {"slug":"gemini-hidden","isCustom":false}
            ]
        }),
    )?;
    let env = spawn_env(&dir.0, &root).await?;
    let client = http_client()?;
    create_project(&env, "model-check", &root, Value::Null)?;
    let task = json!({"projectId":"model-check","title":"Check","prompt":"Review"});
    for (n, model) in [None, Some("GEMINI_4.Neon")].into_iter().enumerate() {
        let mut input = task.clone();
        if let Some(model) = model {
            input["modelSelection"] = json!({"instanceId":"work","model":model});
        }
        let output = call_tool(&client, &env, n as u64 + 1, "coop_dispatch_task", input).await?;
        let id = structured_content(&output, "dispatch")?["threadId"]
            .as_str()
            .ok_or("missing thread")?;
        let projection = env.shell.thread_projection(id)?;
        assert_eq!(
            projection["thread"]["modelSelection"]["model"],
            "gemini-4-neon"
        );
    }
    for (n, model) in ["Gemini Hidden", "gemini-4-neo"].into_iter().enumerate() {
        let mut input = task.clone();
        input["modelSelection"] = json!({"instanceId":"work","model":model});
        let output = call_tool(&client, &env, n as u64 + 3, "coop_dispatch_task", input).await?;
        assert!(output.get("error").is_some() || output["result"]["isError"] == true);
        let text = output.to_string();
        assert!(text.contains("coop_list_capabilities"), "{text}");
        assert!(!text.contains("gemini-hidden"));
    }
    env.shutdown().await?;
    Ok(())
}
