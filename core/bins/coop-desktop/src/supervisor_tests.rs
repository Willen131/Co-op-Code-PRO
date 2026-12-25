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
    let sup = BackendSupervisor::new(cfg)?;
    let spec = sup.build_spawn_spec();
    assert!(spec.hide_window);
    assert_eq!(spec.extra_pipes, 0);
    assert!(spec.args.windows(2).any(|w| w[0] == "--bootstrap-fd" && w[1] == "0"));
    let boot = sup.build_bootstrap_payload(100)?;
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
