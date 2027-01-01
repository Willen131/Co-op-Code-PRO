//! Replay V2 prompt completion over the native child pipes.
use super::*;
use crate::provider_execution::tests::TestResult;
use std::io::{BufRead, Write};

const PEER: &str = "TEST_ACP_V2_PROMPT";

fn peer(case: &str) -> TestResult {
    let mut lines = std::io::stdin().lock().lines();
    let mut request = |method: &str| -> TestResult<Value> {
        let frame: Value = serde_json::from_str(&lines.next().ok_or("missing request")??)?;
        assert_eq!(frame["method"], method);
        Ok(frame)
    };
    let mut out = std::io::stdout().lock();
    writeln!(out)?; // Separate the first frame from the libtest banner.
    let mut send = |frame: Value| -> std::io::Result<()> {
        writeln!(out, "{frame}")?;
        out.flush()
    };
    let mut opened = json!({"sessionId":"s","currentModelId":"test-model"});
    if case == "policy" {
        opened["modes"] = json!({"availableModes":[{"id":"plan"}]});
    }
    send(json!({"jsonrpc":"2.0","id":request("initialize")?["id"],
        "result":{"protocolVersion":2,"info":{"name":"test","version":"1"},"capabilities":{}}}))?;
    send(json!({"jsonrpc":"2.0","id":request("session/new")?["id"],"result":opened}))?;
    if case == "policy" {
        let mode = request("session/set_config_option")?;
        assert_eq!(mode["params"]["value"], "plan");
        send(json!({"jsonrpc":"2.0","id":mode["id"],"result":{}}))?;
    }
    let prompt = request("session/prompt")?;
    assert_eq!(prompt["params"]["sessionId"], "s");
    let id = &prompt["id"];
    let reply = |result: Value| json!({"jsonrpc":"2.0","id":id,"result":result});
    let update = |data: Value| {
        json!({"jsonrpc":"2.0","method":"session/update",
        "params":{"sessionId":"s","update":data}})
    };
    if case != "idle_first" {
        send(reply(json!({})))?;
    }
    if case == "policy" {
        eprintln!("synthetic-private-argument");
        for id in 10..13 {
            send(
                json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission",
                "params":{"sessionId":"s","toolCall":{"toolCallId":format!("call-{id}"),
                    "title":"Edit","kind":"edit","rawInput":{"content":"synthetic-private-argument"}},
                    "options":[{"optionId":"yes","kind":"allow_once"},{"optionId":"no","kind":"reject_once"}]}}),
            )?;
            let response: Value = serde_json::from_str(&lines.next().ok_or("permission reply")??)?;
            assert_eq!(response["id"], id);
            assert_eq!(response["result"]["outcome"]["optionId"], "no");
        }
        // A denial loop must terminate without another notification or a final RPC.
        assert!(lines.next().is_none());
        return Ok(());
    }
    if case == "tool_only" {
        send(update(json!({"sessionUpdate":"tool_call","toolCallId":"t",
            "title":"read","status":"failed"})))?;
    } else {
        send(update(json!({"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"partial"}})))?;
    }
    let mut idle = update(json!({"sessionUpdate":"state_update","state":"idle"}));
    if case == "idle_refusal" {
        idle["params"]["update"]["stopReason"] = json!("refusal");
    }
    if case == "user_stop" {
        assert_eq!(request("session/cancel")?["params"]["sessionId"], "s");
        send(reply(json!({"stopReason":"cancelled"})))?;
    } else if case == "rpc_first" {
        send(reply(json!({"stopReason":"refusal"})))?;
        send(idle)?;
    } else {
        send(idle)?;
        if case == "idle_first" {
            send(reply(json!({})))?;
        }
        if case == "idle_refusal" {
            return Ok(());
        }
        if matches!(case, "idle_only" | "tool_only") {
            // Leave the pipe open until the bounded drain expires.
            assert!(lines.next().is_none());
            return Ok(());
        }
        send(json!({"jsonrpc":"2.0","id":99,"result":{"stopReason":"end_turn"}}))?;
        send(reply(json!({"usage":{"inputTokens":7}})))?;
        let reason = if case == "idle_first" {
            "refusal"
        } else {
            case
        };
        send(reply(
            json!({"stopReason":reason,"usage":{"inputTokens":7,"outputTokens":3}}),
        ))?;
    }
    Ok(())
}

#[tokio::test]
async fn v2_prompt_stop_reason_survives_idle() -> TestResult {
    if let Ok(case) = std::env::var(PEER) {
        return peer(&case);
    }
    let module = module_path!().split_once("::").ok_or("test module")?.1;
    for case in [
        "cancelled",
        "refusal",
        "failed",
        "max_tokens",
        "idle_first",
        "rpc_first",
        "idle_refusal",
        "idle_only",
        "tool_only",
        "user_stop",
        "policy",
    ] {
        let program = Program {
            driver: "acpRegistry",
            path: std::env::current_exe()?,
            args: vec![
                "--exact".into(),
                format!("{module}::v2_prompt_stop_reason_survives_idle"),
                "--nocapture".into(),
            ],
            auth_method: None,
            environment: vec![(PEER.into(), case.into())],
        };
        let (_dir, sink, effect, mut job) = tests::stream_job(program.driver)?;
        if case == "policy" {
            std::sync::Arc::get_mut(&mut job)
                .ok_or("shared job")?
                .access
                .read_only = true;
        }
        let mut state = Turn::new(&sink, &effect, &job);
        let mut events = sink.subscribe_thread(&job.thread);
        let result = timeout(Duration::from_secs(10), async {
            let session = execute(&program, None, &job, &effect, &mut state);
            tokio::pin!(session);
            if case == "user_stop" {
                loop {
                    tokio::select! {
                        result = &mut session => return result,
                        event = events.recv() => {
                            let event = event.map_err(|_| "missing prompt output")?;
                            if event.event.event_type == "message.updated" && event.event.payload["text"] == "partial" {
                                job.cancel.send_replace(true);
                                break;
                            }
                        }
                    }
                }
            }
            session.await
        }).await?;
        if case == "user_stop" {
            assert_eq!(result, Err(ProviderExecError::Interrupted));
            continue;
        }
        if case == "policy" {
            let reason = result.err().ok_or("missing denial")?.to_string();
            assert!(reason.contains("policy_denied=3"), "{reason}");
            assert!(!reason.contains("synthetic-private-argument"));
            continue;
        }
        if case == "tool_only" {
            assert_eq!(result, Ok(()));
        }
        let result = state.terminal_result(result);
        match case {
            "idle_only" | "max_tokens" => {
                result?;
                let text = &state.messages.last().ok_or("missing streamed output")?.1;
                assert!(text.starts_with("partial"));
                assert_eq!(text.contains("max_tokens"), case == "max_tokens");
            }
            _ => {
                let expected = match case {
                    "idle_first" | "rpc_first" | "idle_refusal" => "refusal",
                    "tool_only" => "failed=1",
                    _ => case,
                };
                assert!(
                    matches!(&result, Err(ProviderExecError::Failed(reason)) if reason.contains(expected)),
                    "{case}: {result:?}"
                );
            }
        }
        if matches!(
            case,
            "cancelled" | "refusal" | "failed" | "max_tokens" | "idle_first"
        ) {
            assert_eq!(state.compaction.turn_usage()["outputTokens"], 3, "{case}");
        }
    }
    Ok(())
}
