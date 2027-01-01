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

#[test]
fn picker_shares_input_only_with_its_session_and_excludes_agent() -> ResultTest {
    let tab = Tab::local("thread", "owner", "profile");
    let stream = tab.interactive_control("alice").ok_or("stream")?;
    let picker = tab.interactive_control("alice").ok_or("picker")?;
    assert!(Arc::ptr_eq(&stream, &picker));
    assert!(tab.interactive_control("bob").is_none());
    drop(stream);
    assert!(tab.controlled.try_acquire().is_err());
    drop(picker);
    let agent = tab.controlled.try_acquire()?;
    assert!(tab.interactive_control("alice").is_none());
    drop(agent);
    assert!(tab.interactive_control("bob").is_some());
    Ok(())
}

#[tokio::test]
async fn picker_authorizes_both_operations_and_rejects_script_injection() -> ResultTest {
    let home = super::transport::TestRoot::new()?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("db.sqlite"))?);
    let settings = Arc::new(SettingsStore::open(&home.0));
    let shell = ShellStore::new(db.clone(), home.0.clone());
    shell.dispatch_command(&json!({"type":"thread.create","commandId":"new","projectId":"p","threadId":"t","title":"A"}))?;
    let operator = caller("owner", &["preview:operate"]);
    let reader = caller("reader", &["orchestration:read"]);
    let mut mcp = caller("mcp", &["preview:operate"]);
    mcp.is_mcp_client = true;
    let tab = Tab::local("t", "owner", "default");
    settings.preview.add(tab.clone())?;
    let valid = json!({"threadId":"t","tabId":tab.id});
    for method in ["preview.pickElement", "preview.cancelPickElement"] {
        assert!(supports(method));
        for client in [&reader, &mcp] {
            assert!(matches!(
                dispatch(&settings, &db, method, &valid, client).await,
                Err(GatewayError::Forbidden { .. })
            ));
        }
        for extra in ["expression", "method", "script", "contextId", "viewport"] {
            let mut invalid = valid.clone();
            invalid[extra] = json!("payload");
            assert!(
                matches!(dispatch(&settings,&db,method,&invalid,&operator).await,Err(GatewayError::BadRequest{reason}) if reason=="Invalid picker parameters")
            );
        }
        assert!(
            matches!(dispatch(&settings,&db,method,&valid,&operator).await,Err(GatewayError::BadRequest{reason}) if reason.contains("Desktop"))
        );
        assert!(matches!(
            dispatch(
                &settings,
                &db,
                method,
                &json!({"threadId":"missing","tabId":tab.id}),
                &operator
            )
            .await,
            Err(GatewayError::NotFound { .. })
        ));
        assert!(matches!(
            dispatch(
                &settings,
                &db,
                method,
                &json!({"threadId":"t","tabId":"missing"}),
                &operator
            )
            .await,
            Err(GatewayError::NotFound { .. })
        ));
    }
    Ok(())
}

#[tokio::test]
async fn picker_rpc_concurrent_input_cancel_and_restart() -> ResultTest {
    let home = super::transport::TestRoot::new()?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("db.sqlite"))?);
    let settings = Arc::new(SettingsStore::open(&home.0));
    let shell = ShellStore::new(db.clone(), home.0.clone());
    shell.dispatch_command(&json!({"type":"thread.create","commandId":"new","projectId":"p","threadId":"t","title":"A"}))?;
    let operator = caller("owner", &["preview:operate"]);
    let tab = Tab::open("t", "owner", home.0.join("extensions")).await?;
    settings.preview.add(tab.clone())?;
    let input = json!({"threadId":"t","tabId":tab.id});
    let _stream = tab.interactive_control("owner").ok_or("stream")?;
    tab.request("html",json!({"width":800,"html":"<body style='height:600px'><button id='save' style='margin:100px'>Save</button></body>"})).await?;
    // The picker creates a host in the shared DOM. Its cancellation function
    // must stay private to the CDP isolated world throughout both operations.
    let picker_state = || tab.request("evaluate", json!({
        "expression": "[document.querySelectorAll('[data-coop-picker-root]').length, typeof globalThis.cancelCoopPicker]"
    }));
    assert_eq!(picker_state().await?["value"], json!([0, "undefined"]));
    for cancel in [true, false] {
        let pick = dispatch(&settings, &db, "preview.pickElement", &input, &operator);
        let interact = async {
            loop {
                let state = picker_state().await?;
                assert_eq!(state["value"][1], "undefined");
                if state["value"][0] == 1 {
                    break;
                }
                assert_eq!(state["value"][0], 0);
                tokio::task::yield_now().await;
            }
            let other = caller("other", &["preview:operate"]);
            assert!(
                dispatch(&settings, &db, "preview.cancelPickElement", &input, &other)
                    .await
                    .is_err()
            );
            if cancel {
                let result = dispatch(
                    &settings,
                    &db,
                    "preview.cancelPickElement",
                    &input,
                    &operator,
                )
                .await?;
                assert!(matches!(result, WsRpcOutcome::UnaryVoid));
            } else {
                tab.request("act", json!({"action":"click","selector":"#save"}))
                    .await?;
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        let (picked, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::try_join!(
                async { pick.await.map_err(Box::<dyn std::error::Error>::from) },
                interact
            )
        })
        .await??;
        let WsRpcOutcome::Unary(value) = picked else {
            return Err("missing result".into());
        };
        assert_eq!(value.is_null(), cancel);
        assert_eq!(picker_state().await?["value"], json!([0, "undefined"]));
        if !cancel {
            assert_eq!(value["submission"], "attach");
            assert_eq!(
                value["annotation"]["elements"][0]["element"]["selector"],
                "#save"
            );
        }
    }
    tab.close_and_wait().await;
    Ok(())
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
    for default in ["default", "incognito"] {
        let report = json!({"profiles":[], "defaultProfileId":default, "recordingFrameRate":30});
        let outcome = dispatch(&settings, &db, "preview.reportProfiles", &report, &owner).await?;
        assert!(matches!(outcome, WsRpcOutcome::UnaryVoid));
    }
    let missing = json!({"profiles":[], "defaultProfileId":"missing"});
    assert!(
        dispatch(&settings, &db, "preview.reportProfiles", &missing, &owner)
            .await
            .is_err()
    );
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
async fn device_configuration_refreshes_settings_subscribers_and_rejects_unprivileged_changes()
-> ResultTest {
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
    let WsRpcOutcome::LiveStream { mut rx, .. } = gateway
        .dispatch("subscribeServerConfig", json!({}), &user)
        .await?
    else {
        return Err("missing configuration stream".into());
    };
    let configure =
        |session| gateway.dispatch("device.configure", json!({"enabled": true}), session);
    assert!(matches!(
        configure(&reader).await,
        Err(GatewayError::MissingScope {
            scope: "settings:write",
            ..
        })
    ));
    assert_eq!(
        gateway.settings_store().snapshot()["enableDeviceSupport"],
        false
    );
    configure(&user).await?;
    let notice = rx.recv().await.ok_or("configuration stream closed")?;
    assert_eq!(notice["type"], "settingsUpdated");
    assert_eq!(notice["payload"]["settings"]["enableDeviceSupport"], true);
    #[cfg(windows)]
    {
        let operator = caller("operator", &["terminal:operate"]);
        let result = gateway
            .dispatch(
                "preview.stopLocalServer",
                json!({"pid": std::process::id(), "port": 1}),
                &operator,
            )
            .await;
        assert!(
            matches!(result, Err(GatewayError::ServiceUnavailable { reason }) if reason.contains("unsupported"))
        );
    }
    Ok(())
}
