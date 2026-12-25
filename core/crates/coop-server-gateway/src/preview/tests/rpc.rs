use super::*;
use crate::{GatewayError, ws_rpc::WsRpcOutcome, ws_rpc_shell_store::ShellStore};
use axum::{Json, Router, routing::get};
use coop_sqlite::SqliteKernel;
use tokio::net::TcpListener;

fn caller(id: &str, scopes: &[&str]) -> AuthenticatedSession {
    AuthenticatedSession {
        session_id: id.into(),
        subject: "test".into(),
        scopes: scopes.iter().copied().map(String::from).collect(),
        method: "browser-session-cookie".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: unix_now_secs() + 60,
        renewable: false,
    }
}

#[tokio::test]
async fn desktop_reports_require_the_opening_session_and_publish_ordered_events() -> ResultTest {
    let home = super::transport::TestRoot::new()?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("db.sqlite"))?);
    let settings = Arc::new(SettingsStore::open(&home.0));
    let shell = ShellStore::new(db.clone(), home.0.clone());
    shell.dispatch_command(&json!({"type":"thread.create","commandId":"new","projectId":"p","threadId":"t","title":"A"}))?;
    let owner = caller("first", &["orchestration:read", "preview:operate"]);
    let reader = caller("second", &["orchestration:read"]);
    let WsRpcOutcome::LiveStream { mut rx, .. } = dispatch(
        &settings,
        &db,
        "subscribePreviewEvents",
        &json!({}),
        &reader,
    )
    .await?
    else {
        return Err("no events".into());
    };
    let profiles = json!({"profiles":[{"kind":"persistent","id":"desk","name":"Desktop"}],"defaultProfileId":"desk"});
    dispatch(&settings, &db, "preview.reportProfiles", &profiles, &owner).await?;
    let open = json!({"threadId":"t","runtime":"desktop","url":"https://example.invalid/"});
    assert!(matches!(
        dispatch(&settings, &db, "preview.open", &open, &reader).await,
        Err(GatewayError::Forbidden { .. })
    ));
    let WsRpcOutcome::Unary(tab) = dispatch(&settings, &db, "preview.open", &open, &owner).await?
    else {
        return Err("no tab".into());
    };
    let id = &tab["tabId"];
    assert_eq!(tab["profileId"], "desk");
    assert_eq!(rx.recv().await.ok_or("opened")?["snapshot"], tab);
    let status = json!({"threadId":"t","tabId":id,"navStatus":{"_tag":"Success","url":"https://example.invalid/","title":"Hello"},"canGoBack":true,"canGoForward":false});
    assert!(
        dispatch(
            &settings,
            &db,
            "preview.reportStatus",
            &status,
            &caller("third", &["preview:operate"])
        )
        .await
        .is_err()
    );
    dispatch(&settings, &db, "preview.reportStatus", &status, &owner).await?;
    let changed = rx.recv().await.ok_or("navigated")?;
    assert_eq!(changed["type"], "navigated");
    assert_eq!(changed["snapshot"]["navStatus"], status["navStatus"]);
    let resize =
        json!({"threadId":"t","tabId":id,"viewport":{"_tag":"freeform","width":720,"height":480}});
    dispatch(&settings, &db, "preview.resize", &resize, &owner).await?;
    assert_eq!(
        rx.recv().await.ok_or("resize")?["snapshot"]["viewport"],
        resize["viewport"]
    );
    let adjust = json!({"threadId":"t","tabId":id,"colorScheme":"dark","hardReload":true});
    dispatch(&settings, &db, "preview.adjust", &adjust, &owner).await?;
    assert_eq!(
        rx.recv().await.ok_or("adjust")?["request"]["hardReload"],
        true
    );
    dispatch(
        &settings,
        &db,
        "preview.close",
        &json!({"threadId":"t","tabId":id}),
        &owner,
    )
    .await?;
    let closed = rx.recv().await.ok_or("closed")?;
    let WsRpcOutcome::Unary(list) = dispatch(
        &settings,
        &db,
        "preview.list",
        &json!({"threadId":"t"}),
        &reader,
    )
    .await?
    else {
        return Err("no list".into());
    };
    assert_eq!(list["sessions"], json!([]));
    assert_eq!(list["revision"], closed["revision"]);
    Ok(())
}

#[tokio::test]
async fn local_hub_sessions_are_thread_scoped_and_saved_gateway_tokens_are_origin_bound()
-> ResultTest {
    let home = super::transport::TestRoot::new()?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("db.sqlite"))?);
    let settings = Arc::new(SettingsStore::open(&home.0));
    let shell = ShellStore::new(db.clone(), home.0.clone());
    shell.dispatch_command(&json!({"type":"thread.create","commandId":"new","projectId":"p","threadId":"t","title":"A"}))?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let hub=Router::new().route("/api/devices",get(||async{
        Json(json!({"simulators":[],"emulators":[{"id":"emulator-5554","name":"Pixel","version":"14","physical":false,"platform":"android","booted":true}]}))
    })).route("/v1/identity",get(|headers:HeaderMap|async move{
        if headers["authorization"]!="Bearer fixture"{return StatusCode::FORBIDDEN.into_response()}
        Json(json!({"name":"fixture-agent","role":"agent"})).into_response()
    }));
    let server = tokio::spawn(async move { axum::serve(listener, hub).await });
    let auth = Arc::new(crate::AuthService::new(
        db.clone(),
        Arc::new(coop_server_runtime::ServerSecretStore::new(
            home.0.join("userdata/secrets"),
        )?),
        "test",
        None,
        None,
    )?);
    let _ = settings.hub.set(Arc::new(crate::DeviceHubProxy::new(
        auth,
        Some(url.clone()),
    )));
    let user = caller(
        "owner",
        &[
            "settings:write",
            "orchestration:read",
            "orchestration:operate",
        ],
    );
    let WsRpcOutcome::LiveStream {
        mut rx,
        initial_chunks,
        ..
    } = dispatch(&settings, &db, "subscribeDeviceState", &json!({}), &user).await?
    else {
        return Err("no stream".into());
    };
    assert_eq!(initial_chunks[0]["hostStatus"], "disabled");
    dispatch(
        &settings,
        &db,
        "device.configure",
        &json!({"enabled":true}),
        &user,
    )
    .await?;
    assert_eq!(
        rx.recv().await.ok_or("missing update")?["hostStatus"],
        "ready"
    );
    let payload = json!({"threadId":"t","platform":"android","deviceId":"emulator-5554"});
    dispatch(&settings, &db, "device.open", &payload, &user).await?;
    assert_eq!(
        rx.recv().await.ok_or("open")?["sessions"][0]["deviceId"],
        "emulator-5554"
    );
    dispatch(&settings, &db, "device.close", &payload, &user).await?;
    assert_eq!(rx.recv().await.ok_or("close")?["sessions"], json!([]));
    settings.apply_patch(
        &json!({"simlockDeviceHosts":[{"id":"host","gatewayUrl":url,"agentToken":"fixture"}]}),
    )?;
    let WsRpcOutcome::Unary(identity) = dispatch(
        &settings,
        &db,
        "device.simlockIdentity",
        &json!({"gatewayUrl":url,"hostId":"host"}),
        &user,
    )
    .await?
    else {
        return Err("no identity".into());
    };
    assert_eq!(identity["tokenSource"], "settings");
    assert_eq!(identity["signedInAs"], "fixture-agent");
    assert!(
        settings
            .simlock_credential("host", &reqwest::Url::parse("https://other.invalid")?)?
            .is_none()
    );
    server.abort();
    let _ = server.await;
    Ok(())
}

#[tokio::test]
async fn device_configuration_refreshes_settings_subscribers_and_rejects_unprivileged_changes() -> ResultTest {
    use crate::ws_rpc_window::WsRpcDispatcher;
    let home = super::transport::TestRoot::new()?;
    let gateway = crate::LiveWsRpcDispatcher::new(
        crate::LiveWsRpcConfig {
            environment_id: "local".into(),
            home_dir: home.0.clone(),
            cwd: home.0.to_string_lossy().into_owned(),
            server_mode: crate::ServerMode::Web,
            bind_host: "127.0.0.1".into(),
            cookie_name: "probe".into(),
        },
        Arc::new(SqliteKernel::open(&home.0.join("db.sqlite"))?),
        Default::default(),
    );
    let user = caller("settings", &["orchestration:read", "settings:write"]);
    let reader = caller("read", &["orchestration:read"]);
    let WsRpcOutcome::LiveStream { mut rx, .. } = gateway.dispatch("subscribeServerConfig", json!({}), &user).await? else {
        return Err("missing configuration stream".into());
    };
    let configure = |session| gateway.dispatch("device.configure", json!({"enabled": true}), session);
    assert!(matches!(configure(&reader).await, Err(GatewayError::Forbidden { .. })));
    assert_eq!(gateway.settings_store().snapshot()["enableDeviceSupport"], false);
    configure(&user).await?;
    let notice = rx.recv().await.ok_or("configuration stream closed")?;
    assert_eq!(notice["type"], "settingsUpdated");
    assert_eq!(notice["payload"]["settings"]["enableDeviceSupport"], true);
    #[cfg(windows)]
    {
        let operator = caller("operator", &["terminal:operate"]);
        let result = gateway.dispatch("preview.stopLocalServer", json!({"pid": std::process::id(), "port": 1}), &operator).await;
        assert!(matches!(result, Err(GatewayError::ServiceUnavailable { reason }) if reason.contains("unsupported")));
    }
    Ok(())
}
