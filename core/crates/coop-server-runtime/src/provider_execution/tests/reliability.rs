use super::*;
use crate::provider_execution::exec_error::{ProviderExecError, cancellable, sanitize_failure_message};
use coop_orchestrator::ClaimPlanOptions;
use serde_json::json;
use std::time::{Duration, Instant};

#[tokio::test]
async fn codex_rpc_error_passthrough_and_exit_redaction() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    service.submit(&dispatch(&sink, "rpc-err", "codex")?, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let job = service.jobs.lock().remove(&row.effect_id).ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut turn = events::Turn::new(&sink, &ctx, &job);

    let frames = concat!(
        r#"{"id":1,"result":{}}"#, "\n",
        r#"{"id":2,"error":{"code":-32602,"message":"Invalid model gpt-bad with Bearer secret_tok_999 and sk-proj-hidden123"}}"#, "\n"
    );
    let err = codex::session(
        &JsonRpcRouter::default(),
        &job,
        &mut turn,
        &mut Vec::new(),
        frames.as_bytes(),
    )
    .await
    .err()
    .ok_or("expected rpc error")?;
    let msg = err.as_reason().ok_or("expected failed reason")?;
    assert!(msg.contains("-32602") && msg.contains("Invalid model gpt-bad"), "{msg}");
    assert!(!msg.contains("secret_tok_999") && !msg.contains("sk-proj-hidden123"), "{msg}");

    turn.publish("failed", Some(msg)).await?;
    let saved: String = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT json_extract(payload_json,'$.failure.message') \
             FROM orchestration_v2_projection_runs WHERE thread_id='rpc-err'",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert!(saved.contains("Invalid model gpt-bad") && !saved.contains("secret_tok_999"));

    // Verify report_start_failed sanitizes secrets and caps UTF-16 <= 4096.
    let (_dir2, sink2) = fixture()?;
    dispatch(&sink2, "start-fail", "codex")?;
    let huge = format!("api_key=leak_me {}", "🚀".repeat(3_000));
    recovery::report_start_failed(&sink2, "start-fail", "run:message.dispatch-start-fail", &huge);
    let sf_msg: String = sink2.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT json_extract(payload_json,'$.failure.message') \
             FROM orchestration_v2_projection_turn_items WHERE thread_id='start-fail' AND type='error'",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert!(!sf_msg.contains("leak_me"));
    assert!(sf_msg.encode_utf16().count() <= 4_096);
    assert_eq!(sanitize_failure_message("   "), "Provider execution failed");
    Ok(())
}

#[tokio::test]
async fn meaningful_progress_ignores_running_alone_and_cancellable_aborts_immediately() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    service.submit(&dispatch(&sink, "prog", "codex")?, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let job = service.jobs.lock().remove(&row.effect_id).ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut turn = events::Turn::new(&sink, &ctx, &job);

    assert!(!turn.has_meaningful_progress());
    turn.thread_id = Some("t-1".into());
    turn.turn_id = Some("turn-1".into());
    turn.publish("running", None).await?;
    assert!(turn.has_started());
    assert!(!turn.has_meaningful_progress(), "running alone is not meaningful progress");

    turn.messages.push(("m1".into(), "hi".into()));
    assert!(turn.has_meaningful_progress());

    // Instant <200ms cancellation via job.cancel watch.
    let cancel_tx = job.cancel.clone();
    let started = Instant::now();
    let res = tokio::join!(
        cancellable(&job, &ctx, std::future::pending::<exec_error::ExecResult>()),
        async move {
            tokio::task::yield_now().await;
            cancel_tx.send_replace(true);
        }
    )
    .0;
    assert_eq!(res, Err(ProviderExecError::Interrupted));
    assert!(started.elapsed() < Duration::from_millis(200));
    Ok(())
}

async fn spawn_mock_opencode_v1(allow_patch: bool) -> TestResult<(String, tokio::task::JoinHandle<()>)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        while let Ok((mut stream, _)) = listener.accept().await {
            let Ok(n) = stream.read(&mut buf).await else { continue };
            if n == 0 { continue; }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");
            let (status, body) = match (method, path) {
                ("GET", "/global/health") => ("200 OK", r#"{"healthy":true,"version":"1.2.0"}"#.to_owned()),
                ("GET", "/session/old-s1") => (
                    "200 OK",
                    r#"{"id":"old-s1","permission":[{"permission":"*","pattern":"*","action":"allow"}]}"#.to_owned(),
                ),
                ("PATCH", "/session/old-s1") if allow_patch => (
                    "200 OK",
                    r#"{"id":"old-s1","permission":[{"permission":"*","pattern":"*","action":"deny"}]}"#.to_owned(),
                ),
                ("PATCH", "/session/old-s1") => ("405 Method Not Allowed", r#"{"error":"unsupported"}"#.to_owned()),
                ("POST", "/session") => (
                    "200 OK",
                    r#"{"id":"fresh-s2","permission":[{"permission":"*","pattern":"*","action":"deny"}]}"#.to_owned(),
                ),
                ("GET", "/session/old-s1/message") => ("200 OK", "[]".to_owned()),
                ("POST", "/session/old-s1/message") => (
                    "200 OK",
                    r#"{"info":{"id":"m1","role":"assistant","sessionID":"old-s1","time":{"completed":1}},"parts":[{"type":"text","text":"patched ok"}]}"#.to_owned(),
                ),
                ("POST", "/session/fresh-s2/message") => (
                    "200 OK",
                    r#"{"info":{"id":"m2","role":"assistant","sessionID":"fresh-s2","time":{"completed":1}},"parts":[{"type":"text","text":"recovered ok"}]}"#.to_owned(),
                ),
                _ => ("404 Not Found", "{}".to_owned()),
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    Ok((origin, handle))
}

#[tokio::test]
async fn opencode_v1_permission_switch_patches_or_recovers_with_schema_valid_handoff() -> TestResult {
    for (allow_patch, tid, expected_text, expect_handoff) in [
        (true, "oc1-patch", "patched ok", false),
        (false, "oc1-recover", "recovered ok", true),
    ] {
        let (origin, server_task) = spawn_mock_opencode_v1(allow_patch).await?;
        let (dir, sink) = fixture()?;
        let prog = programs::Program {
            driver: "opencode", path: PathBuf::new(), args: vec![], auth_method: None, environment: vec![],
        };
        let meta = std::collections::HashMap::from([(
            "opencode".to_owned(),
            programs::ProgramMeta {
                server_url: Some(origin),
                ..Default::default()
            },
        )]);
        let service = ProviderExecution::configured(
            sink.clone(), None, None, Default::default(), None,
            programs::Programs::from([("opencode".into(), prog)]),
        )?;
        *service.meta.write() = meta;
        let mut commit = dispatch(&sink, tid, "opencode")?;
        for row in &mut commit.events {
            if row.event.event_type == "run.created" {
                row.event.payload["modelSelection"] = json!({"instanceId":"opencode","model":"openai/gpt-4o","options":[]});
            }
        }
        service.submit(&commit, &dir.0)?;
        let store = service.pool.store();
        let row = store.claim_next("worker", ClaimPlanOptions { now_ms: 1_800_000_000_000, ..Default::default() })?.ok_or("claim")?;
        let mut job = service.jobs.lock().remove(&row.effect_id).ok_or("job")?;
        Arc::get_mut(&mut job).ok_or("shared")?.resume = Some("old-s1".into());
        let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
        let handler = Handler {
            programs: service.programs.clone(), meta: service.meta.clone(),
            cleanup_hook: service.cleanup_hook.clone(), codex_home: None, claude: None,
            tasks: Default::default(), rollbacks: service.rollbacks.clone(),
            jobs: service.jobs.clone(), sink: sink.clone(), executable: None,
        };
        let outcome = recovery::execute_with_recovery(&handler, &ctx, &job).await?;
        server_task.abort();
        assert!(matches!(outcome, EffectOutcome::Succeeded), "{outcome:?}");
        let reply_text: String = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT search_text FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND role='assistant'",
            [tid], |r| r.get(0))?))?;
        assert_eq!(reply_text, expected_text);

        let handoff_json: Option<String> = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT (SELECT payload_json FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1 LIMIT 1)",
            [tid], |r| r.get(0))?))?;
        assert_eq!(handoff_json.is_some(), expect_handoff);
        if let Some(raw) = handoff_json {
            let h: Value = serde_json::from_str(&raw)?;
            assert_eq!(h["status"], "ready");
            assert!(h["coveredRunOrdinals"]["from"].as_i64().is_some_and(|n| n >= 1));
            assert!(h["coveredRunOrdinals"]["to"].as_i64().is_some_and(|n| n >= h["coveredRunOrdinals"]["from"].as_i64().unwrap_or(1)));
            assert!(h.get("sourceRunRange").is_none() && h.get("delivery").is_none());
            assert_eq!(h["summaryMessageId"], Value::Null);
            assert_eq!(h["createdByProviderInstanceId"], Value::Null);
            let item_raw: String = sink.kernel().read(|db| Ok(db.query_row(
                "SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND type='handoff'",
                [tid], |r| r.get(0))?))?;
            let item: Value = serde_json::from_str(&item_raw)?;
            assert_eq!(item["contextHandoffId"], h["id"]);
            assert!(item.get("handoffId").is_none());
            assert_eq!(item["toProviderInstanceId"], "opencode");
            assert!(item["fromProviderInstanceIds"].as_array().is_some_and(|a| !a.is_empty()));
            assert_eq!(item["strategy"], "full_thread_summary");
        }
    }
    Ok(())
}

const MOCK_DRIVER_SRC: &str = r##"
use std::io::{self, BufRead, Write};
fn main() {
    let mode = std::env::var("MOCK_MODE").unwrap_or_default();
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let mut out = io::stdout();
    let mut send = |s: &str| { let _ = writeln!(out, "{s}"); let _ = out.flush(); };
    match mode.as_str() {
        name if name.starts_with("acp-model-") => {
            let _ = lines.next();
            send(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}"#);
            let _ = lines.next();
            if mode == "acp-model-empty" {
                send(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"switch","models":{"currentModelId":"a"}}}"#);
            } else if mode == "acp-model-unknown" {
                send(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"switch","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"thought_level","options":[{"value":"xhigh"}]}]}}}"#);
                send(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"other","update":{"sessionUpdate":"config_option_update","configOptions":[{}]}}}"#);
                send(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"switch","models":{"currentModelId":"a"}}}"#);
            } else {
                send(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"switch","models":{"currentModelId":"a"},"configOptions":[{"id":"thought_level","options":[{"value":"xhigh"}]}]}}"#);
            }
            let switch = lines.next().and_then(Result::ok).unwrap_or_default();
            assert!(switch.contains("session/set_model") && switch.contains("\"modelId\":\"b\""));
            match mode.as_str() {
                "acp-model-empty" => {
                    send(r#"{"jsonrpc":"2.0","id":30,"result":{"configOptions":[]}}"#);
                }
                "acp-model-error" => {
                    send(r#"{"jsonrpc":"2.0","id":30,"error":{"code":-32000,"message":"Authentication required"}}"#);
                    return;
                }
                "acp-model-reply" => {
                    send(r#"{"jsonrpc":"2.0","id":30,"result":{"configOptions":[{"id":"thought_level","options":[{"value":"high"},{"value":"low"}]}]}}"#);
                }
                _ => {
                    if mode == "acp-model-notify" {
                        send(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"switch","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"thought_level","options":[{"id":"high"}]}]}}}"#);
                    }
                    send(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"foreign","update":{"sessionUpdate":"config_option_update","configOptions":[]}}}"#);
                    send(r#"{"jsonrpc":"2.0","id":30,"result":{}}"#);
                }
            }
            if matches!(mode.as_str(), "acp-model-unknown" | "acp-model-reject-update") {
                let config = lines.next().and_then(Result::ok).unwrap_or_default();
                assert!(config.contains("session/set_config_option") && config.contains("thought_level") && config.contains("\"value\":\"xhigh\""));
                let expected = if mode == "acp-model-reject-update" {
                    send(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"switch","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"thought_level","options":[{"id":"medium"},{"id":"low"}]}]}}}"#);
                    "medium"
                } else {
                    "high"
                };
                send(r#"{"jsonrpc":"2.0","id":31,"error":{"code":-32602,"message":"Thinking level 'xhigh' is not offered for model 'b'"}}"#);
                let retry = lines.next().and_then(Result::ok).unwrap_or_default();
                assert!(retry.contains("session/set_config_option") && retry.contains("thought_level"));
                assert!(retry.contains(&format!(r#""value":"{expected}""#)));
                send(r#"{"jsonrpc":"2.0","id":32,"result":{}}"#);
            } else if let Some(level) = mode.strip_prefix("acp-model-direct-") {
                let config = lines.next().and_then(Result::ok).unwrap_or_default();
                assert!(config.contains("session/set_config_option") && config.contains("thought_level"));
                assert!(config.contains(&format!(r#""value":"{level}""#)));
                send(r#"{"jsonrpc":"2.0","id":31,"result":{}}"#);
            } else if mode != "acp-model-empty" {
                let config = lines.next().and_then(Result::ok).unwrap_or_default();
                assert!(config.contains("session/set_config_option") && config.contains("thought_level") && config.contains("\"value\":\"high\""));
                send(r#"{"jsonrpc":"2.0","id":31,"result":{}}"#);
            }
            let prompt = lines.next().and_then(Result::ok).unwrap_or_default();
            assert!(prompt.contains("session/prompt"));
            send(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"switch","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"negotiated"}}}}"#);
            send(r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}"#);
        }
        "acp-live" | "acp-v2-tail" | "acp-cancel-tail" => {
            let _ = lines.next();
            if mode == "acp-v2-tail" {
                send(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"info":{"name":"test","version":"1"},"capabilities":{}}}"#);
            } else {
                send(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}"#);
            }
            let _ = lines.next();
            let update = |payload:&str| format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"meter","update":{payload}}}}}"#);
            send(&update(r#"{"sessionUpdate":"usage_update","used":100,"size":4096}"#));
            send(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"meter"}}"#);
            let prompt = lines.next().and_then(Result::ok).unwrap_or_default();
            assert!(prompt.contains("session/prompt"));
            if mode == "acp-cancel-tail" {
                send(&update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"started"}}"#));
                let cancel = lines.next().and_then(Result::ok).unwrap_or_default();
                assert!(cancel.contains("session/cancel") && cancel.contains("meter"));
                send(&update(r#"{"sessionUpdate":"usage_update","used":987,"size":0}"#));
                send(r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"cancelled"}}"#);
                return;
            }
            if mode == "acp-v2-tail" {
                send(r#"{"jsonrpc":"2.0","id":4,"result":{}}"#);
            }
            send(&update(r#"{"sessionUpdate":"plan","entries":[{"content":"Build","status":"in_progress","priority":"high"}]}"#));
            for part in ["first","second"] {
                send(&update(&format!(r#"{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"{part}"}}}}"#)));
            }
            send(&update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"before"}}"#));
            send(&update(r#"{"sessionUpdate":"tool_call","toolCallId":"read-1","title":"read_file","status":"in_progress","rawInput":{"path":"a"}}"#));
            send(&update(r#"{"sessionUpdate":"tool_call","toolCallId":"read-2","title":"inspect","status":"in_progress","rawInput":{"path":"b"}}"#));
            send(&update(r#"{"sessionUpdate":"tool_call_update","toolCallId":"read-2","status":"completed","rawOutput":"two"}"#));
            send(&update(r#"{"sessionUpdate":"tool_call_update","toolCallId":"read-1","status":"completed","rawOutput":"one"}"#));
            send(&update(r#"{"sessionUpdate":"plan","entries":[{"content":"Build","status":"completed","priority":"high"}]}"#));
            send(&update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"after"}}"#));
            if mode == "acp-v2-tail" {
                send(&update(r#"{"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}"#));
                send(&update(r#"{"sessionUpdate":"usage_update","used":555,"size":0}"#));
            } else {
                send(r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn","usage":{"totalTokens":555,"inputTokens":500,"outputTokens":55}}}"#);
            }
        }
        "acp-max-tokens" => {
            let _ = lines.next();
            send(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}"#);
            let _ = lines.next();
            send(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"acp-s1"}}"#);
            let _ = lines.next();
            send(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"partial reply"}}}}"#);
            send(r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"max_tokens"}}"#);
        }
        "acp-32000-model" => {
            let _ = lines.next();
            send(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}"#);
            let _ = lines.next();
            eprintln!("cli stderr: model registry rejected bad-model");
            send(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"Unknown model bad-model","data":{"detail":"not enabled"}}}"#);
        }
        "pi-tool-only" => {
            let _ = lines.next();
            let sess = std::env::var("MOCK_PI_SESSION").unwrap_or_default();
            let sess_json = serde_json_escape(&sess);
            send(&format!(r#"{{"type":"response","id":"coop-0","command":"get_state","success":true,"data":{{"sessionFile":"{sess_json}","isStreaming":false}}}}"#));
            let _ = lines.next();
            send(r#"{"type":"response","id":"coop-1","command":"prompt","success":true,"data":{}}"#);
            send(r#"{"type":"agent_settled","aborted":false,"error":null}"#);
        }
        "acp-resume-after-start" => {
            let _ = lines.next();
            send(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}"#);
            let open = lines.next().and_then(Result::ok).unwrap_or_default();
            if open.contains("stale-acp") {
                send(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"stale-acp"}}"#);
                let _ = lines.next();
                send(r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32001,"message":"Session expired on prompt"}}"#);
            } else {
                send(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"fresh-acp-2"}}"#);
                let _ = lines.next();
                send(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fresh-acp-2","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"post-start recovered"}}}}"#);
                send(r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}"#);
            }
        }
        "hang-cancel" => {
            let _ = lines.next();
            send(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}"#);
            let _ = lines.next();
            send(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"hang-s1"}}"#);
            let _ = lines.next();
            let _ = lines.next();
        }
        _ => {}
    }
}
fn serde_json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
"##;

#[tokio::test]
async fn acp_max_tokens_and_32000_error_and_pi_pure_tool_and_fast_cancel() -> TestResult {
    let (dir, sink) = fixture()?;
    let bin = dir.0.join(format!("mock_driver{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(dir.0.join("mock_driver.rs"), MOCK_DRIVER_SRC)?;
    let status = std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(&dir.0)
        .args(["mock_driver.rs", "-o"])
        .arg(&bin)
        .status()?;
    assert!(status.success());

    let run_case = |tid: &str, driver: &'static str, mode: &str, resume: Option<&str>, cancel_fast: bool| {
        let sink = sink.clone();
        let dir_path = dir.0.clone();
        let bin = bin.clone();
        let tid = tid.to_owned();
        let mode = mode.to_owned();
        let resume = resume.map(str::to_owned);
        async move {
            let level = mode.strip_prefix("acp-model-direct-").unwrap_or("xhigh").to_owned();
            let config = json!({"binaryPath":bin});
            let mut changes = sink.subscribe_provider_catalog();
            let cache = programs::acp_models::Cache::new(&dir_path, driver, driver, &config, &bin);
            let pi_sess = dir_path.join("pi-sess.jsonl").to_string_lossy().into_owned();
            let prog = programs::Program {
                driver, path: bin, args: vec![], auth_method: None,
                environment: vec![("MOCK_MODE".into(), mode), ("MOCK_PI_SESSION".into(), pi_sess)],
            };
            let service = ProviderExecution::configured(
                sink.clone(), None, None, Default::default(), None,
                programs::Programs::from([(driver.into(), prog)]),
            )?;
            service.meta.write().insert(driver.into(), programs::ProgramMeta {
                acp_cache: cache, ..Default::default()
            });
            let mut commit = dispatch(&sink, &tid, driver)?;
            for row in &mut commit.events {
                if row.event.event_type == "run.created" {
                    row.event.payload["modelSelection"] = if driver == "antigravity" {
                        json!({"instanceId":driver,"model":"b","options":[{"id":"thought_level","value":level}]})
                    } else {
                        json!({"instanceId":driver,"model":"default","options":[]})
                    };
                }
            }
            service.submit(&commit, &dir_path)?;
            let store = service.pool.store();
            let row = store.claim_next("worker", ClaimPlanOptions { now_ms: 1_800_000_000_000, ..Default::default() })?.ok_or("claim")?;
            let mut job = service.jobs.lock().remove(&row.effect_id).ok_or("job")?;
            if let Some(res_id) = resume {
                Arc::get_mut(&mut job).ok_or("shared")?.resume = Some(res_id);
            }
            let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
            let handler = Handler {
                programs: service.programs.clone(), meta: service.meta.clone(),
                cleanup_hook: service.cleanup_hook.clone(), codex_home: None, claude: None,
                tasks: Default::default(), rollbacks: service.rollbacks.clone(),
                jobs: service.jobs.clone(), sink: sink.clone(), executable: None,
            };
            let (outcome, elapsed) = if cancel_fast {
                let mut rx = sink.subscribe_thread(&tid);
                let tx = job.cancel.clone();
                let exec = recovery::execute_with_recovery(&handler, &ctx, &job);
                let cancel_after_text = tid == "acp-cancel-tail";
                let trigger = async move {
                    while let Ok(ev) = rx.recv().await {
                        let ready = if cancel_after_text {
                            ev.event.event_type == "message.updated" && ev.event.payload["text"] == "started"
                        } else {
                            ev.event.event_type == "run.updated" && ev.event.payload["status"] == "running"
                        };
                        if ready {
                            let mark = Instant::now();
                            tx.send_replace(true);
                            return mark;
                        }
                    }
                    Instant::now()
                };
                let (res, mark) = tokio::join!(exec, trigger);
                (res?, mark.elapsed())
            } else {
                (recovery::execute_with_recovery(&handler, &ctx, &job).await?, Instant::now().elapsed())
            };
            if matches!(tid.as_str(), "acp-model-unknown" | "acp-model-notify" | "acp-model-reject-update") {
                tokio::time::timeout(Duration::from_secs(1), changes.changed()).await??;
                let mut models = [json!({"slug":"b","capabilities":{"optionDescriptors":[{
                    "id":"thought_level","options":[{"id":"high"},{"id":"xhigh"}]
                }]}})];
                programs::acp_models::hydrate(&dir_path, driver, driver, &config, &mut models);
                let values = models[0]["capabilities"]["optionDescriptors"][0]["options"]
                    .as_array().ok_or("missing learned levels")?;
                if tid == "acp-model-reject-update" {
                    assert!(values.iter().any(|v| v["id"] == "medium"));
                    assert!(!values.iter().any(|v| v["id"] == "high"));
                } else {
                    assert!(values.iter().any(|v| v["id"] == "high"));
                }
                assert!(!values.iter().any(|v| v["id"] == "xhigh"));
            }
            Ok::<_, Box<dyn std::error::Error>>((outcome, elapsed))
        }
    };

    for (case, resume) in [
        ("acp-model-reply", None),
        ("acp-model-notify", Some("switch")),
        ("acp-model-direct-low", None),
        ("acp-model-direct-medium", None),
        ("acp-model-direct-high", None),
        ("acp-model-unknown", None),
        ("acp-model-reject-update", None),
        ("acp-model-empty", None),
        ("acp-model-error", None),
    ] {
        let (outcome, _) = tokio::time::timeout(
            Duration::from_secs(15),
            run_case(case, "antigravity", case, resume, false),
        ).await??;
        if case == "acp-model-error" {
            assert!(matches!(&outcome, EffectOutcome::Failed { reason }
                if reason.to_ascii_lowercase().contains("authentication required")), "{outcome:?}");
        } else {
            assert!(matches!(outcome, EffectOutcome::Succeeded), "{case}: {outcome:?}");
        }
    }
    for case in ["acp-live", "acp-v2-tail", "acp-cancel-tail"] {
        let cancelled = case == "acp-cancel-tail";
        let (outcome, _) = tokio::time::timeout(
            Duration::from_secs(10), run_case(case, "acpRegistry", case, None, cancelled),
        ).await??;
        if cancelled {
            assert!(matches!(outcome, EffectOutcome::Cancelled), "{case}: {outcome:?}");
        } else {
            assert!(matches!(outcome, EffectOutcome::Succeeded), "{case}: {outcome:?}");
        }
        let usage: String = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT json_extract(payload_json,'$.contextUsage') FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1",
            [case], |r| r.get(0))?))?;
        let usage: Value = serde_json::from_str(&usage)?;
        assert_eq!(usage["usedTokens"], if cancelled {987} else {555}, "{case}");
        assert_eq!(usage["maxTokens"], 4096, "{case}");
        if cancelled { continue; }
        let snapshot: (i64, i64, i64, i64, i64) = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT count(*) FILTER (WHERE type='assistant_message' AND json_extract(payload_json,'$.streaming')=0),
                    count(*) FILTER (WHERE type='reasoning' AND json_extract(payload_json,'$.text')='firstsecond'),
                    count(*) FILTER (WHERE type='dynamic_tool' AND json_extract(payload_json,'$.output') IN ('one','two')),
                    count(*) FILTER (WHERE type='todo_list' AND status='completed'),
                    (SELECT count(*) FROM orchestration_v2_projection_plans WHERE thread_id=?1 AND status='completed')
             FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",
            [case], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?))?;
        assert_eq!(snapshot, (2,1,2,1,1), "{case}");
    }
    let (o1, _) = run_case("acp-mt", "acpRegistry", "acp-max-tokens", None, false).await?;
    assert!(matches!(o1, EffectOutcome::Succeeded), "{o1:?}");
    let mt_text: String = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT search_text FROM orchestration_v2_projection_messages WHERE thread_id='acp-mt' AND role='assistant'",
        [], |r| r.get(0))?))?;
    assert!(mt_text.contains("partial reply") && mt_text.contains("max_tokens"), "{mt_text}");

    let (o2, _) = run_case("acp-err", "acpRegistry", "acp-32000-model", None, false).await?;
    match o2 {
        EffectOutcome::Failed { reason } => {
            assert!(reason.contains("Unknown model bad-model"), "{reason}");
            assert!(!reason.contains("authentication required"), "{reason}");
        }
        other => return Err(format!("expected failed, got {other:?}").into()),
    }

    let (o3, _) = run_case("pi-tool", "pi", "pi-tool-only", None, false).await?;
    assert!(matches!(o3, EffectOutcome::Succeeded), "{o3:?}");

    let (o4, elapsed) = run_case("fast-cancel", "acpRegistry", "hang-cancel", None, true).await?;
    assert!(matches!(o4, EffectOutcome::Cancelled), "{o4:?}");
    assert!(elapsed < Duration::from_millis(100), "cancel took {elapsed:?}");

    let (o5, _) = run_case("acp-post-start", "acpRegistry", "acp-resume-after-start", Some("stale-acp"), false).await?;
    assert!(matches!(o5, EffectOutcome::Succeeded), "{o5:?}");
    let rec_text: String = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT search_text FROM orchestration_v2_projection_messages WHERE thread_id='acp-post-start' AND role='assistant'",
        [], |r| r.get(0))?))?;
    assert_eq!(rec_text, "post-start recovered");
    let running_turns: i64 = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT count(*) FROM orchestration_v2_projection_provider_turns WHERE thread_id='acp-post-start' AND status='running'",
        [], |r| r.get(0))?))?;
    assert_eq!(running_turns, 0, "retry must settle reused local_turn_id cleanly");
    Ok(())
}
