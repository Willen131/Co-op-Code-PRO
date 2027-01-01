use super::*;
use crate::auth::{AuthService, random_hex};
use crate::mobile_files::{MobileFilesConfig, MobileFilesService};
use crate::origin_guard::OriginGuardConfig;
use crate::project_mutation::ProjectMutations;
use crate::tailscale::{TailscaleCommandOutput, TailscaleCommandRunner, TailscaleController};
use crate::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
use crate::ws_rpc_shell_store::ShellStore;
use crate::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_mcp::McpOAuthEngine;
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use std::{
    path::{Path, PathBuf},
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[path = "mobile_access/http_tests.rs"]
mod http;

struct Dir(PathBuf);
impl Dir {
    fn create() -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("mobile-{}", random_hex(10)));
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Serve(AtomicBool, u16);

impl Default for Serve {
    fn default() -> Self {
        Self(AtomicBool::new(false), 49152 | rand::random::<u16>())
    }
}

fn peer_address() -> ConnectInfo<SocketAddr> {
    ConnectInfo(SocketAddr::from((
        [127, 0, 0, 1],
        49152 | rand::random::<u16>(),
    )))
}

impl TailscaleCommandRunner for Serve {
    fn run<'a>(
        &'a self,
        args: &'a [&'a str],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<TailscaleCommandOutput, GatewayError>> + Send + 'a>>
    {
        Box::pin(async move {
            assert!(timeout <= Duration::from_secs(10));
            let target = format!("http://127.0.0.1:{}", self.1);
            let status = json!({"Web":{"pc.tail.ts.net:443":{"Handlers":{"/":{"Proxy":target}}}}})
                .to_string();
            let stdout = match args {
                ["status", "--json"] => {
                    r#"{"BackendState":"Running","Self":{"DNSName":"Pc.tail.ts.net.","UserID":1,"CapMap":{"https":[]}},"User":{"1":{"LoginName":"A@EXAMPLE.COM"}}}"#
                }
                ["serve", "status", "--json"] if self.0.load(Ordering::SeqCst) => &status,
                ["serve", "status", "--json"] => "null",
                ["serve", "--bg", "--https=443", url] if *url == target => {
                    self.0.store(true, Ordering::SeqCst);
                    ""
                }
                ["serve", "--https=443", "--set-path=/", "off"] => {
                    self.0.store(false, Ordering::SeqCst);
                    ""
                }
                _ => {
                    return Err(GatewayError::BadRequest {
                        reason: "unexpected command".into(),
                    });
                }
            };
            Ok(TailscaleCommandOutput {
                status_code: 0,
                stdout: stdout.to_owned(),
                stderr: String::new(),
            })
        })
    }
}

fn state(dir: &Dir, serve: Arc<Serve>) -> TestResult<Arc<GatewayState>> {
    let auth = Arc::new(AuthService::new(
        Arc::new(SqliteKernel::open(&dir.0.join("test.sqlite"))?),
        Arc::new(ServerSecretStore::new(dir.0.join("userdata/secrets"))?),
        "test",
        None,
        None,
    )?);
    Ok(Arc::new(GatewayState {
        environment_id: "test".into(),
        server_port: serve.1,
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
        mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
        tailscale: Arc::new(TailscaleController::new(serve)),
        mcp_oauth: Arc::new(McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: Some("a".repeat(64)),
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(false)),
    }))
}

async fn command(s: &Arc<GatewayState>, body: Value) -> TestResult<Value> {
    let mut ext = Extensions::new();
    ext.insert(peer_address());
    let mut headers = HeaderMap::new();
    headers.insert("host", format!("127.0.0.1:{}", s.server_port).parse()?);
    headers.insert(AUTHORIZATION, format!("Bearer {}", "a".repeat(64)).parse()?);
    let resp = desktop_mobile_access(State(s.clone()), ext, headers, Json(body)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    Ok(serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), 65536).await?,
    )?)
}

#[tokio::test]
async fn mobile_commands_control_roots_pairing_and_revocation() -> TestResult {
    let dir = Dir::create()?;
    let project = dir.0.join("project");
    let shared = dir.0.join("shared");
    std::fs::create_dir(&project)?;
    std::fs::create_dir(&shared)?;
    let serve = Arc::new(Serve::default());
    let s = state(&dir, serve.clone())?;
    ShellStore::new(s.auth.sqlite.clone(), dir.0.clone()).mutate_project(&json!({
        "type":"project.create","projectId":"p","title":"Project","workspaceRoot":project
    }))?;
    let mut headers = HeaderMap::new();
    headers.insert("host", format!("127.0.0.1:{}", s.server_port).parse()?);
    let mut ext = Extensions::new();
    ext.insert(peer_address());
    let attempt = |ext, headers| {
        desktop_mobile_access(
            State(s.clone()),
            ext,
            headers,
            Json(json!({"action":"enable"})),
        )
    };
    assert_eq!(
        attempt(ext.clone(), headers.clone()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    headers.insert(AUTHORIZATION, format!("Bearer {}", "a".repeat(64)).parse()?);
    assert_eq!(
        attempt(Extensions::new(), headers.clone()).await.status(),
        StatusCode::FORBIDDEN
    );
    headers.insert("x-forwarded-proto", "https".parse()?);
    assert_eq!(attempt(ext, headers).await.status(), StatusCode::FORBIDDEN);
    assert!(!serve.0.load(Ordering::SeqCst));
    assert_eq!(
        desktop_mobile_access_token("test-secret").as_deref(),
        Some("46b713a51ee668eca44bdb499ae8a0380686781c4d55157d644a83e4e091b18f")
    );
    assert_eq!(
        command(&s, json!({"action":"pair"})).await?["problem"],
        "requestFailed"
    );
    assert_eq!(
        command(&s, json!({"action":"detect"})).await?["status"],
        "available"
    );
    assert!(!serve.0.load(Ordering::SeqCst));
    assert_eq!(
        command(&s, json!({"action":"enable"})).await?["enabled"],
        true
    );
    assert!(serve.0.load(Ordering::SeqCst));
    assert_eq!(
        s.origin_guard.read().paired_mobile_login.as_deref(),
        Some("a@example.com")
    );
    let mut peer = Extensions::new();
    peer.insert(peer_address());
    let mut mobile = HeaderMap::new();
    mobile.insert("host", "pc.tail.ts.net".parse()?);
    mobile.insert("origin", "https://pc.tail.ts.net".parse()?);
    mobile.insert("x-forwarded-proto", "https".parse()?);
    assert!(!phone_transport(&s, &peer, &mobile));
    mobile.insert("tailscale-user-login", "a@example.com".parse()?);
    assert!(phone_transport(&s, &peer, &mobile));
    command(&s, json!({"action":"project","path":shared})).await?;
    assert_roots(&s, &[&project]).await?;
    command(&s, json!({"action":"addFolder","path":shared})).await?;
    command(&s, json!({"action":"fileMode","mode":"folders"})).await?;
    let roots = MobileFileRequest::Roots {
        root: None,
        path: None,
    };
    assert_eq!(
        s.mobile_files.handle_request(roots.clone()).await?,
        MobileFileResponse::Json(
            json!({"entries":[{"name":project,"directory":true},{"name":shared,"directory":true}]})
        )
    );
    command(&s, json!({"action":"removeFolder","path":shared})).await?;
    assert_eq!(
        s.mobile_files.handle_request(roots).await?,
        MobileFileResponse::Json(json!({"entries":[{"name":project,"directory":true}]}))
    );
    let previous = command(&s, json!({"action":"pair"})).await?;
    let pair = command(&s, json!({"action":"pair"})).await?;
    let token = pair["pairing"]["url"]
        .as_str()
        .and_then(|url| url.strip_prefix("https://pc.tail.ts.net/pair#token="))
        .ok_or("pairing URL")?;
    let now = unix_now_secs();
    let stale = previous["pairing"]["url"]
        .as_str()
        .and_then(|v| v.split_once("#token="))
        .ok_or("previous link")?
        .1;
    assert!(
        s.auth
            .exchange_pairing_credential(
                stale,
                None,
                "POST",
                "https://pc.tail.ts.net/api/auth/browser-session",
                now
            )
            .is_err()
    );
    let (_, phone) = s.auth.exchange_pairing_credential(
        token,
        None,
        "POST",
        "https://pc.tail.ts.net/api/auth/browser-session",
        now,
    )?;
    let (_, other) =
        s.auth
            .issue_session("admin", vec![], "browser-session-cookie", None, false, now)?;
    let socket = s.mobile_files.track_mobile_session(&phone.sid);
    let view = command(&s, json!({"action":"revoke","sessionId":other.sid})).await?;
    assert_eq!(view["devices"][0]["sessionId"], phone.sid);
    assert_eq!(view["devices"][0]["issuedAt"], now * 1000);
    assert_eq!(view["devices"][0]["connected"], true);
    drop(socket);
    assert_eq!(
        command(&s, json!({"action":"status"})).await?["devices"][0]["connected"],
        false
    );
    assert_eq!(
        command(&s, json!({"action":"revoke","sessionId":phone.sid})).await?["devices"],
        json!([])
    );
    let (_, second) = s.auth.issue_session(
        "mobile-access",
        vec![],
        "browser-session-cookie",
        None,
        false,
        now,
    )?;
    assert_eq!(
        command(&s, json!({"action":"revokeAll"})).await?["devices"],
        json!([])
    );
    assert!(s.auth.load_active_session_by_id(&other.sid, now).is_ok());
    assert!(s.auth.load_active_session_by_id(&second.sid, now).is_err());
    command(&s, json!({"action":"autoClose","enabled":false})).await?;
    assert_eq!(
        command(&s, json!({"action":"shutdown"})).await?["enabled"],
        true
    );
    drop(s);
    let s = state(&dir, serve.clone())?;
    restore_mobile_access(&s).await?;
    let restored = command(&s, json!({"action":"status"})).await?;
    assert_eq!(restored["enabled"], true);
    assert_eq!(restored["autoClose"], false);
    assert_eq!(restored["project"], Value::Null);
    assert_eq!(restored["fileMode"], "folders");
    assert_roots(&s, &[&project]).await?;
    assert_eq!(
        command(&s, json!({"action":"disable"})).await?["enabled"],
        false
    );
    assert!(!serve.0.load(Ordering::SeqCst));
    assert!(!phone_transport(&s, &peer, &mobile));
    Ok(())
}

async fn assert_roots(state: &GatewayState, paths: &[&Path]) -> TestResult {
    let entries: Vec<_> = paths
        .iter()
        .map(|path| json!({"name":path,"directory":true}))
        .collect();
    let response = state
        .mobile_files
        .handle_request(MobileFileRequest::Roots {
            root: None,
            path: None,
        })
        .await?;
    assert_eq!(
        response,
        MobileFileResponse::Json(json!({"entries":entries}))
    );
    Ok(())
}

fn git(repo: &Path, args: &[&str]) -> TestResult {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .args(args)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[tokio::test]
async fn mobile_roots_follow_registered_projects_and_verified_worktrees() -> TestResult {
    let dir = Dir::create()?;
    let serve = Arc::new(Serve::default());
    let s = state(&dir, serve.clone())?;
    let repo = dir.0.join("repo");
    let other = dir.0.join("other");
    let excluded = dir.0.join("excluded");
    let checkout = dir.0.join("worktrees").join("repo").join("feature");
    let outside = dir.0.join("unmanaged");
    for path in [&repo, &other, &excluded] {
        std::fs::create_dir(path)?;
    }
    git(&repo, &["init", "-q"])?;
    git(&repo, &["commit", "-qm", "initial", "--allow-empty"])?;
    let shell = ShellStore::new(s.auth.sqlite.clone(), dir.0.clone());
    s.mobile_files.update_config(MobileFilesConfig {
        excluded_dirs: vec![excluded.clone()],
        ..Default::default()
    });
    command(&s, json!({"action":"enable"})).await?;
    command(&s, json!({"action":"project","path":outside})).await?;
    assert_roots(&s, &[]).await?;
    for (id, root) in [
        ("a", &repo),
        ("b", &other),
        ("c", &excluded),
        ("d", &repo),
        ("e", &dir.0.join("userdata")),
    ] {
        shell.mutate_project(
            &json!({"type":"project.create","projectId":id,"title":id,"workspaceRoot":root}),
        )?;
    }
    assert_roots(&s, &[&repo, &other]).await?;
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().ok_or("checkout")?,
        ],
    )?;
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            outside.to_str().ok_or("outside")?,
        ],
    )?;
    assert_roots(&s, &[&repo, &other, &checkout]).await?;
    assert_eq!(
        s.mobile_files
            .handle_request(MobileFileRequest::Locate {
                path: checkout.display().to_string()
            })
            .await?,
        MobileFileResponse::Json(json!({"root":checkout,"path":"","directory":true}))
    );
    let pointer = checkout.join(".git");
    let original = std::fs::read(&pointer)?;
    std::fs::write(&pointer, std::fs::read(outside.join(".git"))?)?;
    assert_roots(&s, &[&repo, &other]).await?;
    assert!(
        s.mobile_files
            .handle_request(MobileFileRequest::Locate {
                path: checkout.display().to_string()
            })
            .await
            .is_err()
    );
    std::fs::write(&pointer, original)?;
    for id in ["c", "d"] {
        shell.mutate_project(&json!({"type":"project.delete","projectId":id}))?;
    }
    command(&s, json!({"action":"autoClose","enabled":false})).await?;
    drop(shell);
    drop(s);
    let s = state(&dir, serve)?;
    restore_mobile_access(&s).await?;
    assert_roots(&s, &[&repo, &other, &checkout]).await?;
    git(
        &repo,
        &["worktree", "remove", checkout.to_str().ok_or("checkout")?],
    )?;
    assert_roots(&s, &[&repo, &other]).await?;
    let shell = ShellStore::new(s.auth.sqlite.clone(), dir.0.clone());
    shell
        .mutate_project(&json!({"type":"project.update","projectId":"a","workspaceRoot":other}))?;
    assert_roots(&s, &[&other]).await?;
    assert!(
        s.mobile_files
            .handle_request(MobileFileRequest::Locate {
                path: repo.display().to_string()
            })
            .await
            .is_err()
    );
    for id in ["a", "b"] {
        shell.mutate_project(&json!({"type":"project.delete","projectId":id}))?;
    }
    assert_roots(&s, &[]).await?;
    Ok(())
}

#[tokio::test]
async fn mobile_project_mutations_cannot_promote_temporary_grants() -> TestResult {
    let dir = Dir::create()?;
    let s = state(&dir, Arc::new(Serve::default()))?;
    let project = dir.0.join("project");
    let folder = dir.0.join("folder");
    std::fs::create_dir(&project)?;
    std::fs::create_dir(&folder)?;
    let shell = Arc::new(ShellStore::new(s.auth.sqlite.clone(), dir.0.clone()));
    let mut mutations = ProjectMutations::new(s.auth.sqlite.clone(), shell.clone());
    mutations.attach_mobile_files(s.mobile_files.clone());
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"P","workspaceRoot":project}),
    )?;
    command(&s, json!({"action":"enable"})).await?;
    command(&s, json!({"action":"addFolder","path":folder})).await?;
    command(&s, json!({"action":"fileMode","mode":"folders"})).await?;
    assert_roots(&s, &[&project, &folder]).await?;
    let session = |subject: &str, scopes: Vec<String>| -> TestResult<_> {
        let now = unix_now_secs();
        let (_, claims) =
            s.auth
                .issue_session(subject, scopes, "browser-session-cookie", None, false, now)?;
        Ok(s.auth.load_active_session_by_id(&claims.sid, now)?)
    };
    let phone = session("mobile-access", vec!["admin".into()])?;
    let limited = session("operator", vec!["orchestration:operate".into()])?;
    let reader = session(
        "reader",
        vec!["orchestration:operate".into(), "filesystem:read".into()],
    )?;
    let missing = dir.0.join("missing");
    let create = json!({"type":"project.create","commandId":"mkdir","projectId":"new","title":"New",
        "workspaceRoot":missing,"createWorkspaceRootIfMissing":true});
    assert!(matches!(
        mutations.execute(create, &reader).await,
        Err(GatewayError::Forbidden { .. })
    ));
    assert!(!missing.exists());
    for body in [
        json!({"type":"project.create","commandId":"new","projectId":"new","title":"New","workspaceRoot":folder}),
        json!({"type":"project.update","commandId":"move","projectId":"p","workspaceRoot":folder}),
        json!({"type":"project.update","commandId":"wt","projectId":"p","title":"Unexpected","worktreePath":folder}),
    ] {
        for actor in [&phone, &limited] {
            assert!(matches!(
                mutations.execute(body.clone(), actor).await,
                Err(GatewayError::Forbidden { .. })
            ));
        }
    }
    let updated = mutations
        .execute(
            json!({"type":"project.update","commandId":"title","projectId":"p","title":"Updated"}),
            &phone,
        )
        .await?;
    assert_eq!(updated["title"], "Updated");
    assert_eq!(updated["workspaceRoot"], json!(project));
    command(&s, json!({"action":"fileMode","mode":"project"})).await?;
    assert_roots(&s, &[&project]).await?;
    Ok(())
}
