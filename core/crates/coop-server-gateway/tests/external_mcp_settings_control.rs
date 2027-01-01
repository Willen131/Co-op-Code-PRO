//! Exercise desktop Gemini settings and their live effects on external MCP over HTTP.
//! Isolated SQLite and loopback listeners, no redirects, proxies or system Tailscale.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use coop_contracts::MOBILE_ACCESS_CONTROL_PATH;
use coop_mcp::oauth::{McpAccess, compute_pkce_challenge};
use coop_server_gateway::external_mcp::{ExternalMcpConfig, ExternalMcpContext, control};
use coop_server_gateway::http_desktop_handlers::desktop_mobile_access_token;
use coop_server_gateway::tailscale::{TailscaleController, TokioTailscaleRunner};
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_gateway::{GatewayRouter, random_hex};
use coop_sqlite::SqliteKernel;
use reqwest::{Client, RequestBuilder, StatusCode, Url, redirect::Policy};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[path = "external_mcp/fixture.rs"]
mod fixture;
use fixture::{TempDir, TestResult, build_gateway_state};

struct Server {
    client: Client,
    desktop: SocketAddr,
    external: SocketAddr,
    hmac: String,
    root: PathBuf,
    static_token: String,
    sqlite: Arc<SqliteKernel>,
    auth: Arc<coop_server_gateway::auth::AuthService>,
}

#[tokio::test]
async fn dormant_desktop_binds_only_after_enable_and_restores_the_saved_choice() -> TestResult {
    let dir = TempDir::new("dormant")?;
    let home = dir.0.join("home");
    std::fs::create_dir_all(home.join("userdata"))?;
    let sqlite = Arc::new(SqliteKernel::open(&home.join("userdata/statev2.sqlite"))?);
    let endpoint = TcpListener::bind("127.0.0.1:0").await?.local_addr()?;
    for (boot, expected) in [(0, false), (1, true), (2, false)] {
        let env_id = "dormant";
        let mut state = build_gateway_state(sqlite.clone(), &home, env_id, 3773)?;
        Arc::get_mut(&mut state).ok_or("shared gateway")?.desktop_mobile_token =
            desktop_mobile_access_token(&random_hex(32));
        let ctx = Arc::new(ExternalMcpContext {
            env_id: env_id.into(),
            state: state.clone(),
            shell: Arc::new(ShellStore::new(sqlite.clone(), home.clone())),
            diet: Default::default(),
            config: Arc::new(ExternalMcpConfig {
                // A persisted disable takes precedence over the automatic port.
                enabled: boot == 2,
                port: endpoint.port(),
                ..Default::default()
            }),
            access: Default::default(),
            telemetry: Default::default(),
        });
        let weak = Arc::downgrade(&ctx);
        let installed = control::install(ctx, None).await?;
        let status = || control::execute(&state, json!({"target":"geminiMcp","action":"status"}));
        assert_eq!(status().await?["listenerEnabled"], expected);
        assert_eq!(weak.upgrade().is_some(), expected);
        if !expected {
            let reservation = TcpListener::bind(endpoint).await?;
            assert_eq!(status().await?["checks"]["listener"], "disabled");
            drop(reservation);
        }
        if boot != 2 {
            let change = || control::execute(&state, json!({"target":"geminiMcp","action":"setListener","enabled":!expected}));
            let (a, b) = tokio::join!(change(), change());
            assert_eq!(a?["listenerEnabled"], !expected);
            assert_eq!(b?["listenerEnabled"], !expected);
            assert_eq!(tokio::net::TcpStream::connect(endpoint).await.is_ok(), !expected);
            assert!(weak.upgrade().is_none());
        }
        control::shutdown(&state).await?;
        assert!(status().await.is_err());
        drop(installed);
        drop(TcpListener::bind(endpoint).await?);
    }
    sqlite.shutdown()?;
    Ok(())
}

async fn run_case(case: impl AsyncFnOnce(&Server) -> TestResult) -> TestResult {
    let dir = TempDir::new("settings")?;
    let home = dir.0.join("home");
    std::fs::create_dir_all(home.join("userdata"))?;
    let sqlite = Arc::new(SqliteKernel::open(&home.join("userdata/statev2.sqlite"))?);
    let gateway = TcpListener::bind("127.0.0.1:0").await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let desktop = gateway.local_addr()?;
    let external = listener.local_addr()?;
    let env_id = format!("settings_{}", random_hex(8));
    let mut state = build_gateway_state(sqlite.clone(), &home, &env_id, desktop.port())?;
    let hmac = desktop_mobile_access_token(&random_hex(32)).ok_or("missing desktop HMAC")?;
    let setup = Arc::get_mut(&mut state).ok_or("gateway already shared")?;
    setup.desktop_mobile_token = Some(hmac.clone());
    setup.origin_guard.write().bound_port = Some(desktop.port());
    // Even an unexpected status probe can only resolve a nonexistent binary in this fixture.
    let binary = dir.0.join("uninstalled").join("tailscale");
    setup.tailscale = Arc::new(TailscaleController::new(Arc::new(
        TokioTailscaleRunner::new(binary.to_string_lossy().into_owned()),
    )));
    let static_token = random_hex(32);
    let ctx = Arc::new(ExternalMcpContext {
        env_id,
        state: state.clone(),
        shell: Arc::new(ShellStore::new(sqlite.clone(), home)),
        diet: Default::default(),
        config: Arc::new(ExternalMcpConfig {
            enabled: true,
            port: external.port(),
            static_bearer_token: Some(static_token.clone()),
            ..Default::default()
        }),
        access: Default::default(),
        telemetry: Default::default(),
    });
    let installed = control::install(ctx, Some(listener)).await?;
    let router = GatewayRouter::build(state.clone());
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        axum::serve(
            gateway,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stopped.await;
        })
        .await
    });
    let server = Server {
        client: Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .pool_max_idle_per_host(0)
            .build()?,
        desktop,
        external,
        hmac,
        root: dir.0.clone(),
        static_token,
        sqlite: sqlite.clone(),
        auth: state.auth.clone(),
    };
    let result = case(&server).await;
    let _ = stop.send(());
    task.await??;
    control::shutdown(&state).await?;
    drop(installed);
    sqlite.shutdown()?;
    result
}

impl Server {
    fn settings(&self, mut body: Value) -> RequestBuilder {
        body["target"] = json!("geminiMcp");
        self.client
            .post(format!(
                "http://{}{MOBILE_ACCESS_CONTROL_PATH}",
                self.desktop
            ))
            .json(&body)
    }

    async fn command(&self, body: Value) -> TestResult<Value> {
        let listening = body["action"] != "setListener" || body["enabled"] == true;
        let reply = self.settings(body).bearer_auth(&self.hmac).send().await?;
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(reply.headers()["cache-control"], "no-store");
        let view: Value = reply.json().await?;
        assert_eq!(view["target"], "geminiMcp");
        assert_eq!(view["localPort"], self.external.port());
        assert_eq!(view["listenerEnabled"], listening);
        Ok(view)
    }

    async fn status(&self) -> TestResult<Value> {
        self.command(json!({"action":"status"})).await
    }

    fn rpc(&self, token: &str, payload: Value) -> RequestBuilder {
        self.client
            .post(format!("http://{}/mcp", self.external))
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&payload)
    }

    async fn call(&self, token: &str, id: u64, name: &str, args: Value) -> TestResult<Value> {
        let request = json!({
            "jsonrpc":"2.0", "id":id, "method":"tools/call",
            "params":{"name":name, "arguments":args}
        });
        let reply = self.rpc(token, request).send().await?;
        assert_eq!(reply.status(), StatusCode::OK, "{name}");
        let body: Value = reply.json().await?;
        assert_eq!(body["id"], id);
        assert!(body.get("error").is_none(), "{name} failed at RPC layer");
        Ok(body["result"].clone())
    }

    async fn select(&self, token: &str, id: u64, path: &Path) -> TestResult<Value> {
        self.call(
            token,
            id,
            "coop_select_workspace",
            json!({"path":path,"create":true}),
        )
        .await
    }

    async fn pin(&self, access: McpAccess) -> TestResult<String> {
        let view = self
            .command(json!({"action":"pair","level":access}))
            .await?;
        let pairing = &view["pairing"];
        assert_eq!(pairing["level"], json!(access));
        let pin = pairing["code"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("missing PIN")?;
        assert!(pairing["expiresAtMs"].as_u64().is_some_and(|ms| ms > 0));
        Ok(pin.to_owned())
    }

    async fn pair(&self, access: McpAccess) -> TestResult<String> {
        let pin = self.pin(access).await?;
        self.exchange(access, &pin).await?.map_err(Into::into)
    }

    async fn exchange(&self, access: McpAccess, pin: &str) -> TestResult<Result<String, String>> {
        let origin = format!("http://{}", self.external);
        let redirect = format!("http://{}/callback", self.desktop);
        let resource = format!("{origin}/mcp");
        let client = self
            .client
            .post(format!("{origin}/oauth/mcp/register"))
            .json(&json!({"client_name":client_name(access), "redirect_uris":[redirect]}))
            .send()
            .await?;
        assert_eq!(client.status(), StatusCode::CREATED);
        let registration: Value = client.json().await?;
        let client_id = registration["client_id"]
            .as_str()
            .ok_or("missing client ID")?;
        let verifier = random_hex(32);
        let state = random_hex(12);
        let decision = self
            .client
            .post(format!("{origin}/oauth/mcp/decision"))
            .json(&json!({
                "authorization":{
                    "client_id":client_id, "redirect_uri":redirect, "response_type":"code",
                    "code_challenge":compute_pkce_challenge(&verifier),
                    "code_challenge_method":"S256", "resource":resource, "state":state
                },
                "decision":{"_tag":"pairing-code", "access":access, "code":pin}
            }))
            .send()
            .await?;
        if decision.status() == StatusCode::BAD_REQUEST {
            let body: Value = decision.json().await?;
            return Ok(Err(body["message"]
                .as_str()
                .ok_or("missing error")?
                .to_owned()));
        }
        assert_eq!(decision.status(), StatusCode::OK, "{access:?} decision");
        let body: Value = decision.json().await?;
        let callback = Url::parse(body["redirectTo"].as_str().ok_or("missing callback")?)?;
        assert!(
            callback
                .query_pairs()
                .any(|(k, v)| k == "state" && v == state)
        );
        let code = callback
            .query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.into_owned())
            .ok_or("missing authorization code")?;
        let exchange = self
            .client
            .post(format!("{origin}/oauth/mcp/token"))
            .json(&json!({
                "grant_type":"authorization_code", "client_id":client_id,
                "redirect_uri":redirect, "code":code, "code_verifier":verifier, "resource":resource
            }))
            .send()
            .await?;
        assert_eq!(exchange.status(), StatusCode::OK, "{access:?} exchange");
        let token: Value = exchange.json().await?;
        assert_eq!(token["token_type"], "Bearer");
        assert_eq!(token["claims"]["method"], "external-mcp");
        assert_eq!(token["claims"]["rtc"], json!(access));
        assert_eq!(token["claims"]["aud"], resource);
        let scope = if access == McpAccess::ReadOnly {
            "orchestration:read"
        } else {
            "orchestration:read orchestration:operate"
        };
        assert_eq!(token["scope"], scope);
        Ok(Ok(token["access_token"]
            .as_str()
            .ok_or("missing token")?
            .to_owned()))
    }
}

fn client_name(access: McpAccess) -> String {
    format!("Settings {access:?}")
}

#[tokio::test]
async fn rotating_gemini_pin_replaces_only_unused_gemini_codes_and_unlocks_after_ten() -> TestResult
{
    run_case(async |srv| {
        let access = McpAccess::ReadOnly;
        let existing = srv.pair(access).await?;
        let (unrelated, _) = srv.auth.create_pairing_credential(
            "mcp-approval:read-only",
            &["orchestration:read".into()],
            600,
            None,
            coop_server_gateway::auth::unix_now_secs(),
        )?;
        let old = srv.pin(access).await?;
        for _ in 0..10 {
            let failure = srv.exchange(access, "incorrect").await?;
            assert!(failure.is_err_and(|reason| reason.starts_with("Invalid")));
        }
        let locked = srv.exchange(access, &old).await?;
        assert!(locked.is_err_and(|reason| reason.starts_with("Too many")));
        let replacement = srv.pin(McpAccess::Auto).await?;
        let stale = srv.exchange(access, &old).await?;
        assert!(stale.is_err_and(|reason| reason.starts_with("Invalid")));
        assert!(srv.exchange(McpAccess::Auto, &replacement).await?.is_ok());
        srv.call(&existing, 1, "coop_list_capabilities", json!({}))
            .await?;
        let rows: (i64, i64) = srv.sqlite.read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FILTER (WHERE consumed_at IS NOT NULL AND revoked_at IS NULL),
                    count(*) FILTER (WHERE revoked_at IS NOT NULL AND consumed_at IS NULL)
             FROM auth_pairing_links WHERE subject GLOB 'mcp-approval:gemini:*'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })?;
        assert_eq!(rows, (2, 1));
        let active: bool = srv.sqlite.read(|db| {
            Ok(db.query_row(
            "SELECT revoked_at IS NULL AND consumed_at IS NULL FROM auth_pairing_links WHERE id=?1",
            [&unrelated], |r| r.get(0),
        )?)
        })?;
        assert!(active);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revoke_client_interrupts_only_its_direct_run_and_preserves_other_grants() -> TestResult {
    run_case(async |srv| {
        let root = srv.root.join("selective");
        std::fs::create_dir(&root)?;
        srv.command(json!({"action":"setWorkspaceMode","mode":"folders"})).await?;
        srv.command(json!({"action":"addFolder","path":root})).await?;
        let first = srv.pair(McpAccess::Auto).await?;
        let client = srv.status().await?["clients"][0]["id"].clone();
        let second = srv.pair(McpAccess::Auto).await?;
        let mut runs = Vec::new();
        for token in [&first, &second] {
            let start = srv.call(token, 1, "coop_direct_session",
                json!({"action":"start","workspacePath":root,"title":"Scoped","prompt":"Check","runtimeMode":"auto"})).await?;
            let thread = start["structuredContent"]["threadId"].as_str().ok_or("no thread")?;
            #[cfg(windows)]
            let command = "powershell.exe -NoLogo -NoProfile -NonInteractive -Command [Threading.ManualResetEvent]::new($false).WaitOne()".to_owned();
            #[cfg(unix)]
            let command = format!("mkfifo {thread} && cat {thread}");
            let job = srv.call(token, 2, "coop_direct_exec",
                json!({"threadId":thread,"mode":"run","command":command,"waitMs":0})).await?;
            assert_eq!(job["structuredContent"]["status"], "running");
            runs.push((thread.to_owned(), job["structuredContent"]["commandId"].clone()));
        }
        let view = srv.command(json!({"action":"revokeClient","clientId":client})).await?;
        assert_eq!(view["clients"].as_array().ok_or("clients")?.len(), 1);
        assert_ne!(view["clients"][0]["id"], client);
        let saved: Value = serde_json::from_slice(&std::fs::read(srv.root.join("home/userdata/external-mcp-grants.json"))?)?;
        let grants = saved["clients"].as_object().ok_or("grants")?;
        assert_eq!(grants.len(), 1);
        assert!(grants.contains_key(&coop_mcp::registry::sha256_hex(&second)));
        assert_eq!(srv.rpc(&first, json!({})).send().await?.status(), StatusCode::UNAUTHORIZED);
        let read = srv.call(&srv.static_token, 3, "coop_read_thread", json!({"threadId":runs[0].0})).await?;
        assert_eq!(read["structuredContent"]["status"], "interrupted");
        let kill = srv.call(&second, 4, "coop_direct_exec",
            json!({"threadId":runs[1].0,"mode":"kill","commandId":runs[1].1,"waitMs":5000})).await?;
        assert_eq!(kill["structuredContent"]["status"], "cancelled");
        Ok(())
    }).await
}

#[tokio::test]
async fn revoke_retry_finishes_an_interrupted_database_write_without_restoring_access() -> TestResult {
    run_case(async |srv| {
        let root = srv.root.join("stop-retry");
        std::fs::create_dir(&root)?;
        srv.command(json!({"action":"setWorkspaceMode","mode":"folders"})).await?;
        srv.command(json!({"action":"addFolder","path":root})).await?;
        let token = srv.pair(McpAccess::Auto).await?;
        let id = srv.status().await?["clients"][0]["id"].clone();
        let revoke = json!({"action":"revokeClient","clientId":id});
        let start = srv.call(&token, 1, "coop_direct_session",
            json!({"action":"start","workspacePath":root,"title":"Recovery","prompt":"Check","runtimeMode":"auto"})).await?;
        let thread = start["structuredContent"]["threadId"].as_str().ok_or("no thread")?;
        srv.sqlite.submit_write(|tx| {
            tx.execute_batch("CREATE TRIGGER fail_interrupt BEFORE UPDATE ON orchestration_v2_projection_runs
                WHEN NEW.status='interrupted' BEGIN SELECT RAISE(ABORT, 'fixture write failed'); END;")?;
            Ok(())
        })?;
        let failed = srv.settings(revoke.clone()).bearer_auth(&srv.hmac).send().await?;
        assert!(!failed.status().is_success());
        assert_eq!(srv.rpc(&token, json!({})).send().await?.status(), StatusCode::UNAUTHORIZED);
        srv.sqlite.submit_write(|tx| {
            tx.execute_batch("DROP TRIGGER fail_interrupt")?;
            Ok(())
        })?;
        let view = srv.command(revoke).await?;
        assert_eq!(view["clients"], json!([]));
        let read = srv.call(&srv.static_token, 2, "coop_read_thread", json!({"threadId":thread})).await?;
        assert_eq!(read["structuredContent"]["status"], "interrupted");
        Ok(())
    }).await
}

#[tokio::test]
async fn revoke_client_leaves_no_live_run_after_racing_start_and_resume() -> TestResult {
    run_case(async |srv| {
        let root = srv.root.join("race");
        std::fs::create_dir(&root)?;
        srv.command(json!({"action":"setWorkspaceMode","mode":"folders"})).await?;
        srv.command(json!({"action":"addFolder","path":root})).await?;
        let token = srv.pair(McpAccess::Auto).await?;
        let id = srv.status().await?["clients"][0]["id"].clone();
        let start = json!({"action":"start","workspacePath":root,"title":"Race","prompt":"Start"});
        let first = srv.call(&token, 1, "coop_direct_session", start.clone()).await?;
        let thread = first["structuredContent"]["threadId"].as_str().ok_or("missing thread")?;
        let complete = srv.call(&token, 2, "coop_direct_session",
            json!({"action":"complete","threadId":thread,"summary":"Done"})).await?;
        assert_eq!(complete["structuredContent"]["status"], "completed");
        let request = |id, args: Value| srv.rpc(&token, json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"coop_direct_session","arguments":args}
        })).send();
        let resume = json!({"action":"resume","threadId":thread,"prompt":"Continue"});
        let (a,b,revoked) = tokio::join!(
            request(3,start), request(4,resume),
            srv.command(json!({"action":"revokeClient","clientId":id})),
        );
        assert_eq!(revoked?["clients"], json!([]));
        for response in [a?,b?] {
            assert!(matches!(response.status(), StatusCode::OK | StatusCode::UNAUTHORIZED));
        }
        let live: i64 = srv.sqlite.read(|db| Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_runs WHERE status IN ('running','waiting')",
            [], |r| r.get(0),
        )?))?;
        assert_eq!(live,0);
        Ok(())
    }).await
}

#[tokio::test]
async fn desktop_requires_local_hmac_and_rejects_reserved_funnel_port() -> TestResult {
    run_case(async |srv| {
        let request = || srv.settings(json!({"action":"status"}));
        let wrong = desktop_mobile_access_token(&random_hex(32)).ok_or("missing HMAC")?;
        for attempt in [request(), request().bearer_auth(wrong)] {
            assert_eq!(attempt.send().await?.status(), StatusCode::UNAUTHORIZED);
        }
        for (header, value) in [
            ("origin", "http://127.0.0.1"),
            ("forwarded", "for=127.0.0.1"),
            ("x-forwarded-proto", "https"),
            ("tailscale-user-login", "test"),
        ] {
            let reply = request()
                .bearer_auth(&srv.hmac)
                .header(header, value)
                .send()
                .await?;
            assert_eq!(reply.status(), StatusCode::FORBIDDEN, "{header}");
        }
        let initial = srv.status().await?;
        assert_eq!(initial["funnelEnabled"], false);
        for body in [
            json!({"action":"setFunnel","enabled":true,"port":443}),
            json!({"action":"autoConfigure","port":443}),
        ] {
            let reply = srv.settings(body).bearer_auth(&srv.hmac).send().await?;
            assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        }
        let after = srv.status().await?;
        assert_eq!(after["funnelEnabled"], false);
        assert_eq!(after["funnelPort"], initial["funnelPort"]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn workspace_registration_tracks_mode_and_folders_on_the_same_token() -> TestResult {
    run_case(async |srv| {
        let root = srv.root.join("shared");
        let first = root.join("first");
        let second = root.join("second");
        let outside = srv.root.join("shared-other");
        for path in [&first, &second, &outside] {
            std::fs::create_dir_all(path)?;
        }
        let token = srv.pair(McpAccess::Auto).await?;
        assert_eq!(srv.status().await?["workspaceMode"], "projects");
        assert_eq!(srv.select(&token, 1, &first).await?["isError"], true);

        let folders = json!({"action":"setWorkspaceMode","mode":"folders"});
        srv.command(folders.clone()).await?;
        assert_eq!(srv.select(&token, 2, &first).await?["isError"], true);
        let added = srv
            .command(json!({"action":"addFolder","path":root}))
            .await?;
        let saved = added["folders"][0].as_str().ok_or("folder missing")?;
        assert_eq!(Path::new(saved).canonicalize()?, root.canonicalize()?);
        assert_eq!(srv.select(&token, 3, &outside).await?["isError"], true);
        let created = srv.select(&token, 4, &first).await?;
        let project = created["structuredContent"]["projectId"]
            .as_str()
            .ok_or("no project")?;

        srv.command(json!({"action":"setWorkspaceMode","mode":"projects"}))
            .await?;
        assert_eq!(srv.select(&token, 5, &second).await?["isError"], true);
        srv.command(folders).await?;
        let removed = srv
            .command(json!({"action":"removeFolder","path":saved}))
            .await?;
        assert_eq!(removed["folders"], json!([]));
        // Removing a folder closes registration, while existing projects stay accessible.
        assert_eq!(srv.select(&token, 6, &second).await?["isError"], true);
        let existing = srv.select(&token, 7, &first).await?;
        assert_eq!(existing["structuredContent"]["projectId"], project);
        srv.command(json!({"action":"addFolder","path":root}))
            .await?;
        let allowed = srv.select(&token, 8, &second).await?;
        assert!(allowed["structuredContent"]["projectId"].is_string());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn online_pairing_preserves_each_consent_ceiling_until_revoke_all() -> TestResult {
    run_case(async |srv| {
        let mut tokens = Vec::new();
        for (access, mode) in [
            (McpAccess::ReadOnly, "approval-required"),
            (McpAccess::ApprovalRequired, "approval-required"),
            (McpAccess::AutoAcceptEdits, "auto-accept-edits"),
            (McpAccess::Auto, "auto"),
            (McpAccess::FullAccess, "full-access"),
        ] {
            let token = srv.pair(access).await?;
            let reply = srv
                .call(&token, 1, "coop_list_capabilities", json!({}))
                .await?;
            let caps = &reply["structuredContent"];
            assert_eq!(caps["runtimeMode"], mode, "{access:?}");
            assert_eq!(caps["canOperate"], access != McpAccess::ReadOnly);
            if access == McpAccess::ReadOnly {
                let request = json!({"jsonrpc":"2.0","method":"tools/call","id":2,
                    "params":{"name":"coop_dispatch_task","arguments":{"prompt":"private"}}});
                let reply: Value = srv.rpc(&token, request).send().await?.json().await?;
                assert_eq!(reply["error"]["code"], -32003);
                let view = srv.status().await?;
                assert_eq!(view["logs"][0]["outcome"], "denied");
                assert!(!view["logs"].to_string().contains("private"));
            }
            tokens.push((access, token));
        }
        let view = srv.status().await?;
        let clients = view["clients"].as_array().ok_or("missing clients")?;
        assert_eq!(clients.len(), tokens.len());
        for (access, token) in &tokens {
            assert!(clients.iter().any(|client| {
                client["name"] == client_name(*access)
                    && client["level"] == json!(access)
                    && client["expiresAtMs"].as_u64().is_some_and(|ms| ms > 0)
            }));
            assert!(!view.to_string().contains(token.as_str()));
        }

        let revoked = srv.command(json!({"action":"revokeAll"})).await?;
        assert_eq!(revoked["clients"], json!([]));
        assert_eq!(srv.status().await?["clients"], json!([]));
        for (access, token) in tokens {
            let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}});
            let reply = srv.rpc(&token, request).send().await?;
            assert_eq!(reply.status(), StatusCode::UNAUTHORIZED, "{access:?}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn twelve_calls_retain_only_ten_newest_redacted_entries_until_cleared() -> TestResult {
    run_case(async |srv| {
        let root = srv.root.join("private-workspace");
        std::fs::create_dir(&root)?;
        std::fs::write(
            root.join("private-note.txt"),
            "private-result private-query",
        )?;
        srv.command(json!({"action":"setWorkspaceMode","mode":"folders"}))
            .await?;
        srv.command(json!({"action":"addFolder","path":root}))
            .await?;
        let token = srv.pair(McpAccess::ApprovalRequired).await?;
        assert_eq!(srv.status().await?["logs"], json!([]));
        let selected = srv.select(&token, 1, &root).await?;
        let project = selected["structuredContent"]["projectId"]
            .as_str()
            .ok_or("no project")?;
        let mut calls = Vec::new();
        for id in 2..=12 {
            let (tool, args, summary) = match id {
                4 | 9 => (
                    "coop_send_followup",
                    json!({"threadId":"private-thread","prompt":"private-prompt"}),
                    "invalid",
                ),
                3 | 8 | 12 => (
                    "coop_read_workspace",
                    json!({
                        "projectId":project, "mode":"search",
                        "path":"private-note.txt", "query":"private-query"
                    }),
                    "search",
                ),
                _ => (
                    "coop_read_workspace",
                    json!({"projectId":project,"mode":"read","path":"private-note.txt"}),
                    "read",
                ),
            };
            let result = srv.call(&token, id, tool, args).await?;
            let failed = tool == "coop_send_followup";
            if failed {
                assert_eq!(result["isError"], true);
            } else {
                let content = result["structuredContent"].to_string();
                assert!(content.contains("private-result"));
            }
            calls.push((id, tool, summary, failed));
        }

        let view = srv.status().await?;
        let logs = view["logs"].as_array().ok_or("missing logs")?;
        assert_eq!(logs.len(), 10);
        let raw = view["logs"].to_string();
        for secret in ["private-", project, token.as_str(), srv.hmac.as_str()] {
            assert!(!raw.contains(secret));
        }
        for (entry, (id, tool, summary, failed)) in logs.iter().zip(calls.into_iter().rev()) {
            assert_eq!(entry["id"], id);
            assert_eq!(entry["toolName"], tool);
            assert_eq!(entry["summary"], summary);
            assert!(entry["timestampMs"].as_u64().is_some_and(|ms| ms > 0));
            assert!(entry["durationMs"].is_u64());
            assert_eq!(entry["truncated"], false);
            if failed {
                assert_eq!(entry["outcome"], "invalid");
                assert!(entry["responseBytes"].as_u64().is_some_and(|n| n > 0));
            } else {
                assert_eq!(entry["outcome"], "ok");
                assert!(entry["responseBytes"].as_u64().is_some_and(|n| n > 0));
            }
        }
        let cleared = srv.command(json!({"action":"clearLogs"})).await?;
        assert_eq!(cleared["logs"], json!([]));
        assert_eq!(srv.status().await?["logs"], json!([]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revocation_interrupts_direct_runs_and_invalidates_pending_approvals() -> TestResult {
    run_case(async |srv| {
        let root = srv.root.join("direct-revoke");
        std::fs::create_dir(&root)?;
        srv.command(json!({"action":"setWorkspaceMode","mode":"folders"})).await?;
        srv.command(json!({"action":"addFolder","path":root})).await?;
        let token = srv.pair(McpAccess::ApprovalRequired).await?;
        let start = srv.call(&token, 1, "coop_direct_session",
            json!({"action":"start","workspacePath":root,"title":"Revoke","prompt":"Check"})).await?;
        let thread = &start["structuredContent"]["threadId"];
        let pending = srv.call(&token, 2,"coop_direct_exec",
            json!({"threadId":thread,"mode":"run","command":"echo denied","waitMs":0})).await?;
        assert_eq!(pending["structuredContent"]["status"], "approval_pending");
        srv.command(json!({"action":"revokeAll"})).await?;
        let reader = srv.pair(McpAccess::ReadOnly).await?;
        let read = srv.call(&reader, 3, "coop_read_thread", json!({"threadId":thread})).await?;
        assert_eq!(read["structuredContent"]["status"],"interrupted");
        assert_eq!(read["structuredContent"]["pendingPrompts"],json!([]));
        Ok(())
    }).await
}

#[tokio::test]
async fn listener_stops_restarts_and_persists_without_changing_phone_state() -> TestResult {
    run_case(async |srv| {
        let phone = || {
            srv.client
                .post(format!(
                    "http://{}{MOBILE_ACCESS_CONTROL_PATH}",
                    srv.desktop
                ))
                .bearer_auth(&srv.hmac)
                .json(&json!({"action":"status"}))
        };
        let before: Value = phone().send().await?.error_for_status()?.json().await?;
        let shared = srv.root.join("local-workspace");
        std::fs::create_dir(&shared)?;
        srv.command(json!({"action":"setWorkspaceMode","mode":"folders"})).await?;
        let ready = srv.command(json!({"action":"addFolder","path":shared})).await?;
        assert_eq!(ready["checks"]["workspace"], "ready");
        let off = srv
            .command(json!({"action":"setListener","enabled":false}))
            .await?;
        assert_eq!(off["checks"]["listener"], "disabled");
        assert!(tokio::net::TcpStream::connect(srv.external).await.is_err());
        let file = srv.root.join("home/userdata/external-mcp-access.json");
        let saved: Value = serde_json::from_slice(&std::fs::read(&file)?)?;
        assert_eq!(saved["listenerEnabled"], false);
        let on = srv
            .command(json!({"action":"setListener","enabled":true}))
            .await?;
        assert_eq!(on["checks"]["listener"], "ready");
        assert_eq!(on["checks"]["workspace"], "ready");
        assert_eq!(on["funnelEnabled"], false);
        let saved: Value = serde_json::from_slice(&std::fs::read(&file)?)?;
        assert_eq!(saved["listenerEnabled"], true);
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        assert_eq!(
            srv.rpc(&srv.static_token, list.clone())
                .send()
                .await?
                .status(),
            StatusCode::OK
        );
        let old = srv.pair(McpAccess::ApprovalRequired).await?;
        srv.command(json!({"action":"revokeAll"})).await?;
        assert_eq!(
            srv.rpc(&srv.static_token, list).send().await?.status(),
            StatusCode::UNAUTHORIZED
        );
        let new = srv.pair(McpAccess::ApprovalRequired).await?;
        assert_ne!(old, new);
        assert_eq!(
            srv.rpc(&old, json!({})).send().await?.status(),
            StatusCode::UNAUTHORIZED
        );
        let after: Value = phone().send().await?.error_for_status()?.json().await?;
        assert_eq!(before, after);
        Ok(())
    })
    .await
}
