use super::*;
use crate::{GatewayRouter, auth::sign_dpop_proof};
use coop_contracts::MOBILE_ACCESS_SUBJECT;
use p256::ecdsa::SigningKey;
use reqwest::{Client, RequestBuilder};

const SESSION: &str = "/api/auth/session";
const BROWSER: &str = "/api/auth/browser-session";
const TICKET: &str = "/api/auth/websocket-ticket";
const MEDIA: &str = "/api/auth/websocket-ticket/media";
const SHELL: &str = "/api/orchestration/shell";
const PREVIEW: &str = "/api/preview-stream/download";
const OAUTH: &str = "/oauth/token";

struct Gateway {
    state: Arc<GatewayState>,
    client: Client,
    origin: String,
}

async fn with_gateway(checks: impl AsyncFnOnce(Gateway) -> TestResult) -> TestResult {
    let dir = Dir::create()?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let state = state(&dir, Arc::new(Serve(AtomicBool::new(false), addr.port())))?;
    state.origin_guard.write().bound_port = Some(addr.port());
    let router = GatewayRouter::build(state.clone());
    let server = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    );
    let gateway = Gateway {
        state,
        client: Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()?,
        origin: format!("http://{addr}"),
    };
    tokio::select! {
        result = checks(gateway) => result,
        result = async { server.await } => Err(format!("gateway stopped: {result:?}").into()),
    }
}

impl Gateway {
    fn get(&self, path: &str) -> RequestBuilder {
        self.client.get(format!("{}{path}", self.origin))
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.client.post(format!("{}{path}", self.origin))
    }

    async fn control(&self, action: &str) -> TestResult<Value> {
        success(
            self.post("/api/desktop/mobile-access")
                .bearer_auth(
                    self.state
                        .desktop_mobile_token
                        .as_deref()
                        .ok_or("desktop token")?,
                )
                .json(&json!({"action":action})),
        )
        .await
    }

    async fn pairing_code(&self) -> TestResult<String> {
        let pair = self.control("pair").await?;
        Ok(pair["pairing"]["url"]
            .as_str()
            .and_then(|url| url.strip_prefix("https://pc.tail.ts.net/pair#token="))
            .ok_or("mobile pairing URL")?
            .to_owned())
    }
}

fn tailnet(request: RequestBuilder) -> RequestBuilder {
    request
        .header("host", "pc.tail.ts.net")
        .header("x-forwarded-proto", "https")
        .header("tailscale-user-login", "a@example.com")
}

async fn success(request: RequestBuilder) -> TestResult<Value> {
    let response = request.send().await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        response.url().path()
    );
    Ok(response.json().await?)
}

async fn forbidden(request: RequestBuilder) -> TestResult {
    let response = request.send().await?;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "{}",
        response.url().path()
    );
    Ok(())
}

#[tokio::test]
async fn session_distinguishes_local_clients_from_unauthenticated_phone_transport() -> TestResult {
    with_gateway(async |gateway| {
        assert_eq!(gateway.control("enable").await?["enabled"], true);
        // Same-origin browser GETs may omit Origin. The paired login is still required.
        let local = success(gateway.get(SESSION)).await?;
        let phone = success(tailnet(gateway.get(SESSION))).await?;
        let wrong_login = success(
            gateway
                .get(SESSION)
                .header("host", "pc.tail.ts.net")
                .header("x-forwarded-proto", "https")
                .header("tailscale-user-login", "other@example.com"),
        )
        .await?;
        for session in [&local, &wrong_login, &phone] {
            assert_eq!(session["authenticated"], false);
        }
        assert_eq!(local["mobileAccess"], false);
        assert_eq!(wrong_login["mobileAccess"], false);
        assert_eq!(phone["mobileAccess"], true);

        let (token, claims) = gateway.state.auth.issue_session(
            "desktop-local",
            vec!["admin".into()],
            "bearer-access-token",
            None,
            false,
            unix_now_secs(),
        )?;
        let via_tailnet = success(tailnet(gateway.get(SESSION).bearer_auth(&token))).await?;
        assert_eq!(via_tailnet["authenticated"], true);
        assert_eq!(via_tailnet["mobileAccess"], false);
        for enabled in [true, false] {
            if !enabled {
                assert_eq!(gateway.control("disable").await?["enabled"], false);
            }
            let desktop = success(gateway.get(SESSION).bearer_auth(&token)).await?;
            assert_eq!(desktop["authenticated"], true);
            assert_eq!(desktop["sessionId"], claims.sid);
            assert_eq!(desktop["mobileAccess"], false);
            for field in ["permissions", "scopes"] {
                assert!(
                    desktop[field]
                        .as_array()
                        .is_some_and(|scopes| scopes.iter().any(|s| s == "filesystem:read"))
                );
            }
            success(gateway.get(SHELL).bearer_auth(&token)).await?;
            success(gateway.post(TICKET).bearer_auth(&token)).await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mobile_disable_blocks_existing_cookies_and_media_tickets() -> TestResult {
    with_gateway(async |gateway| {
        gateway.control("enable").await?;
        let code = gateway.pairing_code().await?;
        let response = tailnet(gateway.post(BROWSER))
            .header("origin", "https://pc.tail.ts.net")
            .json(&json!({"credential":code}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get("set-cookie")
            .ok_or("session cookie")?
            .to_str()?
            .split_once(';')
            .ok_or("cookie attributes")?
            .0
            .to_owned();
        let paired = response.json::<Value>().await?;
        assert_eq!(paired["subject"], MOBILE_ACCESS_SUBJECT);
        let mobile = |request: RequestBuilder| request.header("cookie", &cookie);
        let via_tailnet = success(tailnet(mobile(gateway.get(SESSION)))).await?;
        assert_eq!(via_tailnet["authenticated"], true);
        assert_eq!(via_tailnet["mobileAccess"], true);
        let files = || {
            tailnet(mobile(gateway.post("/api/mobile/files")))
                .header("origin", "https://pc.tail.ts.net")
                .json(&json!({"action":"roots"}))
        };
        let ticket = success(mobile(gateway.post(MEDIA))).await?;
        let media = ticket["ticket"].as_str().ok_or("media ticket")?;
        let preview = || gateway.get(PREVIEW).query(&[("wsTicket", media)]);
        // With a valid ticket the request reaches the missing-tab check.
        assert_eq!(preview().send().await?.status(), StatusCode::NOT_FOUND);
        for action in [None, Some("disable"), Some("enable")] {
            if let Some(action) = action {
                gateway.control(action).await?;
            }
            // Use loopback to keep the disabled tailnet origin guard from masking auth failures.
            let session = success(mobile(gateway.get(SESSION))).await?;
            let active = action != Some("disable");
            assert_eq!(session["authenticated"], active);
            assert_eq!(session["mobileAccess"], active);
            if active {
                assert_eq!(session["sessionId"], paired["sessionId"]);
                success(mobile(gateway.post(TICKET))).await?;
                success(mobile(gateway.get(SHELL))).await?;
                success(files()).await?;
            } else {
                assert!(session.get("sessionId").is_none());
                forbidden(mobile(gateway.post(TICKET))).await?;
                forbidden(mobile(gateway.post(MEDIA))).await?;
                forbidden(mobile(gateway.get(SHELL))).await?;
                forbidden(mobile(gateway.get("/api/projects"))).await?;
                forbidden(mobile(gateway.get("/api/assets/example.png"))).await?;
                forbidden(mobile(gateway.post("/api/attachments/upload/example"))).await?;
                forbidden(mobile(gateway.get("/api/voice/status"))).await?;
                forbidden(mobile(gateway.get(PREVIEW))).await?;
                forbidden(preview()).await?;
                forbidden(files()).await?;
            }
        }
        gateway.control("revokeAll").await?;
        assert_eq!(
            success(mobile(gateway.get(SESSION))).await?["authenticated"],
            false
        );
        Ok(())
    })
    .await
}

fn asset_transport() -> TestResult<(Extensions, HeaderMap)> {
    let mut extensions = Extensions::new();
    extensions.insert(peer_address());
    let mut headers = HeaderMap::new();
    headers.insert("host", "pc.tail.ts.net".parse()?);
    headers.insert("origin", "https://pc.tail.ts.net".parse()?);
    headers.insert("x-forwarded-proto", "https".parse()?);
    headers.insert("tailscale-user-login", "a@example.com".parse()?);
    Ok((extensions, headers))
}

#[tokio::test]
async fn signed_mobile_transfers_recheck_the_issuer_without_a_cookie() -> TestResult {
    use crate::attachments::{AttachmentStore, create_asset_url, gateway_asset, gateway_upload};
    use axum::{body::Body, http::Method};
    let dir = Dir::create()?;
    let state = state(&dir, Arc::new(Serve::default()))?;
    let root = dir.0.join("project");
    std::fs::create_dir(&root)?;
    let shell = ShellStore::new(state.auth.sqlite.clone(), dir.0.clone());
    shell.mutate_project(&json!({"type":"project.create","projectId":"p","workspaceRoot":root}))?;
    shell.launch_thread(&json!({"threadId":"t","projectId":"p","title":"test"}))?;
    command(&state, json!({"action":"enable"})).await?;
    let (extensions, headers) = asset_transport()?;
    let store = Arc::new(AttachmentStore::open(&dir.0)?);
    let now = unix_now_secs();
    let (_, claims) = state.auth.issue_session(
        MOBILE_ACCESS_SUBJECT,
        vec!["orchestration:read".into()],
        "browser-session-cookie",
        None,
        false,
        now,
    )?;
    let session = state.auth.load_active_session_by_id(&claims.sid, now)?;
    let upload = store.mint_upload(
        &json!({"name":"file.png","mimeType":"image/png","sizeBytes":3}),
        Some(&session),
    )?;
    let token = upload["relativeUrl"]
        .as_str()
        .and_then(|url| url.strip_prefix("/api/attachments/upload/"))
        .ok_or("upload URL")?;
    let post = || {
        gateway_upload(
            store.clone(),
            token.into(),
            HeaderMap::new(),
            Body::from("abc"),
            Some(&state),
        )
    };
    assert_eq!(post().await.status(), StatusCode::NO_CONTENT);
    let mint = async |id: &Value| {
        create_asset_url(
            &store,
            &state.auth.sqlite,
            Some(&state.mobile_files),
            &session,
            &json!({"resource":{"_tag":"attachment","attachmentId":id}}),
        )
        .await
    };
    assert!(mint(&upload["attachmentId"]).await.is_err());
    let mut items = json!([{"id":upload["attachmentId"],"type":"image","name":"file.png","mimeType":"image/png","sizeBytes":3}]);
    store
        .claim_pending("t", &mut items, None, &Default::default())?
        .commit();
    let id = items[0]["id"].clone();
    assert!(mint(&id).await.is_err());
    state.auth.sqlite.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages
            (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
            VALUES ('m','t','user',0,'t','t',?1)",
            [json!({"attachments":items}).to_string()],
        )?;
        Ok(())
    })?;
    let asset = mint(&id).await?;
    let path = asset["relativeUrl"]
        .as_str()
        .and_then(|url| url.strip_prefix("/api/assets/"))
        .ok_or("asset URL")?;
    let get = || {
        gateway_asset(
            store.clone(),
            Method::GET,
            path.into(),
            headers.clone(),
            Some((&state, &extensions)),
        )
    };
    let calls = || store.resolve_calls.load(Ordering::Relaxed);
    let mut wrong_login = headers.clone();
    wrong_login.insert("tailscale-user-login", "other@example.com".parse()?);
    let mut wrong_origin = headers.clone();
    wrong_origin.insert("origin", "https://wrong.example".parse()?);
    for untrusted in [HeaderMap::new(), wrong_login, wrong_origin] {
        let wrong = gateway_asset(
            store.clone(),
            Method::GET,
            path.into(),
            untrusted,
            Some((&state, &extensions)),
        )
        .await;
        assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
    }
    let desktop =
        store.create_asset_url(&json!({"resource":{"_tag":"attachment","attachmentId":id}}))?;
    let desktop_path = desktop["relativeUrl"]
        .as_str()
        .and_then(|url| url.strip_prefix("/api/assets/"))
        .ok_or("desktop URL")?;
    let desktop_response = gateway_asset(
        store.clone(),
        Method::GET,
        desktop_path.into(),
        headers.clone(),
        Some((&state, &extensions)),
    )
    .await;
    assert_eq!(desktop_response.status(), StatusCode::FORBIDDEN);
    let invalid = gateway_asset(
        store.clone(),
        Method::GET,
        format!("x{path}"),
        headers.clone(),
        Some((&state, &extensions)),
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::NOT_FOUND);
    assert_eq!(calls(), 0);
    let mut image_headers = headers.clone();
    image_headers.remove("origin");
    image_headers.insert("sec-fetch-site", "same-origin".parse()?);
    let request = async |h| {
        gateway_asset(
            store.clone(),
            Method::GET,
            path.into(),
            h,
            Some((&state, &extensions)),
        )
        .await
    };
    assert_eq!(
        request(image_headers.clone()).await.status(),
        StatusCode::OK
    );
    image_headers.insert("sec-fetch-site", "cross-site".parse()?);
    assert_eq!(request(image_headers).await.status(), StatusCode::FORBIDDEN);
    let mut foreign = headers.clone();
    foreign.insert("origin", "https://foreign.invalid".parse()?);
    assert_eq!(request(foreign).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls(), 1);
    let started = get().await;
    assert_eq!(started.status(), StatusCode::OK);
    assert_eq!(calls(), 2);
    command(&state, json!({"action":"disable"})).await?;
    assert_eq!(post().await.status(), StatusCode::FORBIDDEN);
    assert_eq!(get().await.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls(), 2);
    command(&state, json!({"action":"enable"})).await?;
    assert!(axum::body::to_bytes(started.into_body(), 10).await.is_err());
    assert_eq!(
        axum::body::to_bytes(get().await.into_body(), 10).await?,
        "abc"
    );
    let started = get().await;
    state.auth.sqlite.submit_write(|tx| {
        tx.execute(
            "DELETE FROM orchestration_v2_projection_messages WHERE message_id='m'",
            [],
        )?;
        Ok(())
    })?;
    let hidden = get().await;
    assert_eq!(hidden.status(), invalid.status());
    assert_eq!(
        axum::body::to_bytes(hidden.into_body(), 32).await?,
        axum::body::to_bytes(invalid.into_body(), 32).await?
    );
    assert!(mint(&id).await.is_err());
    let before = calls();
    assert!(state.auth.revoke_session(&claims.sid, now)?);
    assert!(axum::body::to_bytes(started.into_body(), 10).await.is_err());
    assert_eq!(get().await.status(), StatusCode::FORBIDDEN);
    assert_eq!(calls(), before);
    assert_eq!(post().await.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn disabled_mobile_rejects_pairing_and_dpop_renewal() -> TestResult {
    with_gateway(async |gateway| {
        gateway.control("enable").await?;
        let key = SigningKey::random(&mut rand::rngs::OsRng);
        let oauth = |jti: &str| -> TestResult<RequestBuilder> {
            let htu = format!("{}{OAUTH}", gateway.origin);
            let (proof, _) = sign_dpop_proof(&key, jti, "POST", &htu, unix_now_secs(), None)?;
            Ok(gateway.post(OAUTH).header("dpop", proof))
        };
        let code = gateway.pairing_code().await?;
        let issued = success(oauth("pair")?.json(&json!({"credential":code}))).await?;
        assert_eq!(issued["token_type"], "DPoP");
        let renewal =
            json!({"subject_token_type":"access_token","subject_token":issued["access_token"]});
        let outstanding = gateway.pairing_code().await?;
        gateway.control("disable").await?;
        forbidden(oauth("renew-disabled")?.json(&renewal)).await?;
        // Simulate a still-valid persisted link, independent of disable's cleanup.
        let (_, pending) = gateway.state.auth.create_pairing_credential(
            MOBILE_ACCESS_SUBJECT,
            &["orchestration:read".into()],
            180,
            None,
            unix_now_secs(),
        )?;
        let body = json!({"credential":pending});
        forbidden(gateway.post(BROWSER).json(&body)).await?;
        forbidden(oauth("pair-disabled")?.json(&body)).await?;
        gateway.control("enable").await?;
        let stale = gateway
            .post(BROWSER)
            .json(&json!({"credential":outstanding}))
            .send()
            .await?;
        assert_eq!(stale.status(), StatusCode::UNAUTHORIZED);
        // Failed exchanges while disabled must not consume the one-time credential.
        assert_eq!(
            success(gateway.post(BROWSER).json(&body)).await?["subject"],
            MOBILE_ACCESS_SUBJECT
        );
        assert_eq!(
            success(oauth("renew-enabled")?.json(&renewal)).await?["token_type"],
            "DPoP"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn signed_mobile_assets_follow_live_scratch_and_project_grants() -> TestResult {
    use crate::attachments::{AttachmentStore, create_asset_url, gateway_asset};
    use axum::{body::to_bytes, http::Method};
    use futures_util::StreamExt;
    use std::fs;

    let dir = Dir::create()?;
    let state = state(&dir, Arc::new(Serve::default()))?;
    command(&state, json!({"action":"enable"})).await?;
    let (extensions, headers) = asset_transport()?;
    let store = Arc::new(AttachmentStore::open(&dir.0)?);
    let now = unix_now_secs();
    let (_, claims) = state.auth.issue_session(
        MOBILE_ACCESS_SUBJECT,
        vec!["orchestration:read".into()],
        "browser-session-cookie",
        None,
        false,
        now,
    )?;
    let session = state.auth.load_active_session_by_id(&claims.sid, now)?;
    let db = &state.auth.sqlite;
    let files = &state.mobile_files;
    let mint = async |resource: Value| {
        create_asset_url(
            &store,
            db,
            Some(files),
            &session,
            &json!({"resource":resource}),
        )
        .await
    };
    let get = async |url: &Value| -> TestResult<axum::response::Response> {
        let path = url["relativeUrl"]
            .as_str()
            .and_then(|url| url.strip_prefix("/api/assets/"))
            .ok_or("asset URL")?;
        Ok(gateway_asset(
            store.clone(),
            Method::GET,
            path.into(),
            headers.clone(),
            Some((&state, &extensions)),
        )
        .await)
    };

    let scratch = dir.0.join("scratch");
    let cwd = scratch.join("draft-12345678");
    fs::create_dir_all(&cwd)?;
    fs::write(cwd.join("image.png"), b"shared")?;
    fs::write(scratch.join("icon.png"), b"icon")?;
    fs::write(cwd.join(".env"), b"hidden")?;
    fs::write(cwd.join("video.mp4"), vec![1; 256 * 1024])?;
    let outside = dir.0.join("outside.png");
    fs::write(&outside, b"private")?;
    let draft = json!({"_tag":"draft-workspace-file","cwd":cwd,"path":"./image.png"});
    assert!(mint(draft.clone()).await.is_err());
    // No-project chats create the scratch project after mobile access is enabled.
    let project = scratch.clone();
    let checkout = cwd.clone();
    db.submit_write(move |tx| {
        tx.execute("INSERT INTO projection_projects
            (project_id,title,workspace_root,scripts_json,created_at,updated_at,favicon_path)
            VALUES ('proj_scratch','Scratch',?1,'[]','t','t','icon.png')", [project.to_string_lossy()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_threads
            (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES ('12345678','proj_scratch','draft','codex','default','default','t','t',?1)", [json!({"worktreePath":checkout}).to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
            VALUES ('i','12345678',1,'dynamic_tool','completed','t',?1)",
            [json!({"output":{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}}).to_string()])?;
        Ok(())
    })?;
    let media = |path: Value| json!({"_tag":"media-file","path":path,"threadId":"12345678","disposition":"attachment"});
    let workspace = json!({"_tag":"workspace-file","threadId":"12345678","path":"./image.png"});
    let icon = json!({"_tag":"project-favicon","cwd":scratch});
    let tool = json!({"_tag":"tool-output-image","threadId":"12345678","itemId":"i","index":0});
    let image = mint(workspace.clone()).await?;
    for name in ["page.html", "vector.svg"] {
        fs::write(cwd.join(name), b"<script>void 0</script>")?;
        let asset = mint(media(json!(name))).await?;
        let response = get(&asset).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let policy = response.headers()["content-security-policy"].to_str()?;
        assert!(policy.contains("sandbox;") && policy.contains("script-src 'none'"));
        assert!(!policy.contains("allow-scripts"));
    }
    let snapshot = files.config_snapshot();
    let mut urls = vec![image];
    for resource in [
        draft.clone(),
        icon.clone(),
        tool.clone(),
        media(json!("image.png")),
    ] {
        urls.push(mint(resource).await?);
    }
    for url in urls.iter().cycle().take(10) {
        let response = get(url).await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!to_bytes(response.into_body(), 20).await?.is_empty());
        assert!(Arc::ptr_eq(&snapshot, &files.config_snapshot()));
    }
    let mut denial = None;
    for resource in [
        media(json!(outside)),
        media(json!(".env")),
        media(json!("../icon.png")),
        json!({"_tag":"draft-workspace-file","cwd":cwd,"path":outside}),
        json!({"_tag":"workspace-file","threadId":"12345678","path":outside}),
        json!({"_tag":"tool-output-image","threadId":"missing","itemId":"i","index":0}),
        media(json!("missing.png")),
        json!({"_tag":"attachment","attachmentId":"missing"}),
    ] {
        let error = mint(resource.clone())
            .await
            .err()
            .ok_or("unexpected asset grant")?;
        let wire = crate::ws_rpc_window::encode_exit_failure_json(&json!("1"), &error)
            .ok_or("missing wire failure")?;
        assert_eq!(denial.get_or_insert_with(|| wire.clone()), &wire);
    }
    fs::hard_link(cwd.join("image.png"), cwd.join("alias.png"))?;
    assert!(mint(workspace.clone()).await.is_err());
    assert_eq!(get(&urls[0]).await?.status(), StatusCode::NOT_FOUND);
    fs::remove_file(cwd.join("alias.png"))?;

    let video = mint(media(json!("video.mp4"))).await?;
    let mut stream = get(&video).await?.into_body().into_data_stream();
    assert_eq!(
        stream.next().await.ok_or("missing first chunk")??.len(),
        64 * 1024
    );
    state.auth.notify_mobile_disabled();
    assert!(stream.next().await.is_some_and(|part| part.is_err()));

    db.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_threads SET deleted_at='t' WHERE thread_id='12345678'", [])?;
        Ok(())
    })?;
    assert!(mint(tool.clone()).await.is_err());
    assert_eq!(get(&urls[3]).await?.status(), StatusCode::NOT_FOUND);
    db.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_threads SET deleted_at=NULL WHERE thread_id='12345678'", [])?;
        tx.execute("UPDATE projection_projects SET deleted_at='t' WHERE project_id='proj_scratch'", [])?;
        Ok(())
    })?;
    for url in &urls {
        assert_eq!(get(url).await?.status(), StatusCode::NOT_FOUND);
    }
    for resource in [workspace, icon, tool, draft] {
        assert!(mint(resource).await.is_err());
    }
    Ok(())
}
