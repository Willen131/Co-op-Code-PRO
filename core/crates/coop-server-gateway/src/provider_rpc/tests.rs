use super::*;
#[path = "acp_tests.rs"]
mod acp_tests;

#[tokio::test]
async fn provider_services_reject_missing_sessions_and_accounts()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::ws_rpc_window::WsRpcDispatcher;
    let (_fixture, service, mut caller) = fixture()?;
    for (method, args, scope) in [
        (
            "provider.uploadFeedback",
            json!({"threadId":"no-live-thread"}),
            "orchestration:operate",
        ),
        (
            "provider.consumeResetCredit",
            json!({"instanceId":"codex"}),
            "providers:manage",
        ),
        (
            "provider.auth.complete",
            json!({"instanceId":"codex","flowId":"stale","callbackUrl":"http://127.0.0.1/"}),
            "providers:manage",
        ),
        (
            "provider.chatgpt.import-profile",
            json!({"instanceId":"codex","profile":{}}),
            "providers:manage",
        ),
    ] {
        assert!(handles(method), "{method}");
        assert!(matches!(
            service.dispatch(method, args.clone(), &caller).await,
            Err(GatewayError::MissingScope { scope: missing, .. }) if missing == scope
        ));
        caller.scopes.push(scope.into());
        assert!(service.dispatch(method, args, &caller).await.is_err());
        caller.scopes.pop();
    }
    Ok(())
}

pub(super) struct Fixture(pub(super) PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn fixture() -> std::result::Result<
    (Fixture, crate::LiveWsRpcDispatcher, AuthenticatedSession),
    Box<dyn std::error::Error>,
> {
    // Keep the test store on the native temp filesystem even for a checkout
    // on a Windows mount, which may not implement Unix permission bits.
    let path = std::env::temp_dir().join(format!("acp-rpc-{}", crate::random_hex(12)));
    std::fs::create_dir(&path)?;
    let home = Fixture(path);
    std::fs::create_dir_all(home.0.join("caches/acp-registry"))?;
    let db = Arc::new(coop_sqlite::SqliteKernel::open(
        &home.0.join("test.sqlite"),
    )?);
    let service = crate::LiveWsRpcDispatcher::new(
        crate::LiveWsRpcConfig {
            environment_id: "local".into(),
            home_dir: home.0.clone(),
            cwd: home.0.to_string_lossy().into_owned(),
            server_mode: crate::ServerMode::Web,
            bind_host: "127.0.0.1".into(),
            cookie_name: "test".into(),
        },
        db,
        Default::default(),
    );
    let session = AuthenticatedSession {
        session_id: "client".into(),
        subject: "user".into(),
        scopes: vec!["orchestration:read".into()],
        method: "cookie".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    };
    Ok((home, service, session))
}

#[tokio::test]
async fn calibration_reset_preserves_other_instances_and_model_limits()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::ws_rpc_window::WsRpcDispatcher;
    let (home, service, mut caller) = fixture()?;
    let cache = home.0.join("caches/contextWindowCalibration.json");
    let row = |instance: &str, model: &str, max: u32| json!({"driver":"codex","instanceId":instance,"modelId":model,"maxTokens":max,"samples":[32768],"updatedAt":"2026-12-20T10:00:00Z"});
    let keep = row("other", "model", 50000);
    let second = row("codex", "second", 50000);
    std::fs::write(&cache,json!({"version":1,"entries":[row("codex","model",50000),row("codex","model",60000),second,keep]}).to_string())?;
    let method = "provider.resetContextCalibration";
    let request = json!({"instanceId":"codex","modelId":"Model"});
    assert!(
        service
            .dispatch(method, request.clone(), &caller)
            .await
            .is_err()
    );
    caller.scopes.push("settings:write".into());
    let WsRpcOutcome::Unary(out) = service.dispatch(method, request, &caller).await? else {
        return Err("result".into());
    };
    assert_eq!(out["clearedCount"], 2);
    let saved: Value = serde_json::from_slice(&std::fs::read(cache)?)?;
    assert_eq!(saved["entries"], json!([second, keep]));
    Ok(())
}

#[tokio::test]
async fn remove_auth_method_only_removes_an_incomplete_registration()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::{settings_secrets::provider_auth_slot, ws_rpc_window::WsRpcDispatcher};
    let (home, service, mut caller) = fixture()?;
    let store = coop_server_runtime::ServerSecretStore::new(home.0.join("userdata/secrets"))?;
    let profiles = provider_auth_slot("codex-chatgpt-registration", "codex");
    let sessions = provider_auth_slot("codex-chatgpt", "codex");
    store.set(&profiles,json!({"profiles":[{"clientId":"oaiapp_pending"},{"clientId":"oaiapp_live","subject":"owned"},{"clientId":"oaiapp_used"}],"lastClientId":"oaiapp_pending"}).to_string().as_bytes())?;
    store.set(
        &sessions,
        json!({"activeClientId":"oaiapp_used","sessions":[{"clientId":"oaiapp_used"}]})
            .to_string()
            .as_bytes(),
    )?;
    let method = "provider.auth.removeMethod";
    let args = |name: &str| json!({"instanceId":"codex","methodId":format!("chatgpt-profile:oaiapp_{name}")});
    assert!(
        service
            .dispatch(method, args("pending"), &caller)
            .await
            .is_err()
    );
    caller.scopes.push("providers:manage".into());
    let WsRpcOutcome::Unary(profile) = service
        .dispatch(
            "provider.chatgpt.reconnect-profile",
            args("pending"),
            &caller,
        )
        .await?
    else {
        return Err("reconnect".into());
    };
    assert_eq!(profile["clientId"], "oaiapp_pending");
    for name in ["live", "used", "unknown"] {
        assert!(service.dispatch(method, args(name), &caller).await.is_err());
    }
    let WsRpcOutcome::Unary(out) = service.dispatch(method, args("pending"), &caller).await? else {
        return Err("bad result".into());
    };
    assert_eq!(out["phase"], "idle");
    assert!(!out.to_string().contains("owned"));
    let saved: Value =
        serde_json::from_slice(store.get(&profiles)?.ok_or("profiles")?.expose_secret())?;
    assert_eq!(saved["profiles"].as_array().map(Vec::len), Some(2));
    assert_eq!(saved["lastClientId"], "oaiapp_live");
    Ok(())
}

#[tokio::test]
async fn registry_search_selects_host_distribution_and_protects_referenced_installs()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::ws_rpc_window::WsRpcDispatcher;
    let (home, service, mut caller) = fixture()?;
    let target = format!(
        "{}-{}",
        if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        },
        std::env::consts::ARCH
    );
    let bin = home.0.join("tools/test-agent/1.0").join(&target);
    let package = home.0.join("tools/test-agent/1.0/npm");
    for dir in [&bin, &package] {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("runner"), "fixture")?;
    }
    let row = |id: &str| {
        json!({"id":id,"name":id,"version":"1.0","description":"agent fixture",
        "distribution":{"binary":{(target.clone()):{"archive":"https://example.invalid/1.zip","cmd":"runner","sha256":"a".repeat(64)}}}})
    };
    let data = json!({"agents":[row("test-agent-two"),row("test-agent"),row("../escape")]});
    std::fs::write(
        home.0.join("caches/acp-registry/registry.json"),
        data.to_string(),
    )?;
    let WsRpcOutcome::Unary(list) = service
        .dispatch(
            "server.searchAcpRegistry",
            json!({"query":"test-agent","limit":1}),
            &caller,
        )
        .await?
    else {
        return Err("not unary".into());
    };
    assert_eq!(list["agents"][0]["id"], "test-agent");
    assert_eq!(list["agents"][0]["integrity"], "sha256");
    let input = json!({"agentId":"test-agent"});
    let uninstall = "server.uninstallAcpRegistryManagedBinary";
    assert!(
        service
            .dispatch(uninstall, input.clone(), &caller)
            .await
            .is_err()
    );
    caller.scopes.push("providers:manage".into());
    assert!(
        service
            .dispatch(uninstall, json!({"agentId":"../test-agent"}), &caller)
            .await
            .is_err()
    );
    let WsRpcOutcome::Unary(result) = service.dispatch(uninstall, input.clone(), &caller).await?
    else {
        return Err("uninstall".into());
    };
    assert_eq!(result["removed"], true);
    assert!(!bin.exists());
    assert!(package.join("runner").is_file());
    let WsRpcOutcome::Unary(result) = service.dispatch(uninstall, input, &caller).await? else {
        return Err("uninstall".into());
    };
    assert_eq!(result["removed"], false);
    Ok(())
}

#[tokio::test]
async fn streams_preserve_initial_state_and_identity_for_cancel()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("setup-{}", crate::random_hex(8)));
    let setup = install::Installation::new(&home);
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = stream(&setup.state)
    else {
        return Err("missing stream".into());
    };
    assert_eq!(initial_chunks[0]["phase"], "idle");
    let token = tokio_util::sync::CancellationToken::new();
    *setup.active.lock() = Some(("current".to_owned(), token.clone()));
    setup.state.send_modify(|v| {
        v["operationId"] = json!("current");
        v["phase"] = json!("downloading");
    });
    assert_eq!(
        rx.recv().await.ok_or("missing progress")?["phase"],
        "downloading"
    );
    assert!(setup.cancel("unrelated").is_err());
    assert!(!token.is_cancelled());
    setup.cancel("current")?;
    assert!(token.is_cancelled());
    assert!(setup.remove().is_err());
    assert!(!home.exists());
    Ok(())
}

#[test]
fn archive_rejects_links_and_ambiguous_paths() {
    assert!(install::safe_archive("bin/codex.exe\n", "-rw-r--r--\n"));
    for invalid in [
        "../x",
        "/root",
        "bin/../../x",
        "bin/thing:stream",
        "bin\\file",
        "bin//file",
    ] {
        assert!(!install::safe_archive(invalid, "-rw-r--r--"));
    }
    assert!(!install::safe_archive("bin/codex.exe", "lrwxrwxrwx"));
}

#[test]
fn login_display_rejects_untrusted_urls_and_strips_process_output() {
    assert_eq!(
        auth::authorization_url("go to https://auth.openai.com/oauth/authorize?state=s\n"),
        Some("https://auth.openai.com/oauth/authorize?state=s")
    );
    for line in [
        "https://auth.openai.com.evil.test/",
        "https://x@auth.openai.com/oauth",
        "https://example.org/",
        "http://auth.openai.com/",
    ] {
        assert!(auth::authorization_url(line).is_none());
    }
}
