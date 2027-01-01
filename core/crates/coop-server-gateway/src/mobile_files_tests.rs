use super::*;
use crate::{
    AuthService, GatewayRouter, GatewayState,
    auth::{random_hex, unix_now_secs},
    origin_guard::OriginGuardConfig,
    tailscale::TailscaleController,
    ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub},
    ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState},
};
use axum::http::StatusCode;
use coop_contracts::MOBILE_ACCESS_SUBJECT;
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Home(PathBuf);

impl Home {
    fn new() -> TestResult<Self> {
        let dir = std::env::temp_dir().join(random_hex(16));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    fn config(&self) -> TestResult<MobileFilesConfig> {
        let path = self.0.join("Shared");
        fs::create_dir(&path)?;
        Ok(MobileFilesConfig {
            excluded_dirs: vec![path.join("Later")],
            roots: vec![MobileFileRoot {
                name: "project".into(),
                path,
            }],
            ..Default::default()
        })
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn entries(svc: &MobileFilesService, rel: &str) -> TestResult<Vec<String>> {
    let MobileFileResponse::Json(value) = svc.handle_list(None, Some(rel))? else {
        return Err("expected directory listing".into());
    };
    Ok(serde_json::from_value::<MobileFileEntries>(value)?
        .entries
        .into_iter()
        .map(|e| e.name)
        .collect())
}

#[test]
fn mobile_files_dot_names_are_exact_after_normalization() {
    for name in [
        ".gitignore",
        ".gitattributes",
        ".gitmodules",
        ".editorconfig",
        ".dockerignore",
        ".prettierignore",
        ".eslintignore",
        ".stylelintignore",
        ".npmignore",
        ".prettierrc",
        ".eslintrc",
        ".browserslistrc",
        ".nvmrc",
        ".node-version",
        ".python-version",
        ".ruby-version",
        ".tool-versions",
        ".env.example",
        ".env.sample",
        ".env.template",
    ] {
        assert!(
            !is_private_name(&format!("{}. ", name.to_ascii_uppercase())),
            "{name}"
        );
    }
    for stem in [".eslintrc", ".prettierrc"] {
        for ext in ["json", "yml", "yaml", "js", "cjs", "mjs"] {
            assert!(!is_private_name(&format!("{stem}.{ext}")));
        }
    }
    for name in [
        ".env",
        ".env.local",
        ".env.example.local",
        ".prettierrc.ts",
        ".eslintrc.js.bak",
        ".github.pem",
        ".npmrc",
        ".git",
        ".ssh",
        "foo:stream",
        "C:relative",
        "secret.KEY. ",
        "ID_RSA. ",
        "LPT1.txt",
        "SHORT~1",
    ] {
        assert!(is_private_name(name), "{name}");
    }
}

#[test]
fn mobile_files_walk_uses_name_and_type_at_every_level() -> TestResult {
    let home = Home::new()?;
    let cfg = home.config()?;
    let root = cfg.roots[0].path.clone();
    let svc = MobileFilesService::new(cfg);
    for dir in [".github", ".gitignore", ".cache", "Later", "src"] {
        fs::create_dir(root.join(dir))?;
        fs::write(root.join(dir).join("file"), b"example")?;
    }
    for name in [
        ".env",
        ".github/.npmrc",
        ".github/.ESLINTRC.YML",
        ".env.sample",
        "src/.github",
    ] {
        fs::write(root.join(name), b"example")?;
    }
    fs::hard_link(root.join("src/file"), root.join("alias"))?;
    assert_eq!(entries(&svc, "")?, [".github", "src", ".env.sample"]);
    assert_eq!(entries(&svc, ".github")?, [".ESLINTRC.YML", "file"]);
    assert!(entries(&svc, "src")?.is_empty());
    for rel in [".github/file", ".github/.ESLINTRC.YML", ".env.sample"] {
        let located = svc.handle_locate(&root.join(rel).to_string_lossy())?;
        assert_eq!(
            located,
            MobileFileResponse::Json(json!({"root":"project","path":rel,"directory":false}))
        );
        assert!(
            matches!(svc.handle_read_sync(None, Some(rel))?, MobileFileResponse::Bytes { bytes, .. } if bytes == "example")
        );
    }
    for rel in [
        ".env",
        ".github/.npmrc",
        ".gitignore/file",
        ".cache/file",
        "Later/file",
        "src/.github",
        "alias",
        "src/file",
    ] {
        assert!(
            svc.handle_locate(&root.join(rel).to_string_lossy())
                .is_err(),
            "{rel}"
        );
        assert!(svc.handle_read_sync(None, Some(rel)).is_err(), "{rel}");
        assert!(svc.handle_stat(None, Some(rel)).is_err(), "{rel}");
    }
    for rel in [".gitignore", ".cache", "Later"] {
        assert!(svc.handle_list(None, Some(rel)).is_err());
    }
    Ok(())
}

#[cfg(any(unix, windows))]
fn link_dir(link: &Path, target: &Path) -> TestResult {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "New-Item -ItemType Junction -Path $env:LINK_DIR -Target $env:TARGET_DIR -ErrorAction Stop | Out-Null"])
            .creation_flags(0x0800_0000)
            .env("LINK_DIR", link)
            .env("TARGET_DIR", target)
            .status()?;
        assert!(status.success());
    }
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn mobile_files_reject_links_and_refresh_exclusion_targets() -> TestResult {
    let home = Home::new()?;
    let cfg = home.config()?;
    let root = cfg.roots[0].path.clone();
    let svc = MobileFilesService::new(cfg);
    let real = root.join("real");
    fs::create_dir(&real)?;
    fs::write(real.join("file"), b"example")?;
    link_dir(&root.join("alias"), &real)?;
    assert_eq!(entries(&svc, "")?, ["real"]);
    assert!(
        svc.handle_locate(&root.join("alias/file").to_string_lossy())
            .is_err()
    );
    assert!(svc.handle_read_sync(None, Some("alias/file")).is_err());
    assert!(svc.open_asset(&root.join("alias/file")).is_err());
    svc.handle_read_sync(None, Some("real/file"))?;
    link_dir(&root.join("Later"), &real)?;
    assert!(entries(&svc, "")?.is_empty());
    assert!(svc.handle_list(None, Some("real")).is_err());
    assert!(
        svc.handle_locate(&real.join("file").to_string_lossy())
            .is_err()
    );
    assert!(svc.handle_read_sync(None, Some("real/file")).is_err());
    assert!(svc.open_asset(&real.join("file")).is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn mobile_files_windows_verbatim_case_and_late_exclusions() -> TestResult {
    let home = Home::new()?;
    let mut cfg = home.config()?;
    let root = fs::canonicalize(&cfg.roots[0].path)?;
    cfg.excluded_dirs = vec![root.join("LATER")];
    let svc = MobileFilesService::new(cfg);
    fs::create_dir(root.join("Later"))?;
    fs::write(root.join("Later").join("secret"), b"private")?;
    fs::write(root.join("Test.txt"), b"shared")?;
    assert_eq!(entries(&svc, "")?, ["Test.txt"]);
    assert!(svc.handle_read_sync(None, Some("later/secret")).is_err());
    for path in [root.clone(), crate::workspace_roots::strip_verbatim(&root)] {
        let upper = PathBuf::from(path.to_string_lossy().to_uppercase());
        assert!(
            svc.handle_locate(&upper.join("later").join("secret").to_string_lossy())
                .is_err()
        );
        svc.handle_locate(&upper.join("Test.txt").to_string_lossy())?;
    }
    Ok(())
}

#[tokio::test]
async fn mobile_files_http_errors_have_only_contract_codes() -> TestResult {
    let home = Home::new()?;
    let cfg = home.config()?;
    let root = &cfg.roots[0].path;
    fs::write(root.join("readme"), b"data")?;
    fs::write(root.join(".env"), b"private")?;
    let outside = home.0.join("Shared-other");
    fs::write(&outside, b"outside")?;
    let auth = Arc::new(AuthService::new(
        Arc::new(SqliteKernel::open(&home.0.join("test.sqlite"))?),
        Arc::new(ServerSecretStore::new(home.0.join("userdata/secrets"))?),
        "files-test",
        None,
        None,
    )?);
    let (token, _) = auth.issue_session(
        MOBILE_ACCESS_SUBJECT,
        vec!["orchestration:read".into()],
        "browser-session-cookie",
        None,
        false,
        unix_now_secs(),
    )?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let state = Arc::new(GatewayState {
        environment_id: "files-test".into(),
        server_port: addr.port(),
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig::default())),
        ws_rpc: Arc::new(WsRpcHub::new(
            auth.clone(),
            Arc::new(DefaultWsRpcDispatcher),
        )),
        ws_voice: Arc::new(VoiceWsState {
            auth: auth.clone(),
            backend: Arc::new(DefaultVoiceStreamBackend::default()),
        }),
        device_hub: Arc::new(DeviceHubProxy::new(auth.clone(), None)),
        auth,
        mobile_files: Arc::new(MobileFilesService::new(cfg)),
        tailscale: Arc::new(TailscaleController::system()),
        mcp_oauth: Arc::new(coop_mcp::McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: None,
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(true)),
    });
    let router = GatewayRouter::build(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });
    let client = reqwest::Client::builder().no_proxy().build()?;
    let url = format!("http://{addr}/api/mobile/files");
    let unpaired = client
        .post(&url)
        .bearer_auth(&token)
        .json(&json!({"action":"roots"}))
        .send()
        .await?;
    assert_eq!(unpaired.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        unpaired.json::<Value>().await?,
        json!({"code":"unauthorized"})
    );
    let host = "files.test.ts.net";
    let origin = format!("https://{host}");
    let login = "phone@example.test";
    *state.origin_guard.write() = OriginGuardConfig {
        desktop_mobile_access: true,
        active_tailnet_hosts: vec![host.into()],
        paired_mobile_origin: Some(origin.clone()),
        paired_mobile_login: Some(login.into()),
        ..Default::default()
    };
    let phone = || {
        client
            .post(&url)
            .header("host", host)
            .header("origin", origin.as_str())
            .header("x-forwarded-proto", "https")
            .header("tailscale-user-login", login)
    };
    let post = || phone().bearer_auth(&token);
    let read = |path: &str| post().json(&json!({"action":"read","path":path}));
    let response = read("readme").send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().contains_key("x-coop-file-revision"));
    assert_eq!(response.bytes().await?, "data");
    let locate = |path: &Path| post().json(&json!({"action":"locate","path":path}));
    let present = locate(&outside).send().await?;
    let missing = locate(&home.0.join("Shared-missing")).send().await?;
    assert_eq!(present.status(), StatusCode::NOT_FOUND);
    assert_eq!(present.status(), missing.status());
    let body = present.bytes().await?;
    assert_eq!(body, missing.bytes().await?);
    assert_eq!(body, r#"{"code":"outside_shared_roots"}"#);
    for (request, status, code) in [
        (phone(), 401, "unauthorized"),
        (post().body("{"), 400, "invalid_request"),
        (
            post().body(vec![0; MOBILE_FILES_BODY_CAP_BYTES + 1]),
            413,
            "too_large",
        ),
        (read(".env"), 404, "blocked_private_file"),
        (read("missing"), 404, "not_found"),
        (
            post().json(&json!({
                "action":"chunk", "path":"readme", "revision":"old", "length":256*1024, "offset":0
            })),
            404,
            "file_changed",
        ),
    ] {
        let response = request.send().await?;
        assert_eq!(response.status(), status, "{code}");
        assert_eq!(response.headers()["content-type"], "application/json");
        assert_eq!(response.json::<Value>().await?, json!({"code":code}));
    }
    assert_queued_read_revoked(&state, addr, phone()).await?;
    state.mobile_files.read_semaphore.close();
    let unavailable = read("readme").send().await?;
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        unavailable.json::<Value>().await?,
        json!({"code":"unavailable"})
    );
    *state.mobile_enabled.write() = false;
    let forbidden = read("readme").send().await?;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        forbidden.json::<Value>().await?,
        json!({"code":"unauthorized"})
    );
    server.abort();
    let _ = server.await;
    Ok(())
}

async fn assert_queued_read_revoked(
    state: &Arc<GatewayState>,
    addr: std::net::SocketAddr,
    phone: reqwest::RequestBuilder,
) -> TestResult {
    let (token, claims) = state.auth.issue_session(
        MOBILE_ACCESS_SUBJECT,
        vec!["orchestration:read".into()],
        "browser-session-cookie",
        None,
        false,
        unix_now_secs(),
    )?;
    let permits = state
        .mobile_files
        .read_semaphore
        .acquire_many(MAX_CONCURRENT_SHARED_FILE_READS as u32)
        .await?;
    let mut extensions = axum::http::Extensions::new();
    extensions.insert(axum::extract::ConnectInfo(addr));
    let mut read = std::pin::pin!(crate::http_desktop_handlers::mobile_files_handler(
        axum::extract::State(state.clone()),
        extensions,
        phone.bearer_auth(token).build()?.headers().clone(),
        Ok(Bytes::from_static(br#"{"action":"read","path":"readme"}"#)),
    ));
    std::future::poll_fn(|cx| {
        assert!(read.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert!(state.auth.revoke_session(&claims.sid, unix_now_secs())?);
    drop(permits);
    assert_eq!(read.await.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[test]
fn locate_filters_current_directory_only_after_rejecting_parent_segments() -> TestResult {
    let home = Home::new()?;
    let cfg = home.config()?;
    let root = cfg.roots[0].path.clone();
    fs::create_dir(root.join("dir"))?;
    fs::write(root.join("dir/photo.png"), b"test")?;
    let files = MobileFilesService::new(cfg);
    for path in [root.join("./dir/./photo.png"), root.join("dir/photo.png")] {
        let MobileFileResponse::Json(found) = files.handle_locate(path.to_str().ok_or("path")?)?
        else {
            return Err("expected locate response".into());
        };
        assert_eq!(found["path"], "dir/photo.png");
        files.open_asset(&path)?;
    }
    for path in [
        PathBuf::from("./dir/photo.png"),
        root.join("dir/../dir/photo.png"),
        root.join("../Shared/dir/photo.png"),
    ] {
        assert!(files.handle_locate(path.to_str().ok_or("path")?).is_err());
        assert!(files.open_asset(&path).is_err());
    }
    Ok(())
}
