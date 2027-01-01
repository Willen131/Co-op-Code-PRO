use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn codex_mcp_elicitation_session() -> TestResult {
    let (dir, sink) = fixture()?;
    let router = Arc::new(coop_mcp::McpServerRouter::new(
        coop_mcp::McpSessionRegistry::new("test", "http://127.0.0.1/mcp"),
    ));
    router.register_tool(Arc::new(PlanTool(sink.kernel().clone(), "task_plan")));
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?.with_mcp(&router);
    let commit = dispatch_mode(&sink, "mcp", "codex", "full-access")?;
    service.submit(&commit, &dir.0)?;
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
    let job = service
        .jobs
        .lock()
        .get(&row.effect_id)
        .cloned()
        .ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = events::Turn::new(&sink, &ctx, &job);
    let mut events = sink.subscribe_thread("mcp");
    let (local, remote) = tokio::io::duplex(65536);
    let (read, mut write) = tokio::io::split(local);
    let rpc = JsonRpcRouter::default();
    let drive = async {
        codex::session(&rpc, &job, &mut state, &mut write, read).await?;
        TestResult::Ok(())
    };
    let mock = async {
        let (r, mut w) = tokio::io::split(remote);
        let mut lines = BufReader::new(r).lines();
        for method in ["initialize", "initialized", "thread/start", "turn/start"] {
            let frame: Value =
                serde_json::from_str(&lines.next_line().await?.ok_or("missing handshake")?)?;
            assert_eq!(frame["method"], method);
            let result = match method {
                "initialized" => continue,
                "thread/start" => {
                    let config = &frame["params"]["config"];
                    let primary = &config["mcp_servers.coop-code"];
                    let direct = &config["mcp_servers.coop-code-direct"];
                    let tools = json!([
                        "coop_thread_wait",
                        "delegate_task",
                        "api_delegate",
                        "task_plan"
                    ]);
                    assert_eq!(primary["disabled_tools"], tools);
                    assert_eq!(direct["enabled_tools"], tools);
                    assert_eq!(direct["omit_tools_from"], json!(["code_mode", "deferred"]));
                    assert_eq!(direct["url"], primary["url"]);
                    assert!(primary["http_headers"]["Authorization"].is_string());
                    assert!(direct["http_headers"] == primary["http_headers"]);
                    assert!(frame["params"]["mcpServers"]["coop-code-direct"] == *direct);
                    json!({"thread":{"id":"t"}})
                }
                "turn/start" => json!({"turn":{"id":"a"}}),
                _ => json!({}),
            };
            let reply = json!({"id":frame["id"],"result":result});
            w.write_all(format!("{reply}\n").as_bytes()).await?;
        }
        // Stale calls must return a correlated error even in full access mode.
        for request in [
            json!({"id":"stale","method":"execCommandApproval","params":{"conversationId":"other","command":["echo","private"]}}),
            json!({"id":32,"method":"item/tool/call","params":{"threadId":"t","turnId":"old","tool":"task_plan"}}),
            json!({"id":33,"method":"mcpServer/elicitation/request","params":{"threadId":"t","turnId":"a","turn":{"id":"old"},"serverName":"coop-code-direct"}}),
            json!({"id":34,"method":"item/permissions/requestApproval"}),
        ] {
            w.write_all(format!("{request}\n").as_bytes()).await?;
            let reply: Value =
                serde_json::from_str(&lines.next_line().await?.ok_or("missing rejection")?)?;
            assert_eq!(
                reply,
                json!({"id":request["id"],"error":{"code":-32602,
                    "message":"Codex request does not belong to active turn"}})
            );
        }
        for (id, method, params, decision) in [
            (
                35,
                "execCommandApproval",
                json!({"conversationId":"t","command":["echo","ok"]}),
                "approved",
            ),
            (
                36,
                "item/fileChange/requestApproval",
                json!({"threadId":"t","turn":{"id":"a"}}),
                "accept",
            ),
        ] {
            let request = json!({"id":id,"method":method,"params":params});
            w.write_all(format!("{request}\n").as_bytes()).await?;
            let reply: Value =
                serde_json::from_str(&lines.next_line().await?.ok_or("missing approval")?)?;
            assert_eq!(reply, json!({"id":id,"result":{"decision":decision}}));
        }
        let mut req = None;
        for (id, params, action) in [
            (
                40,
                json!({"threadId":"t","serverName":"coop-code-direct","mode":"form"}),
                "accept",
            ),
            (
                41,
                json!({"threadId":"t","turnId":null,"serverName":"coop-code","mode":"form","_meta":{"persist":"session"}}),
                "accept",
            ),
            (
                42,
                json!({"threadId":"t","serverName":"coop-code","mode":"form"}),
                "accept",
            ),
            (
                43,
                json!({"threadId":"t","turnId":" ","serverName":"coop-code","mode":"url"}),
                "cancel",
            ),
            (
                44,
                json!({"threadId":"t","turnId":null,"serverName":"computer-use","mode":"form",
                "message":" Allow access? ","appName":" Computer Use ","_meta":{"persist":["session","always"]}}),
                "accept",
            ),
        ] {
            let frame = json!({"id":id,"method":"mcpServer/elicitation/request","params":params});
            w.write_all(format!("{frame}\n").as_bytes()).await?;
            loop {
                tokio::select! {
                    biased;
                    event = events.recv() => {
                        let event = &event?.event;
                        let payload = &event.payload;
                        match event.event_type.as_str() {
                            "runtime-request.updated" if payload["status"] == "pending" => {
                                assert_eq!(id,44);
                                assert!(req.is_none());
                                assert_eq!(payload.get("providerTurnId"),Some(&Value::Null));
                                assert!(payload.get("parentReview").is_none());
                                req = Some(payload["id"].clone());
                            }
                            "turn-item.updated" if payload["type"] == "approval_request" && payload["status"]=="waiting" => {
                                assert_eq!(id,44);
                                assert_eq!(req.as_ref(),Some(&payload["requestId"]));
                                assert_eq!(payload["requestKind"],"mcp-elicitation");
                                assert_eq!(payload.get("providerTurnId"),Some(&Value::Null));
                                assert_eq!(payload["appName"],"Computer Use");
                                assert_eq!(payload["prompt"],"Allow access?");
                                assert_eq!(payload["fullAccessOverride"],"provider_check");
                                assert_eq!(payload["options"][2],json!({"decision":"acceptForSession","label":"Always allow this session"}));
                                if let Some(path) = std::env::var_os("COOP_MCP_GOLDEN_OUT") {
                                    std::fs::write(path,serde_json::to_vec(payload)?)?;
                                }
                                sink.decide_and_commit(CommandEnvelope {
                                    command_id:"grant".into(),thread_id:"mcp".into(),
                                    command: OrchestrationCommand {
                                        command_type:"runtime-request.respond".into(),
                                        fields:serde_json::from_value(json!({"requestId":req,"decision":"accept"}))?,
                                    },
                                    occurred_at:"2026-12-01T02:02:03.000Z".into(),
                                    existing_receipt:None,max_runtime_mode_ceiling:None,parent_read_only:false,
                                })?;
                            }
                            _ => {}
                        }
                    }
                    line = lines.next_line() => {
                        let reply:Value=serde_json::from_str(&line?.ok_or("missing response")?)?;
                        assert_eq!(reply["id"],id);
                        assert_eq!(reply["result"]["action"],action);
                        if id==41 {
                            assert_eq!(reply["result"]["_meta"]["persist"],"session");
                        } else {
                            assert!(reply["result"].get("_meta").is_none());
                        }
                        break;
                    }
                }
            }
        }
        assert!(req.is_some());
        let done = json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}});
        w.write_all(format!("{done}\n").as_bytes()).await?;
        TestResult::Ok(())
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::try_join!(drive, mock)
    })
    .await??;
    assert_eq!(
        store
            .list_rows()?
            .iter()
            .filter(
                |row| row.effect_type == OutboxEffectType::RuntimeRequestRespond
                    && row.status == OutboxStatus::Succeeded
            )
            .count(),
        1
    );
    Ok(())
}
