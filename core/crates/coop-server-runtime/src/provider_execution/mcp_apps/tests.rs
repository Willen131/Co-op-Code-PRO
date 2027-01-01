use super::*;
use crate::EffectExecutionContext;
use crate::provider_execution::{
    events,
    tests::{TestResult, dispatch, fixture},
};
use coop_orchestrator::ClaimPlanOptions;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn only_the_running_native_turn_can_answer_an_app() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), Default::default())?;
    let commit = dispatch(&sink, "app", "codex")?;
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
        .ok_or("claim")?;
    let job = service
        .jobs
        .lock()
        .get(&row.effect_id)
        .cloned()
        .ok_or("job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut turn = events::Turn::new(&sink, &ctx, &job);
    let run = job.run["id"].as_str().ok_or("run id")?;
    let provider = job.run["providerThreadId"].as_str().ok_or("provider")?;
    let get = |native: &str| service.mcp_app_session("app", run, provider, native);
    assert!(get("native").is_none());
    sink.kernel().submit_write(|tx|{
        tx.execute_batch("INSERT INTO mcp_app_model_context VALUES ('app','context:1','weather','open','untrusted text','now');
           INSERT INTO orchestration_v2_projection_turn_items(turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
             VALUES('context:1','app',5,'dynamic_tool','completed','now','{}');")?;
        Ok(())
    })?;
    let (worker, remote) = tokio::io::duplex(8192);
    let (read, mut write) = tokio::io::split(worker);
    let mut events = sink.subscribe_thread("app");
    let rpc = JsonRpcRouter::default();
    let drive = async {
        codex::session(&rpc, &job, &mut turn, &mut write, read).await?;
        TestResult::Ok(())
    };
    let mock = async {
        let (r, mut w) = tokio::io::split(remote);
        let mut inbound = BufReader::new(r).lines();
        while let Some(line) = inbound.next_line().await? {
            let request: Value = serde_json::from_str(&line)?;
            let p = &request["params"];
            let method = request["method"].as_str().ok_or("method")?;
            let result = match method {
                "initialize" => json!({}),
                "initialized" => continue,
                "thread/start" => json!({"thread":{"id":"native"}}),
                "turn/start" => {
                    assert_eq!(
                        p["additionalContext"]["mcp_app_context_1"],
                        json!({"kind":"untrusted","value":"untrusted text"})
                    );
                    json!({"turn":{"id":"turn"}})
                }
                "mcpServerStatus/list" => {
                    assert_eq!(p["threadId"], "native");
                    assert_eq!(p["serverName"], "weather");
                    json!({"data":[{"name":"other","tools":{}},{"name":"weather","tools":{
                        "refresh":{"name":"refresh","annotations":{"readOnlyHint":true,"title":"Refresh"}},
                        "hidden":{"name":"hidden","_meta":{"ui":{"visibility":["model"]}}}
                    }}]})
                }
                "mcpServer/tool/call" => {
                    assert_eq!(
                        p,
                        &json!({"threadId":"native","tool":"refresh","server":"weather","arguments":{"place":"SG"}})
                    );
                    json!({"content":[{"type":"text","text":"sunny"}]})
                }
                "feedback/upload" => {
                    assert_eq!(p["threadId"], "native");
                    json!({"threadId":"receipt"})
                }
                "mcpServer/resource/read" => {
                    assert_eq!(p["server"], "weather");
                    assert_eq!(p["uri"], "ui://weather/widget");
                    if request["id"] == 4 {
                        w.write_all(
                            b"{\"id\":4,\"error\":{\"code\":-32000,\"message\":\"unavailable\"}}\n",
                        )
                        .await?;
                        continue;
                    }
                    json!({"contents":[{"text":"forecast"}]})
                }
                _ => return Err("unexpected app method".into()),
            };
            let response = json!({"id":request["id"],"result":result});
            w.write_all(format!("{response}\n").as_bytes()).await?;
            if method == "feedback/upload" {
                w.write_all(b"{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"native\",\"turn\":{\"id\":\"turn\",\"status\":\"completed\"}}}\n").await?;
                break;
            }
        }
        TestResult::Ok(())
    };
    let app = async {
        loop {
            let record = events.recv().await?;
            if record.event.event_type == "run.updated"
                && record.event.payload["status"] == "running"
            {
                break;
            }
        }
        assert!(get("other").is_none());
        assert!(
            service
                .mcp_app_session("foreign", run, provider, "native")
                .is_none()
        );
        assert!(
            service
                .mcp_app_session("app", run, "foreign", "native")
                .is_none()
        );
        let session = get("native").ok_or("live session missing")?;
        assert!(
            session
                .resource("weather", "ui://weather/widget")
                .await
                .is_err()
        );
        let info = session.info("weather", "refresh").await?;
        assert_eq!(info["readOnly"], true);
        assert_eq!(info["title"], "Refresh");
        let mut restricted = session.clone();
        restricted.read_only = true;
        assert_eq!(restricted.info("weather", "refresh").await?["callable"], false);
        assert_eq!(
            restricted.call("weather", "refresh", json!({})).await,
            Err("tool-not-callable")
        );
        assert_eq!(session.info("weather", "missing").await?["callable"], false);
        assert!(session.call("weather", "hidden", json!({})).await.is_err());
        let reply = session
            .call("weather", "refresh", json!({"place":"SG"}))
            .await?;
        assert_eq!(reply["content"][0]["text"], "sunny");
        let reply = session.resource("weather", "ui://weather/widget").await?;
        assert_eq!(reply["contents"][0]["text"], "forecast");
        let feedback = service
            .codex_feedback("app", json!({"classification":"bug","includeLogs":true}))
            .await?;
        assert_eq!(feedback["threadId"], "receipt");
        TestResult::Ok(())
    };
    tokio::try_join!(drive, mock, app)?;
    assert!(get("native").is_none());
    Ok(())
}
