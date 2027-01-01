use super::*;
use crate::provider_rpc::tests::fixture;
use crate::ws_rpc_window::WsRpcDispatcher;
use sha2::{Digest, Sha256};
use std::{fs, io::Write};
type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn manifest() -> Value {
    json!({"id":"antigravity-acp","version":"1.6.2","distribution":{"binary":{
        "windows-x86_64":{"archive":"https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.2-5702762789470208/windows-x64/cli_windows_x64.exe","cmd":"./cli_windows_x64.exe","sha256":format!("{:x}",Sha256::digest(b"fixture"))},
        "linux-aarch64":{"archive":"https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.2-5702762789470208/linux-arm/cli_linux_arm64.tar.gz","cmd":"./antigravity","sha256":"b".repeat(64)}
    }}})
}

#[test]
fn registry_binds_platform_version_command_and_digest() -> TestResult {
    let select = |agent| package::select(&[agent], "windows-x86_64", Some("1.6.2"));
    let release = select(manifest())?;
    let hash = Sha256::new().chain_update(b"fixture");
    package::verify_download(&release, Some(7), 7, hash.clone())?;
    assert!(package::verify_download(&release, Some(8), 7, hash).is_err());
    assert!(package::verify_download(&release, None, 7, Sha256::new()).is_err());
    assert!(package::select(&[manifest()], "linux-aarch64", None).is_ok());
    assert!(package::select(&[manifest()], "windows-aarch64", None).is_err());
    assert!(package::select(&[manifest()], "windows-x86_64", Some("1.6.3")).is_err());
    assert!(package::select(&[manifest(), manifest()], "windows-x86_64", None).is_err());
    for (key, value) in [
        ("archive", "https://example.invalid/cli_windows_x64.exe"),
        ("cmd", "../cli_windows_x64.exe"),
        ("sha256", ""),
        ("sha256", "not-a-digest"),
    ] {
        let mut agent = manifest();
        agent["distribution"]["binary"]["windows-x86_64"][key] = json!(value);
        assert!(select(agent).is_err());
    }
    Ok(())
}

fn append(tar: &mut Vec<u8>, name: &str, kind: u8, data: &[u8]) {
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
    header[148..156].fill(b' ');
    header[156] = kind;
    header[257..262].copy_from_slice(b"ustar");
    let checksum = header.iter().copied().map(u32::from).sum::<u32>();
    header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
    tar.extend_from_slice(&header);
    tar.extend_from_slice(data);
    tar.resize(tar.len().next_multiple_of(512), 0);
}

#[tokio::test]
async fn loopback_archive_verifies_stream_progress_digest_and_cleanup() -> TestResult {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (home, _service, _caller) = fixture()?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?;
    let peer = tokio::spawn(async move {
        for body in [b"fixture".as_slice(), b"damaged", b"short"] {
            let (mut socket, _) = listener.accept().await?;
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 8192);
                request.push(socket.read_u8().await?);
            }
            assert!(request.starts_with(b"GET /archive HTTP/1.1"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n")
                .await?;
            socket.write_all(body).await?;
            socket.shutdown().await?;
        }
        std::io::Result::Ok(())
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?;
    for valid in [true, false, false] {
        let release = package::select(&[manifest()], "windows-x86_64", None)?;
        let stage = storage::Stage::new(&home.0, release)?;
        let path = stage.path.clone();
        let (state, progress) = watch::channel(idle());
        let response = client
            .get(format!("http://{address}/archive"))
            .send()
            .await?;
        let result = package::receive(&stage, &state, response).await;
        assert_eq!(result.is_ok(), valid);
        assert_eq!(progress.borrow()["totalBytes"], 7);
        if valid {
            assert_eq!(progress.borrow()["downloadedBytes"], 7);
            assert_eq!(fs::read(path.join("download"))?, b"fixture");
        }
        drop(stage);
        assert!(!path.exists());
        assert!(storage::current(&home.0).is_none());
    }
    peer.await??;
    Ok(())
}

#[tokio::test]
async fn archive_requires_safe_entries_through_end_and_valid_gzip() -> TestResult {
    let (home, _service, _caller) = fixture()?;
    let src = home.0.join("package.tar.gz");
    let mut base = Vec::new();
    append(&mut base, "./antigravity", b'0', b"fixture");
    let compress = |mut bytes: Vec<u8>| -> std::io::Result<Vec<u8>> {
        bytes.extend_from_slice(&[0; 1024]);
        let mut gzip = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gzip.write_all(&bytes)?;
        gzip.finish()
    };
    let cancel = CancellationToken::new();
    let dest = home.0.join("out");
    fs::write(&src, compress(base.clone())?)?;
    archive::extract(&src, &dest, &cancel)?;
    assert_eq!(fs::read(&dest)?, b"fixture");
    assert!(archive::extract(&src, &dest, &cancel).is_err());
    for (name, kind) in [
        ("../outside", b'0'),
        ("a:b", b'0'),
        ("link", b'2'),
        ("hard", b'1'),
        ("antigravity", b'0'),
        ("meta", b'x'),
        ("/abs", b'0'),
        ("pipe", b'6'),
    ] {
        let mut bytes = base.clone();
        append(&mut bytes, name, kind, b"other");
        fs::write(&src, compress(bytes)?)?;
        assert!(archive::extract(&src, &home.0.join(crate::random_hex(8)), &cancel).is_err());
    }
    assert!(!home.0.join("outside").exists());
    let mut bad_crc = compress(base.clone())?;
    bad_crc.pop();
    let mut trailing = compress(base.clone())?;
    trailing.extend_from_slice(&compress(base.clone())?);
    base[8] ^= 1;
    for bytes in [bad_crc, trailing, compress(base)?] {
        fs::write(&src, bytes)?;
        assert!(archive::extract(&src, &home.0.join(crate::random_hex(8)), &cancel).is_err());
    }
    Ok(())
}

fn staged(home: &Path, data: &[u8]) -> Result<storage::Stage> {
    let release = package::select(&[manifest()], "windows-x86_64", None)?;
    let stage = storage::Stage::new(home, release)?;
    let file = stage.runtime().join(storage::NAME);
    fs::write(&file, data).map_err(|_| invalid())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).map_err(|_| invalid())?;
    }
    stage.seal()?;
    Ok(stage)
}

#[tokio::test]
async fn managed_switch_preserves_previous_on_failure_and_protects_references() -> TestResult {
    let (home, _service, _caller) = fixture()?;
    let stage = staged(&home.0, b"first")?;
    let stage_path = stage.path.clone();
    stage.activate(&Value::Null, "antigravity")?;
    assert!(!stage_path.exists());
    let exe = antigravity_executable(&home.0, &Value::Null).ok_or("managed entry missing")?;
    assert!(storage::managed(&home.0, &exe));
    let conflict = staged(&home.0, b"different")?;
    let rejected = conflict.path.clone();
    assert!(conflict.activate(&Value::Null, "antigravity").is_err());
    assert!(!rejected.exists());
    assert_eq!(fs::read(&exe)?, b"first");
    assert!(
        storage::check_references(
            &home.0,
            &json!({"providerInstances":{"alias":{"config":{"binaryPath":exe}}}})
        )
        .is_err()
    );
    assert!(storage::check_references(&home.0,&json!({"providerInstances":{"alias":{"driver":"acpRegistry","config":{"agentId":"antigravity-acp"}}}})).is_err());
    let foreign = exe.with_file_name("foreign");
    fs::write(&foreign, b"other")?;
    assert!(storage::remove(&home.0).is_err());
    fs::remove_file(foreign)?;
    storage::remove(&home.0)?;
    assert!(!exe.exists());
    assert!(!home.0.join("tools/antigravity-acp/active.json").exists());
    Ok(())
}

#[tokio::test]
async fn driver_streams_and_cancel_tokens_are_independent() -> TestResult {
    let (home, _service, _caller) = fixture()?;
    let codex = install::Installation::new(&home.0);
    let setup = Installation::default();
    let token = CancellationToken::new();
    *setup.active.lock() = Some(Operation {
        id: "actual".into(),
        cancel: Some(token.clone()),
    });
    setup.state.send_modify(|state| {
        state["operationId"] = json!("actual");
        state["phase"] = json!("downloading");
    });
    assert!(setup.cancel("stale").is_err());
    assert!(codex.cancel("actual").is_err());
    assert!(!token.is_cancelled());
    assert_eq!(setup.cancel("actual")?["driver"], "antigravity");
    assert!(token.is_cancelled());
    assert_eq!(codex.state.borrow()["phase"], "idle");
    Ok(())
}

#[tokio::test]
async fn setup_rpc_returns_local_version_and_enforces_scope_and_path() -> TestResult {
    let (_home, service, mut caller) = fixture()?;
    let node = acp_catalog::resolve("node").ok_or("Node required for the local version fixture")?;
    service.settings_store().apply_patch(&json!({"providerInstances":{"alias":{"driver":"antigravity","enabled":true,"config":{"binaryPath":node}}}}))?;
    let args = json!({"instanceId":"alias"});
    let subscribe = "provider.install.subscribe";
    let WsRpcOutcome::LiveStream { initial_chunks, .. } =
        service.dispatch(subscribe, args.clone(), &caller).await?
    else {
        return Err("missing stream".into());
    };
    let s = &initial_chunks[0];
    assert_eq!(s["driver"], "antigravity");
    assert_eq!(s["source"], "local");
    assert_eq!(s["canRemove"], false);
    assert!(
        s["installedVersion"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        "{s}"
    );
    assert!(matches!(
        service
            .dispatch("provider.install.start", args.clone(), &caller)
            .await,
        Err(GatewayError::MissingScope { .. })
    ));
    caller.scopes.push("providers:manage".into());
    for method in [
        "provider.install.start",
        "provider.install.remove",
        "provider.install.cancel",
    ] {
        assert!(
            service
                .dispatch(method, args.clone(), &caller)
                .await
                .is_err()
        );
    }
    for provider in ["codex", "antigravity"] {
        assert!(
            service
                .dispatch(
                    "server.updateProvider",
                    json!({"instanceId":"alias","provider":provider}),
                    &caller
                )
                .await
                .is_err()
        );
    }
    for mobile in [true, false] {
        caller.is_mobile_access = mobile;
        caller.is_mcp_client = !mobile;
        for method in [subscribe, "provider.auth.subscribe", "provider.auth.start"] {
            assert!(
                service
                    .dispatch(method, args.clone(), &caller)
                    .await
                    .is_err()
            );
        }
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn cancelling_before_first_poll_releases_job_and_publishes_statuses() -> TestResult {
    let (home, service, _caller) = fixture()?;
    // Never resolve a fallback client from PATH or make a registry request.
    let settings = service.settings_store();
    settings.apply_patch(
        &json!({"providerInstances":{"test":{"driver":"antigravity","enabled":true,
        "config":{"binaryPath":home.0.join("missing.exe")}}}}),
    )?;
    let (config, mut events) = broadcast::channel(8);
    let setup = Arc::new(Installation::default());
    let job = || Job {
        home: home.0.clone(),
        id: "test".into(),
        settings: settings.clone(),
        shell: service.shell_store(),
        config: config.clone(),
        auth: Default::default(),
        setup_gate: Default::default(),
    };
    let (initial, mut changes) = setup.start(job(), None)?;
    assert!(setup.start(job(), None).is_err());
    setup.cancel(field(&initial, "operationId")?)?;
    tokio::time::timeout(Duration::from_secs(10), changes.changed()).await??;
    let final_state = changes.borrow().clone();
    assert_eq!(final_state["phase"], "cancelled");
    assert_eq!(final_state["operationId"], initial["operationId"]);
    assert!(setup.active.lock().is_none());
    assert_eq!(events.try_recv()?["type"], "providerStatuses");
    assert!(
        await_update(&home.0, &settings, initial, &mut changes)
            .await
            .is_err()
    );
    assert!(!home.0.join("tools/antigravity-acp").exists());
    Ok(())
}
