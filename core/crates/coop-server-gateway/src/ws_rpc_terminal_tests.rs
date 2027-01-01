use super::*;

#[tokio::test]
async fn activity_reaches_metadata_only_subscribers_and_attach_snapshots()
-> Result<(), Box<dyn std::error::Error>> {
    use TerminalActivity::*;

    let handler = TerminalRpcHandler::new(PtySessionPool::default(), ".".into());
    let ids = json!({"threadId":"test", "terminalId":"osc"});
    let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    let config = PtySessionConfig {
        configured_shell: Some(shell.into()),
        ..Default::default()
    };
    handler.pool.open("test", "osc", config.clone())?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        assert!(handler.open(&ids)?.get("activity").is_none());
        // Inject the reader's watch at the PTY boundary: ConPTY may consume unknown OSCs.
        let (tx, reader) = watch::channel(ActivityStatus::default());
        let publish = |state| tx.send_modify(|status| {
            status.state = state;
            status.revision += 1;
        });
        let key = ("test".to_owned(), "osc".to_owned());
        handler
            .meta
            .lock()
            .get_mut(&key)
            .ok_or("missing terminal")?
            .activity = reader;
        let WsRpcOutcome::LiveStream {
            mut rx,
            initial_chunks,
            ..
        } = handler.subscribe_metadata()
        else {
            panic!("missing metadata stream")
        };
        assert!(initial_chunks[0]["terminals"][0].get("activity").is_none());
        let mut revision = Value::Null;
        for (state, wire) in [
            (Running, "running"),
            (Approval, "approval"),
            (Authentication, "authentication"),
            (Input, "input"),
            (Completed, "completed"),
            (Failed, "failed"),
        ] {
            publish(Some(state));
            let event = rx.recv().await.ok_or("missing activity update")?;
            assert_eq!(event["type"], "upsert");
            assert_eq!(event["terminal"]["activity"], wire);
            let next = event["terminal"]["activityRevision"].clone();
            assert!(next.is_string() && revision != next);
            revision = next;
            assert_eq!(event["terminal"]["hasRunningSubprocess"], false);
            assert_eq!(event["terminal"]["terminalId"], "osc");
        }
        let WsRpcOutcome::LiveStream { initial_chunks, .. } = handler.subscribe_metadata() else {
            panic!("missing metadata snapshot")
        };
        assert_eq!(initial_chunks[0]["terminals"][0]["activity"], "failed");
        assert_eq!(initial_chunks[0]["terminals"][0]["activityRevision"], revision);
        let WsRpcOutcome::LiveStream { initial_chunks, .. } =
            handler.attach_or_observe(&ids, false)?
        else {
            panic!("missing attach snapshot")
        };
        assert_eq!(initial_chunks[0]["snapshot"]["activity"], "failed");
        publish(None);
        let clear = rx.recv().await.ok_or("missing reset")?;
        assert_eq!(clear["type"], "upsert");
        assert!(clear["terminal"].get("activity").is_none());

        handler.close(&ids)?;
        handler.pool.reopen("test", "osc", config)?;
        assert!(handler.open(&ids)?.get("activity").is_none());
        publish(Some(Approval));
        tx.closed().await;
        assert_eq!(rx.recv().await.ok_or("missing remove")?["type"], "remove");
        let fresh = rx.recv().await.ok_or("missing new terminal")?;
        assert!(fresh["terminal"].get("activity").is_none());
        assert!(rx.try_recv().is_err());
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await;
    handler.close(&ids)?;
    result?
}

#[tokio::test]
async fn metadata_lag_replaces_stale_deltas_and_idle_cancel_unsubscribes() {
    let handler = TerminalRpcHandler::new(PtySessionPool::default(), String::new());
    let WsRpcOutcome::LiveStream { mut rx, .. } = handler.subscribe_metadata() else {
        panic!("expected metadata stream");
    };
    for i in 0..256 {
        let _ = handler
            .meta_tx
            .send(json!({"type": "remove", "terminalId": i.to_string()}));
    }
    assert_eq!(
        rx.recv().await,
        Some(json!({"type": "snapshot", "terminals": []}))
    );
    let next = json!({"type": "remove", "terminalId": "next"});
    let _ = handler.meta_tx.send(next.clone());
    assert_eq!(rx.recv().await, Some(next));
    drop(rx);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), handler.meta_tx.closed())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn idle_cancel_releases_viewer_and_explicit_close_ends_other_viewers()
-> Result<(), Box<dyn std::error::Error>> {
    let handler = TerminalRpcHandler::new(PtySessionPool::default(), ".".into());
    let ids = json!({"threadId": "test", "terminalId": "close"});
    handler.pool.open(
        "test",
        "close",
        PtySessionConfig {
            configured_shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
            ..Default::default()
        },
    )?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let viewer = handler.attach_or_observe(&ids, false)?;
        let activity = handler.meta.lock()[&("test".into(), "close".into())]
            .child
            .clone();
        drop(viewer);
        activity.closed().await;
        let WsRpcOutcome::LiveStream { mut rx, .. } = handler.attach_or_observe(&ids, false)?
        else {
            panic!("expected output stream");
        };
        handler.close(&ids)?;
        let mut last = None;
        while let Some(event) = rx.recv().await {
            last = Some(event);
        }
        assert_eq!(last.as_ref().map(|ev| &ev["type"]), Some(&json!("closed")));
        assert!(matches!(
            handler.attach_or_observe(&ids, false),
            Err(GatewayError::NotFound { .. })
        ));
        assert!(handler.pool.is_closed_tombstone("test", "close"));
        Ok::<_, GatewayError>(())
    })
    .await;
    if result.is_err() {
        handler.close(&ids)?;
    }
    result??;
    Ok(())
}

#[tokio::test]
async fn slow_reader_resyncs_through_last_output_before_exit()
-> Result<(), Box<dyn std::error::Error>> {
    let handler = TerminalRpcHandler::new(PtySessionPool::default(), ".".into());
    let ids = json!({"threadId": "test", "terminalId": "slow"});
    handler.pool.open(
        "test",
        "slow",
        PtySessionConfig {
            configured_shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
            ..Default::default()
        },
    )?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(12), async {
        let WsRpcOutcome::LiveStream {mut rx, ..} = handler.attach_or_observe(&ids, false)? else {
            panic!("expected output stream");
        };
        let mut probe = handler.pool.subscribe_output("test", "slow")?;
        let pad = "x".repeat(100);
        let command = if cfg!(windows) {
            format!("for /L %i in (1,1,2000) do @echo %i{pad}\recho end-marker\rexit 27\r")
        } else {
            format!("i=0; while [ $i -lt 2000 ]; do echo $i{pad}; i=$((i+1)); done\recho end-marker\rexit 27\r")
        };
        handler.pool.write_input("test", "slow", command.as_bytes())?;
        while !matches!(probe.recv().await, Err(broadcast::error::RecvError::Closed)) {}
        assert!(rx.len() <= MAX_PENDING_CHUNKS);
        let mut recovered = false;
        let mut exited = false;
        while let Some(event) = rx.recv().await {
            match event["type"].as_str() {
                Some("snapshot") => {
                    assert!(event["snapshot"]["history"].as_str().is_some_and(|s| s.contains("end-marker")));
                    recovered = true;
                }
                Some("output") => assert!(!recovered, "stale output replayed after snapshot"),
                Some("exited") => {
                    assert_eq!(event["exitCode"], 27);
                    exited = true;
                }
                _ => {}
            }
        }
        assert!(recovered && exited);
        Ok::<_, Box<dyn std::error::Error>>(())
    }).await;
    handler.close(&ids)?;
    result?
}

#[tokio::test]
async fn live_shell_reports_subprocess_then_natural_exit() -> Result<(), Box<dyn std::error::Error>>
{
    let handler = TerminalRpcHandler::new(PtySessionPool::default(), ".".into());
    let ids = json!({"threadId": "test", "terminalId": "live"});
    handler.pool.open(
        "test",
        "live",
        PtySessionConfig {
            configured_shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
            ..Default::default()
        },
    )?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        handler.open(&ids)?;
        let WsRpcOutcome::LiveStream { mut rx, .. } = handler.subscribe_metadata() else {
            panic!("expected metadata stream");
        };
        let WsRpcOutcome::LiveStream {
            rx: mut events,
            initial_chunks,
            ..
        } = handler.attach_or_observe(&ids, false)?
        else {
            panic!("expected output stream");
        };
        let cmd = if cfg!(windows) {
            "cmd.exe /d /q\r"
        } else {
            "/bin/sh -i\r"
        };
        handler.pool.write_input("test", "live", cmd.as_bytes())?;
        let Some(upsert) = rx.recv().await else {
            panic!("missing subprocess state")
        };
        assert_eq!(upsert["terminal"]["hasRunningSubprocess"], true);
        handler.pool.write_input("test", "live", b"exit\r")?;
        let Some(idle) = rx.recv().await else {
            panic!("missing idle state")
        };
        assert_eq!(idle["terminal"]["hasRunningSubprocess"], false);
        handler.pool.write_input("test", "live", b"exit 37\r")?;
        let mut seq = initial_chunks[0]["snapshot"]["sequence"].as_u64().ok_or("missing initial sequence")?;
        let mut exited = false;
        while let Some(event) = events.recv().await {
            let next = if event["type"] == "snapshot" {
                &event["snapshot"]["sequence"]
            } else {
                &event["sequence"]
            }.as_u64().ok_or("missing terminal sequence")?;
            assert!(next > seq, "terminal sequence {next} followed {seq}");
            seq = next;
            if event["type"] == "exited" {
                assert_eq!(event["exitCode"], 37);
                exited = true;
            }
        }
        assert!(exited);
        let Some(exit) = rx.recv().await else {
            panic!("missing exit state")
        };
        assert_eq!(exit["terminal"]["status"], "exited");
        assert_eq!(exit["terminal"]["exitCode"], 37);
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await;
    handler.close(&ids)?;
    result?
}
