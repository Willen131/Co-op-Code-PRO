use std::fs;

use super::*;
use tokio::net::TcpListener;

fn temp_state_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("coop-desktop-sup-{tag}-{}", generate_random_hex(6)));
    let _ = fs::create_dir_all(&dir);
    dir
}

#[test]
fn server_owner_lock_enforces_single_owner_and_reports_runtime() -> Result<(), SupervisorError> {
    let dir = temp_state_dir("lock");
    let lock = ServerOwnerLock::acquire(&dir)?;
    lock.write_runtime_record(&ServerRuntimeRecord {
        pid: 4242,
        port: 3773,
        host: String::from("127.0.0.1"),
        started_at_ms: 1_700_000_000_000,
    })?;
    assert!(matches!(
        ServerOwnerLock::acquire(&dir),
        Err(SupervisorError::AlreadyOwned { owner: Some(ref o) }) if o.pid == 4242 && o.port == 3773
    ));
    drop(lock);
    let reacquired = ServerOwnerLock::acquire(&dir)?;
    reacquired.clear_runtime_record();
    drop(reacquired);
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn hmac_bootstrap_token_and_v1_readiness_proof_verify() -> Result<(), SupervisorError> {
    let secret = generate_bootstrap_secret_hex();
    assert_eq!(secret.len(), 64);
    let now = 1_700_000_010;
    let token = compute_desktop_bootstrap_token(&secret, now)?;
    assert!(verify_desktop_bootstrap_token(&secret, &token, now)?);
    assert!(verify_desktop_bootstrap_token(&secret, &token, now + 29)?);
    assert!(!verify_desktop_bootstrap_token(&secret, &token, now + 120)?);
    assert!(!verify_desktop_bootstrap_token(&secret, "deadbeef", now)?);
    let proof = compute_readiness_hmac(&secret, "nonce-123")?;
    assert_eq!(proof.len(), 64);
    assert!(verify_readiness_hmac(&secret, "nonce-123", &proof)?);
    assert!(!verify_readiness_hmac(&secret, "nonce-other", &proof)?);
    Ok(())
}

#[test]
fn heartbeat_15s_3_miss_and_sleep_wake_jump() {
    let mut hb = HeartbeatMonitor::new(HeartbeatConfig::default());
    assert_eq!(hb.next_delay(), Duration::from_secs(15));
    assert_eq!(hb.record_tick(false, 15), HeartbeatOutcome::Missed { consecutive: 1 });
    assert_eq!(hb.next_delay(), Duration::from_secs(5));
    assert_eq!(hb.record_tick(false, 5), HeartbeatOutcome::Missed { consecutive: 2 });
    assert_eq!(hb.record_tick(false, 25), HeartbeatOutcome::SleepWakeReset);
    assert_eq!(hb.consecutive_misses(), 0);
    assert_eq!(hb.record_tick(false, 15), HeartbeatOutcome::Missed { consecutive: 1 });
    assert_eq!(hb.record_tick(false, 5), HeartbeatOutcome::Missed { consecutive: 2 });
    assert_eq!(hb.record_tick(false, 5), HeartbeatOutcome::Hung { consecutive: 3 });
    assert_eq!(hb.record_tick(true, 5), HeartbeatOutcome::Healthy);
}

#[test]
fn restart_policy_spawn_spec_and_control_parsing() -> Result<(), SupervisorError> {
    assert_eq!(RestartPolicy::backoff_for_attempt(0), Duration::from_millis(500));
    assert_eq!(RestartPolicy::backoff_for_attempt(3), Duration::from_millis(4_000));
    assert_eq!(RestartPolicy::backoff_for_attempt(8), Duration::from_millis(10_000));
    for code in [78, 42] {
        assert_eq!(RestartPolicy::classify_exit(Some(code), 0), RestartDecision::StopOwnedByAnotherProcess);
    }
    assert_eq!(RestartPolicy::classify_exit(Some(SERVER_EXIT_CODE_MANAGED_POLICY), 0), RestartDecision::StopManagedPolicy);
    assert_eq!(RestartPolicy::classify_exit(Some(1), 3), RestartDecision::SurfaceStartupFailure);
    assert!(matches!(
        parse_fd5_control_line(r#"{"type":"serverReady","port":51234,"host":"127.0.0.1","environmentId":"env-abc","mode":"desktop"}"#)?,
        ControlPipeMessage::ServerReady { port: Some(51234), environment_id: Some(ref id), .. } if id == "env-abc"
    ));

    let dir = temp_state_dir("spec");
    let cfg = SupervisorConfig::localhost_default(PathBuf::from("coop-server.exe"), dir.clone(), 3773);
    let mut sup = BackendSupervisor::new(cfg)?;
    let spec = sup.build_spawn_spec();
    let marker = "COOP_CODE_DESKTOP_EXPLICIT_HOME";
    assert!(spec.envs.iter().any(|(key, value)| key == marker && value == "0"));
    sup.config.explicit_home = true;
    assert!(sup.build_spawn_spec().envs.iter().any(|(key, value)| key == marker && value == "1"));
    assert!(!spec.envs.iter().any(|(key, _)| key == "COOP_EXTERNAL_MCP_PORT"));
    assert!(!spec.args.iter().any(|arg| arg == "--external-mcp-port"));
    assert!(spec.hide_window);
    assert_eq!(spec.extra_pipes, 0);
    assert!(spec.args.windows(2).any(|w| w[0] == "--bootstrap-fd" && w[1] == "0"));
    let boot = sup.build_bootstrap_payload(100)?;
    let local: serde_json::Value = serde_json::from_str(&boot.encode_ndjson()?)?;
    assert_eq!(local["startupProgress"], true);
    assert!(serde_json::to_value(&boot)?.get("startupProgress").is_none());
    assert!(boot.allow_port_fallback);
    assert!(!boot.desktop_mobile_access);
    assert_eq!(boot.desktop_bootstrap_token, sup.build_bootstrap_payload(999)?.desktop_bootstrap_token);
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn http_readiness_probe_validates_hmac_over_loopback() -> Result<(), SupervisorError> {
    let secret = generate_bootstrap_secret_hex();
    let challenge = "boot-check-42";
    let expected_proof = compute_readiness_hmac(&secret, challenge)?;
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| io_err("bind", e))?;
    let addr = listener.local_addr().map_err(|e| io_err("local addr", e))?;
    let server = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut req_buf = [0u8; 512];
            let _ = sock.read(&mut req_buf).await;
            let req_text = String::from_utf8_lossy(&req_buf);
            assert!(req_text.contains(DESKTOP_READINESS_PROOF_PATH));
            let body = format!(r#"{{"proof":"{expected_proof}"}}"#);
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let ok = probe_http_readiness(addr, &secret, challenge, Duration::from_secs(2)).await?;
    let _ = server.await;
    assert!(ok);
    Ok(())
}

#[test]
fn progress_only_renews_on_verified_heavy_work_and_never_past_cap() -> Result<(), SupervisorError> {
    use super::supervisor_startup::StartupWindow;
    let start = tokio::time::Instant::now();
    let idle = Duration::from_secs(30);
    let mut window = StartupWindow::new(42, start, idle);
    let heavy = parse_fd5_control_line(
        r#"{"type":"startupProgress","pid":42,"seq":1,"stage":"sqliteBackup","heavy":true}"#,
    )?;
    let normal = ControlPipeMessage::StartupProgress {
        pid: 42, seq: 2, stage: "gateway".into(), heavy: false,
    };
    let later = start + Duration::from_secs(20);
    for (pid, seq, stage) in [(41, 1, "foreign"), (42, 0, "old"), (42, 1, "bad\nname")] {
        let frame = ControlPipeMessage::StartupProgress { pid, seq, stage: stage.into(), heavy: true };
        window.observe(&frame, later);
        assert_eq!(window.deadline(), start + idle);
    }
    window.observe(&heavy, later);
    let extended = window.deadline();
    assert!(extended > start + idle);
    window.observe(&heavy, later + idle);
    assert_eq!(window.deadline(), extended);
    window.observe(&normal, later + idle);
    assert_eq!(window.deadline(), later + idle + idle);
    window.observe(&heavy, later + idle);
    assert_eq!(window.deadline(), later + idle + idle);

    let mut capped = StartupWindow::new(42, start, idle);
    let limit = capped.hard_limit();
    let mut now = start;
    for seq in 1..=10_000 {
        let next = ControlPipeMessage::StartupProgress {
            pid: 42, seq, stage: "sqliteVerify".into(), heavy: true,
        };
        capped.observe(&next, now);
        if capped.deadline() == limit { break; }
        now = capped.deadline() - Duration::from_secs(1);
    }
    assert_eq!(capped.deadline(), limit);
    Ok(())
}

#[tokio::test]
async fn bounded_pipe_discards_oversize_frames_and_recovers_after_invalid_utf8() -> io::Result<()> {
    use super::supervisor_output::{PipeLines, MAX_PIPE_LINE_BYTES};
    let mut input = vec![b'x'; MAX_PIPE_LINE_BYTES * 4];
    input.extend_from_slice(b"secret-fragment\n\xffwarn\r\n{\"type\":\"serverReady\"}\nlast");
    let mut lines = PipeLines::new(input.as_slice());
    let skipped = lines.next_line().await?.ok_or(io::ErrorKind::UnexpectedEof)?;
    assert!(skipped.len() < 128 && !skipped.contains("fragment"));
    assert_eq!(lines.next_line().await?.as_deref(), Some("�warn"));
    assert_eq!(lines.next_line().await?.as_deref(), Some(r#"{"type":"serverReady"}"#));
    assert_eq!(lines.next_line().await?.as_deref(), Some("last"));
    assert_eq!(lines.next_line().await?, None);
    Ok(())
}

#[test]
fn ring_redacts_before_eviction_and_bounds_utf8() {
    let output = ServerOutputRing::default();
    for line in [
        "Authorization: Bearer abcXYZ",
        r#"{"desktopBootstrapSecret":"abcXYZ"}"#,
        "url=https://user:abcXYZ@test.invalid",
        "api_key=abcXYZ",
        "--password abcXYZ",
        "Cookie: session=abcXYZ",
    ] {
        output.push_line(line);
    }
    assert!(!output.snapshot().contains("abcXYZ"));
    output.push_line(&"测".repeat(SERVER_OUTPUT_RING_BYTES));
    output.push_line("disk full");
    let tail = output.snapshot();
    assert!(tail.len() <= SERVER_OUTPUT_RING_BYTES);
    assert!(!tail.contains('�'));
    assert!(tail.ends_with("disk full\n"));
}

#[tokio::test]
async fn stdout_drainer_routes_only_pre_ready_frames_and_retains_safe_tail() {
    let output = ServerOutputRing::for_generation("sensitive-value", "opaque-value", None);
    let stream = concat!(
        "old warning\n",
        "{\"type\":\"startupProgress\",\"pid\":2,\"seq\":1,\"stage\":\"sqlite.open\",\"heavy\":true}\n",
        "sensitive-value\n",
        "opaque-value\n",
        "{\"type\":\"serverReady\",\"port\":3773}\n",
        "{\"type\":\"startupProgress\",\"pid\":2,\"seq\":2,\"stage\":\"late\",\"heavy\":true}\n",
        "disk full\n",
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    output.clone().drain(stream.as_bytes(), Some(tx)).await;
    assert!(matches!(rx.recv().await, Some(ControlPipeMessage::StartupProgress { pid: 2, seq: 1, .. })));
    assert!(matches!(rx.recv().await, Some(ControlPipeMessage::ServerReady { port: Some(3773), .. })));
    assert!(rx.recv().await.is_none());
    let captured = output.snapshot();
    assert!(captured.starts_with("old warning\n"));
    assert!(!captured.contains("-value"));
    assert!(captured.ends_with("disk full\n"));
}

#[tokio::test]
async fn inherited_mcp_credential_is_filtered_in_plain_output_and_decoded_stages() {
    let external = "zz8_example_synthetic_key_xY42";
    let output = ServerOutputRing::for_generation("first", "second", Some(external.to_owned()));
    let stream = concat!(
        "opening database\n",
        "zz8_example_synthetic_key_xY42\n",
        "{\"type\":\"startupProgress\",\"pid\":2,\"seq\":1,\"stage\":\"sqlite_backup\",\"heavy\":true}\n",
        "{\"type\":\"startupProgress\",\"pid\":2,\"seq\":2,\"stage\":\"db.\\u007az8_example_synthetic_key_xY42\",\"heavy\":true}\n",
        "{\"type\":\"startupProgress\",\"pid\":2,\"seq\":3,\"stage\":\"gateway.bind\",\"heavy\":false}\n",
        "{\"type\":\"startupProgress\",\"pid\":2,\"seq\":4,\"stage\":\"secrets.open\",\"heavy\":false}\n",
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    output.clone().drain(stream.as_bytes(), Some(tx)).await;
    assert!(!output.snapshot().contains(external));
    assert!(output.snapshot().contains("opening database"));
    for expected in ["sqlite_backup", "redacted", "gateway.bind", "secrets.open"] {
        assert!(matches!(
            rx.recv().await,
            Some(ControlPipeMessage::StartupProgress { stage, .. }) if stage == expected
        ));
    }
    let empty = ServerOutputRing::for_generation("first", "second", Some("  ".to_owned()));
    empty.push_line("disk full");
    assert_eq!(empty.snapshot(), "disk full\n");
}

#[tokio::test]
async fn stopped_startup_never_spawns_a_child() -> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_state_dir("cancel");
    let config = SupervisorConfig::localhost_default(dir.join("unused.exe"), dir.clone(), 0);
    let mut supervisor = BackendSupervisor::new(config)?;
    let stop = crate::shutdown::ShutdownCoordinator::default();
    assert!(stop.request_stop());
    let result = supervisor.start_with_progress(STARTUP_IDLE_TIMEOUT, &stop, None).await;
    assert!(matches!(result, Err(SupervisorError::Io { source, .. })
        if source.kind() == io::ErrorKind::Interrupted));
    assert_eq!(supervisor.child_pid(), None);
    fs::remove_dir_all(dir)?;
    Ok(())
}
