use super::*;
use crate::ws_rpc::{MAX_PENDING_STREAM_BYTES, WS_OUTPUT_WINDOW_MAX_CHUNKS};

struct ConfigDispatcher(Mutex<Option<mpsc::Receiver<Value>>>);

impl WsRpcDispatcher for ConfigDispatcher {
    fn dispatch<'a>(
        &'a self,
        method: &'a str,
        payload: Value,
        _session: &'a AuthenticatedSession,
    ) -> Pin<Box<dyn Future<Output = Result<WsRpcOutcome, GatewayError>> + Send + 'a>> {
        Box::pin(async move {
            let mut initial_chunks = match method {
                "subscribeServerConfig" => vec![config(0)],
                "orchestration.subscribeThread" => vec![json!({
                    "version":1, "type":"snapshot", "snapshot":{"thread":{"id":"thread"}}
                })],
                _ => {
                    return Err(GatewayError::UnknownMethod {
                        method: method.into(),
                    });
                }
            };
            if payload["batch"] == true {
                initial_chunks.extend((1..WS_OUTPUT_WINDOW_MAX_CHUNKS).map(delta));
                initial_chunks.extend([statuses(1, 0), statuses(2, 0)]);
            }
            let rx = self
                .0
                .lock()
                .take()
                .ok_or_else(|| GatewayError::ServiceUnavailable {
                    reason: "duplicate subscription".into(),
                })?;
            Ok(WsRpcOutcome::LiveStream {
                initial_chunks,
                rx,
                is_terminal: false,
            })
        })
    }
}

fn config(seq: usize) -> Value {
    json!({"version":1, "type":"snapshot", "config":{"providers":[], "settings":{"seq":seq}}})
}

fn statuses(seq: usize, size: usize) -> Value {
    json!({"version":1, "type":"providerStatuses",
           "payload":{"providers":[{"instanceId":"custom", "seq":seq, "data":"x".repeat(size)}]}})
}

fn delta(seq: usize) -> Value {
    json!({"version":1, "type":"providerStatusDeltas",
           "payload":{"providers":[{"instanceId":"custom", "seq":seq}]}})
}

#[tokio::test]
async fn only_config_bootstrap_enables_folding_in_a_backlogged_batch() -> TestResult {
    for (method, expected) in [
        ("subscribeServerConfig", vec![2]),
        ("orchestration.subscribeThread", vec![1, 2]),
    ] {
        let (tx, rx) = mpsc::channel(1);
        drop(tx);
        let dispatcher = Arc::new(ConfigDispatcher(Mutex::new(Some(rx))));
        let (_dir, addr, _, token, _) = spawn_test_server("config-batch", dispatcher).await?;
        let mut ws = RawWsClient::connect(addr, &token).await?;
        ws.send_json(&json!({"_tag":"Request","id":7,"tag":method,"payload":{"batch":true}}))
            .await?;
        assert_eq!(ws.recv_json().await?["values"][0]["type"], "snapshot");
        for seq in 1..WS_OUTPUT_WINDOW_MAX_CHUNKS {
            assert_eq!(ws.recv_json().await?["values"][0], delta(seq));
        }
        for seq in expected {
            ws.send_json(&json!({"_tag":"Ack","requestId":7})).await?;
            assert_eq!(ws.recv_json().await?["values"][0], statuses(seq, 0));
        }
        assert_eq!(ws.recv_json().await?["exit"]["_tag"], "Success");
    }
    Ok(())
}

#[tokio::test]
async fn slow_config_consumer_receives_latest_snapshots_and_every_delta() -> TestResult {
    let (tx, rx) = mpsc::channel(1);
    let dispatcher = Arc::new(ConfigDispatcher(Mutex::new(Some(rx))));
    let (_dir, addr, _, token, _) = spawn_test_server("slow-config", dispatcher).await?;
    let mut ws = RawWsClient::connect(addr, &token).await?;
    ws.send_json(&json!({"_tag":"Request","id":"cfg","tag":"subscribeServerConfig","payload":{}}))
        .await?;
    assert_eq!(ws.recv_json().await?["values"][0]["type"], "snapshot");
    for seq in 1..WS_OUTPUT_WINDOW_MAX_CHUNKS {
        tx.send(statuses(seq, 0)).await?;
        assert_eq!(ws.recv_json().await?["values"][0], statuses(seq, 0));
    }

    // Hold all ACKs. More trailing deltas than both bounded channels plus the
    // pump's current item ensure the burst hit the window before we resume.
    let tail = WS_OUTPUT_WINDOW_MAX_CHUNKS + 3;
    let unknown = json!({"version":2, "type":"providerStatuses", "payload":{"providers":[]}});
    let themes = json!({"version":1, "type":"environmentThemesUpdated", "payload":{"themes":[]}});
    tokio::time::timeout(TEST_TIMEOUT, async {
        tx.send(config(1)).await?;
        tx.send(themes.clone()).await?;
        tx.send(config(2)).await?;
        for seq in 0..17 {
            tx.send(statuses(seq, MAX_PENDING_STREAM_BYTES / 16))
                .await?;
        }
        tx.send(statuses(17, 0)).await?;
        tx.send(delta(18)).await?;
        tx.send(statuses(19, 0)).await?;
        tx.send(statuses(20, 0)).await?;
        tx.send(unknown.clone()).await?;
        tx.send(unknown.clone()).await?;
        tx.send(statuses(21, 0)).await?;
        for seq in 0..tail {
            tx.send(delta(22 + seq)).await?;
        }
        TestResult::Ok(())
    })
    .await??;
    drop(tx);

    let expected = [
        themes,
        config(2),
        statuses(17, 0),
        delta(18),
        statuses(20, 0),
        unknown.clone(),
        unknown,
        statuses(21, 0),
    ]
    .into_iter()
    .chain((0..tail).map(|seq| delta(22 + seq)));
    for event in expected {
        ws.send_json(&json!({"_tag":"Ack","requestId":"cfg"}))
            .await?;
        let frame = ws.recv_json().await?;
        assert_eq!(frame["_tag"], "Chunk");
        assert_eq!(frame["requestId"], "cfg");
        assert_eq!(frame["values"][0], event);
    }
    let exit = ws.recv_json().await?;
    assert_eq!(exit["requestId"], "cfg");
    assert_eq!(exit["exit"]["_tag"], "Success");
    Ok(())
}
