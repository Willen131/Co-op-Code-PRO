//! Integration test for external MCP dispatch, live shell/thread streams, early watch wake-up, queued follow-up, and stop
//! Isolated tempdir, random loopback port, zero sleep/polling, zero panic macros

use coop_server_gateway::random_hex;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use coop_server_gateway::external_mcp::router::ExternalMcpRouter;
use coop_server_gateway::external_mcp::{ExternalMcpConfig, ExternalMcpContext};
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_runtime::event_sink::SequencedEvent;
use coop_server_runtime::provider_execution::OutputDietStore;
use coop_sqlite::SqliteKernel;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, broadcast};

#[path = "external_mcp/fixture.rs"]
mod fixture;
use fixture::{TempDir, TestResult, build_gateway_state};
#[derive(Default)]
struct WatchGate {
    armed: AtomicBool,
    entered: Notify,
}

async fn watch_entry_middleware(
    State(gate): State<Arc<WatchGate>>,
    req: Request,
    next: Next,
) -> Response {
    if gate.armed.swap(false, Ordering::AcqRel) {
        gate.entered.notify_one();
    }
    next.run(req).await
}

async fn mcp_call_tool(
    client: &Client,
    url: &str,
    bearer: &str,
    id: u64,
    tool: &str,
    arguments: Value,
) -> TestResult<Value> {
    let response = client
        .post(url)
        .bearer_auth(bearer)
        .header("accept", "application/json")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
            }
        }))
        .send()
        .await?;
    let status = response.status();
    let body: Value = response.json().await?;
    if !status.is_success() {
        return Err(format!("tool `{tool}` returned HTTP {status}: {body}").into());
    }
    if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(format!("tool `{tool}` missing jsonrpc 2.0 envelope: {body}").into());
    }
    if body.get("id") != Some(&json!(id)) {
        return Err(format!("tool `{tool}` mismatched jsonrpc id: {body}").into());
    }
    if let Some(err) = body.get("error") {
        return Err(format!("tool `{tool}` returned jsonrpc error: {err}").into());
    }
    let result = body
        .get("result")
        .ok_or_else(|| format!("tool `{tool}` missing result object: {body}"))?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(format!("tool `{tool}` returned MCP tool error: {result}").into());
    }
    if !result
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        return Err(format!("tool `{tool}` missing non-empty result.content: {result}").into());
    }
    if !result
        .get("structuredContent")
        .is_some_and(Value::is_object)
    {
        return Err(format!("tool `{tool}` missing result.structuredContent: {result}").into());
    }
    Ok(body)
}

async fn recv_shell_thread_event(
    rx: &mut broadcast::Receiver<Value>,
    thread_id: &str,
    min_seq: u64,
) -> TestResult<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let item = tokio::time::timeout_at(deadline, rx.recv()).await??;
        let matches_thread = item.get("kind").and_then(Value::as_str) == Some("thread.updated")
            && item
                .get("thread")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                == Some(thread_id)
            && item
                .get("sequence")
                .and_then(Value::as_u64)
                .is_some_and(|s| s > min_seq);
        if matches_thread {
            return Ok(item);
        }
    }
}

fn verify_sequenced_event_contract(
    ev: &SequencedEvent,
    thread_id: &str,
    min_seq: u64,
) -> TestResult<Value> {
    let min_i64 = i64::try_from(min_seq)?;
    assert_eq!(ev.aggregate_kind, "thread");
    assert_eq!(ev.stream_id, thread_id);
    assert!(ev.sequence.as_i64() > min_i64);
    assert!(ev.stream_version > 0);
    assert!(ev.event.is_known_type());
    assert_eq!(ev.event.base.thread_id, thread_id);
    assert!(!ev.event.base.id.is_empty());
    assert!(!ev.event.base.occurred_at.is_empty());
    let serialized = serde_json::to_value(ev)?;
    assert_eq!(serialized["aggregateKind"], "thread");
    assert_eq!(serialized["streamId"], thread_id);
    assert_eq!(serialized["sequence"], json!(ev.sequence.as_i64()));
    assert_eq!(serialized["streamVersion"], json!(ev.stream_version));
    assert_eq!(serialized["event"]["type"], ev.event.event_type);
    assert_eq!(serialized["event"]["threadId"], thread_id);
    assert!(
        serialized["event"]["id"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        serialized["event"]["occurredAt"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(serialized["event"]["payload"].is_object());
    Ok(serialized)
}

async fn recv_thread_events_matching<F>(
    rx: &mut broadcast::Receiver<Arc<SequencedEvent>>,
    thread_id: &str,
    min_seq: u64,
    mut done: F,
) -> TestResult<Vec<Arc<SequencedEvent>>>
where
    F: FnMut(&[Arc<SequencedEvent>]) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut collected = Vec::new();
    while !done(&collected) {
        let ev = tokio::time::timeout_at(deadline, rx.recv()).await??;
        let _ = verify_sequenced_event_contract(&ev, thread_id, min_seq)?;
        collected.push(ev);
    }
    Ok(collected)
}

#[tokio::test]
async fn external_mcp_dispatch_watch_followup_and_stop_stream_contracts() -> TestResult {
    let dir = TempDir::new("dispatch-stream")?;
    let project_root = dir.0.join("workspace-alpha");
    std::fs::create_dir_all(&project_root)?;

    let state_dir = dir.0.join("userdata");
    std::fs::create_dir_all(&state_dir)?;
    let sqlite = Arc::new(SqliteKernel::open(&state_dir.join("statev2.sqlite"))?);
    let shell = Arc::new(ShellStore::new(Arc::clone(&sqlite), dir.0.clone()));
    let env_id = String::from("env-ext-mcp-01");
    let bearer = format!("ext-mcp-static-{}", random_hex(24));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let state = build_gateway_state(Arc::clone(&sqlite), &dir.0, &env_id, addr.port())?;
    let config = Arc::new(ExternalMcpConfig {
        enabled: true,
        port: addr.port(),
        static_bearer_token: Some(bearer.clone()),
        allowed_roots: vec![project_root.clone()],
        default_runtime_mode: String::from("approval-required"),
    });
    let ctx = Arc::new(ExternalMcpContext {
        env_id,
        state: Arc::clone(&state),
        shell: Arc::clone(&shell),
        access: Default::default(),
        telemetry: Default::default(),
        diet: OutputDietStore::default(),
        config,
    });

    let gate = Arc::new(WatchGate::default());
    let router = ExternalMcpRouter::build(Arc::clone(&ctx)).layer(middleware::from_fn_with_state(
        Arc::clone(&gate),
        watch_entry_middleware,
    ));
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let project_id = String::from("proj_ext_mcp_alpha");
    let _ = shell.mutate_project(&json!({
        "type": "project.create",
        "commandId": format!("cmd_proj_{}", random_hex(8)),
        "projectId": project_id,
        "title": "Alpha Workspace",
        "workspaceRoot": project_root.display().to_string(),
    }))?;

    let seq_before_dispatch = shell.current_sequence();
    let mut shell_rx = shell.subscribe();
    let client = Client::builder().no_proxy().build()?;
    let mcp_url = format!("http://{addr}/mcp");

    let dispatch_started = Instant::now();
    let dispatch_resp = mcp_call_tool(
        &client,
        &mcp_url,
        &bearer,
        1,
        "coop_dispatch_task",
        json!({
            "projectId": project_id,
            "title": "Audit streaming dispatch",
            "prompt": "Verify external MCP dispatch, stream events, watch wake-up, and stop.",
            "modelSelection": {
                "instanceId": "codex",
                "model": "gpt-5.4",
                "options": { "reasoningEffort": "medium" }
            },
            "isolation": "root",
            "runtimeMode": "full-access"
        }),
    )
    .await?;
    let dispatch_elapsed = dispatch_started.elapsed();
    assert!(
        dispatch_elapsed < Duration::from_secs(1),
        "coop_dispatch_task exceeded 1s latency budget: {dispatch_elapsed:?}"
    );

    assert_eq!(
        dispatch_resp["result"]["structuredContent"]["runtimeMode"],
        "approval-required"
    );
    let thread_id = dispatch_resp["result"]["structuredContent"]["threadId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("missing result.structuredContent.threadId")?
        .to_owned();

    let dispatch_shell_ev =
        recv_shell_thread_event(&mut shell_rx, &thread_id, seq_before_dispatch).await?;
    assert_eq!(dispatch_shell_ev["kind"], "thread.updated");
    assert_eq!(dispatch_shell_ev["location"], "active");
    let shell_thread = dispatch_shell_ev
        .get("thread")
        .and_then(Value::as_object)
        .ok_or("shell thread.updated missing thread payload")?;
    assert_eq!(
        shell_thread.get("id").and_then(Value::as_str),
        Some(thread_id.as_str())
    );
    assert_eq!(
        shell_thread.get("projectId").and_then(Value::as_str),
        Some(project_id.as_str())
    );
    let title = shell_thread
        .get("title")
        .and_then(Value::as_str)
        .ok_or("shell thread missing title")?;
    assert!(
        title.starts_with("[Gemini]"),
        "thread title must start with [Gemini], got `{title}`"
    );
    assert!(
        title.contains("Audit streaming dispatch"),
        "thread title lost requested subject: `{title}`"
    );
    assert_eq!(
        shell_thread.get("runtimeMode").and_then(Value::as_str),
        Some("approval-required")
    );
    assert_eq!(
        shell_thread
            .get("modelSelection")
            .and_then(|m| m.get("instanceId"))
            .and_then(Value::as_str),
        Some("codex")
    );
    assert_eq!(
        shell_thread
            .get("modelSelection")
            .and_then(|m| m.get("model"))
            .and_then(Value::as_str),
        Some("gpt-5.4")
    );

    // Without a live provider, the shell terminates the first run. Submit a second
    // turn to the real event sink without a worker so it stays active until stop.
    let first_run_id = "run:watch-turn";

    let commit = shell
        .event_sink()
        .decide_and_commit(coop_orchestrator::CommandEnvelope {
            command_id: "watch-turn".to_owned(),
            thread_id: thread_id.clone(),
            command: coop_contracts::OrchestrationCommand {
                command_type: "message.dispatch".into(),
                fields: serde_json::from_value(json!({
                    "text":"Wait for follow-up", "attachments":[], "messageId":"msg:watch-turn",
                    "dispatchMode":{"type":"start_immediately"}
                }))?,
            },
            occurred_at: coop_server_gateway::format_unix_secs_rfc3339(
                coop_server_gateway::unix_now_secs(),
            ),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })?;
    let after_sequence = u64::try_from(commit.result_sequence.as_i64())?;
    let active = shell.thread_projection(&thread_id)?;
    assert!(active["runs"].as_array().is_some_and(|runs| {
        runs.iter()
            .any(|run| run["id"] == first_run_id && run["status"] == "starting")
    }));
    let mut thread_rx = shell.subscribe_thread(&thread_id);
    let watch_entered = gate.entered.notified();
    gate.armed.store(true, Ordering::Release);
    let watch_client = client.clone();
    let watch_url = mcp_url.clone();
    let watch_bearer = bearer.clone();
    let watch_tid = thread_id.clone();
    let watch_started = Instant::now();
    let watch_task = tokio::spawn(async move {
        mcp_call_tool(
            &watch_client,
            &watch_url,
            &watch_bearer,
            2,
            "coop_watch_thread",
            json!({
                "threadId": watch_tid,
                "waitMs": 5_000,
                "afterSequence": after_sequence
            }),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(2), watch_entered).await?;

    let followup_prompt = "Queue follow-up check after active run.";
    let _followup_resp = mcp_call_tool(
        &client,
        &mcp_url,
        &bearer,
        3,
        "coop_send_followup",
        json!({
            "threadId": thread_id,
            "prompt": followup_prompt,
            "delivery": "queue_after_active"
        }),
    )
    .await?;

    let followup_events =
        recv_thread_events_matching(&mut thread_rx, &thread_id, after_sequence, |events| {
            let has_queued_run = events.iter().any(|e| {
                e.event.event_type == "run.created" && e.event.payload["status"] == "queued"
            });
            let has_user_msg = events.iter().any(|e| {
                e.event.event_type == "message.updated"
                    && e.event.payload["role"] == "user"
                    && e.event.payload["text"] == followup_prompt
            });
            let has_turn_item = events.iter().any(|e| {
                e.event.event_type == "turn-item.updated"
                    && e.event.payload["type"] == "user_message"
                    && e.event.payload["inputIntent"] == "queued_turn"
                    && e.event.payload["text"] == followup_prompt
            });
            has_queued_run && has_user_msg && has_turn_item
        })
        .await?;
    assert!(followup_events.iter().any(|e| {
        e.event.event_type == "run.created"
            && e.event.payload["queuePosition"]
                .as_i64()
                .is_some_and(|p| p >= 1)
    }));

    let followup_shell_ev =
        recv_shell_thread_event(&mut shell_rx, &thread_id, after_sequence).await?;
    assert_eq!(followup_shell_ev["kind"], "thread.updated");
    assert_eq!(followup_shell_ev["thread"]["id"], thread_id);

    let proj_after_followup = shell.thread_projection(&thread_id)?;
    assert!(
        proj_after_followup["messages"]
            .as_array()
            .is_some_and(|msgs| msgs.iter().any(|m| m["text"] == followup_prompt))
    );
    assert!(
        proj_after_followup["runs"]
            .as_array()
            .is_some_and(|runs| runs.iter().any(|r| r["status"] == "queued"))
    );

    let seq_before_stop = shell.current_sequence();
    let _stop_resp = mcp_call_tool(
        &client,
        &mcp_url,
        &bearer,
        4,
        "coop_stop_thread",
        json!({ "threadId": thread_id }),
    )
    .await?;

    let watch_resp = tokio::time::timeout_at(
        tokio::time::Instant::now() + Duration::from_secs(2),
        watch_task,
    )
    .await???;
    assert!(watch_started.elapsed() < Duration::from_millis(2500));
    let watch_sc = &watch_resp["result"]["structuredContent"];
    assert_eq!(watch_sc["threadId"], thread_id);
    assert_eq!(watch_sc["timedOut"], false);
    assert!(
        watch_sc["sequence"]
            .as_u64()
            .is_some_and(|seq| seq > after_sequence)
    );

    let _stop_events =
        recv_thread_events_matching(&mut thread_rx, &thread_id, seq_before_stop, |events| {
            events.iter().any(|e| {
                e.event.event_type == "run.updated"
                    && e.event.payload["id"] == first_run_id
                    && e.event.payload["status"] == "interrupted"
            })
        })
        .await?;

    let stop_shell_ev = recv_shell_thread_event(&mut shell_rx, &thread_id, seq_before_stop).await?;
    assert_eq!(stop_shell_ev["kind"], "thread.updated");
    assert_eq!(stop_shell_ev["thread"]["id"], thread_id);

    let proj_after_stop = shell.thread_projection(&thread_id)?;
    assert!(proj_after_stop["runs"].as_array().is_some_and(|runs| {
        runs.iter()
            .any(|r| r["id"] == first_run_id && r["status"] == "interrupted")
    }));

    server_task.abort();
    let _ = server_task.await;
    drop(ctx);
    drop(state);
    drop(shell);
    let _ = sqlite.shutdown();
    Ok(())
}
