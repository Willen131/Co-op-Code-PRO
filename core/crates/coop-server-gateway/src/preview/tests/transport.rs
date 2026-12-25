use super::*;
use crate::{
    AuthService, GatewayError, GatewayRouter,
    mobile_files::{MobileFilesConfig, MobileFilesService},
    origin_guard::OriginGuardConfig,
    tailscale::{TailscaleController, TokioTailscaleRunner},
    ws_rpc::{DefaultWsRpcDispatcher, WsRpcDispatcher, WsRpcHub, WsRpcOutcome},
    ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState},
};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use std::{path::PathBuf, pin::Pin};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error, Message as Frame},
};

struct Dispatcher(Arc<SettingsStore>);
impl WsRpcDispatcher for Dispatcher {
    fn settings(&self) -> Option<Arc<SettingsStore>> {
        Some(self.0.clone())
    }
    fn dispatch<'a>(
        &'a self,
        method: &'a str,
        payload: Value,
        session: &'a AuthenticatedSession,
    ) -> Pin<Box<dyn Future<Output = Result<WsRpcOutcome, GatewayError>> + Send + 'a>> {
        DefaultWsRpcDispatcher.dispatch(method, payload, session)
    }
}

pub(super) struct TestRoot(pub(super) PathBuf);
impl TestRoot {
    pub(super) fn new() -> std::io::Result<Self> {
        let home = TestRoot(std::env::temp_dir().join(crate::auth::random_hex(16)));
        std::fs::create_dir(&home.0)?;
        Ok(home)
    }
}
impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ticket(
    auth: &AuthService,
    scope: &str,
    kind: WebSocketTicketUse,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let now = unix_now_secs();
    let (_, claims) = auth.issue_session(
        "test",
        vec![scope.into()],
        "browser-session-cookie",
        None,
        false,
        now,
    )?;
    let session = auth.load_active_session_by_id(&claims.sid, now)?;
    Ok((auth.issue_ws_ticket(&session, kind, now)?.0, claims.sid))
}

#[tokio::test]
async fn tunnel_checks_media_scope_and_disconnects_active_tcp_on_revocation() -> ResultTest {
    let home = TestRoot::new()?;
    let settings = Arc::new(SettingsStore::open(&home.0));
    let auth = Arc::new(AuthService::new(
        Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?),
        Arc::new(ServerSecretStore::new(home.0.join("userdata/secrets"))?),
        "preview-test",
        None,
        None,
    )?);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let state = Arc::new(GatewayState {
        environment_id: "preview-test".into(),
        server_port: addr.port(),
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig::default())),
        ws_rpc: Arc::new(WsRpcHub::new(
            auth.clone(),
            Arc::new(Dispatcher(settings.clone())),
        )),
        ws_voice: Arc::new(VoiceWsState {
            auth: auth.clone(),
            backend: Arc::new(DefaultVoiceStreamBackend::default()),
        }),
        device_hub: Arc::new(DeviceHubProxy::new(auth.clone(), None)),
        auth: auth.clone(),
        mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
        tailscale: Arc::new(TailscaleController::new(Arc::new(
            TokioTailscaleRunner::new("unused"),
        ))),
        mcp_oauth: Arc::new(coop_mcp::McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: None,
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(false)),
    });
    let app = GatewayRouter::build(state);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let target = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = target.local_addr()?.port();
    let url =
        |ticket: &str| format!("ws://{addr}/api/preview/tunnel?port={port}&wsTicket={ticket}");
    for (scope, kind, expected) in [
        ("terminal:operate", WebSocketTicketUse::Rpc, 401),
        ("orchestration:read", WebSocketTicketUse::Media, 403),
        ("terminal:operate", WebSocketTicketUse::Media, 403),
    ] {
        let (token, _) = ticket(&auth, scope, kind)?;
        let response = connect_async(url(&token)).await;
        assert!(matches!(response,Err(Error::Http(r)) if r.status().as_u16()==expected));
    }
    settings.apply_patch(&json!({"enablePreviewTunnel":true}))?;
    for revoke in [true, false] {
        let (token, sid) = ticket(&auth, "terminal:operate", WebSocketTicketUse::Media)?;
        let (mut ws, _) = connect_async(url(&token)).await?;
        let (mut peer, _) = target.accept().await?;
        ws.send(Frame::Binary(vec![0, 255].into())).await?;
        let mut data = [0u8; 2];
        peer.read_exact(&mut data).await?;
        assert_eq!(data, [0, 255]);
        peer.write_all(b"reply").await?;
        let reply = ws.next().await.ok_or("EOF")??;
        assert_eq!(reply.into_data().as_ref(), b"reply");
        if revoke {
            assert!(auth.revoke_session(&sid, unix_now_secs())?);
        } else {
            settings.apply_patch(&json!({"enablePreviewTunnel":false}))?;
        }
        assert_eq!(peer.read(&mut data).await?, 0);
    }
    if std::env::var_os("COOP_TEST_PREVIEW_RUNTIME").is_some() {
        let tab = Tab::open(
            "thread",
            "session",
            std::env::var_os("COOP_CODE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.0.clone())
                .join("extensions"),
        )
        .await?;
        settings.preview.add(tab.clone())?;
        let control = tab.controlled.clone().try_acquire_owned()?;
        assert!(
            settings
                .preview
                .close_tabs("thread", Some(&tab.id))
                .is_err()
        );
        assert!(settings.preview.find("thread", &tab.id).is_some());
        drop(control);
        let result = tab
            .request(
                "html",
                json!({"html":"<input type=file><input id=edit style='position:fixed;left:10px;top:50px;width:150px;height:30px'>","width":440}),
            )
            .await?;
        assert!(
            result["screenshot"]["data"]
                .as_str()
                .is_some_and(|s| s.starts_with("iVBOR"))
        );
        let now = unix_now_secs();
        let (_, claims) = auth.issue_session(
            "test",
            vec!["orchestration:read".into(), "preview:operate".into()],
            "browser-session-cookie",
            None,
            false,
            now,
        )?;
        let session = auth.load_active_session_by_id(&claims.sid, now)?;
        let token = auth
            .issue_ws_ticket(&session, WebSocketTicketUse::Media, now)?
            .0;
        let qs = format!("threadId=thread&tabId={}&wsTicket={token}", tab.id);
        let (mut ws, _) = connect_async(format!("ws://{addr}/api/preview-stream/ws?{qs}")).await?;
        let mut frames = 0;
        let mut typed = false;
        let mut probed = false;
        let mut clicked = false;
        let mut controlling = false;
        ws.send(Frame::Text(r#"{"type":"takeControl"}"#.into()))
            .await?;
        let chooser = loop {
            match tokio::time::timeout(Duration::from_secs(10), ws.next())
                .await?
                .ok_or("closed")??
            {
                Frame::Binary(bytes) => {
                    assert!(bytes.starts_with(&[255, 216]));
                    frames += 1;
                    ws.send(Frame::Text(r#"{"type":"ack"}"#.into())).await?;
                }
                Frame::Text(text) => {
                    let data: Value = serde_json::from_str(text.as_str())?;
                    controlling |= data["controller"] == "you";
                    if data["type"] == "probe" {
                        assert_eq!(data["editable"], true);
                        probed = true;
                    }
                    if data["type"] == "fileChooser" {
                        break data["id"].as_str().ok_or("id")?.to_string();
                    }
                }
                _ => return Err("unexpected WS frame".into()),
            }
            if frames > 0 && controlling && !typed {
                typed = true;
                for input in [
                    json!({"type":"mouse","action":"down","x":30,"y":65,"button":"left","buttons":1}),
                    json!({"type":"mouse","action":"up","x":30,"y":65,"button":"left","buttons":0}),
                    json!({"type":"text","text":"stream input"}),
                    json!({"type":"probe","x":30,"y":65}),
                ] {
                    ws.send(Frame::Text(input.to_string().into())).await?;
                }
            }
            if frames >= 2 && probed && !clicked {
                let value = tab
                    .request(
                        "evaluate",
                        json!({"expression":"document.querySelector('#edit').value"}),
                    )
                    .await?;
                assert_eq!(value["value"], "stream input");
                clicked = true;
                tab.request("act", json!({"action":"click","selector":"input"}))
                    .await?;
            }
        };
        assert!(frames >= 2);
        let body = "--sep\r\nContent-Disposition: form-data; name=\"file\"; filename=\"answer.txt\"\r\nContent-Type: text/plain\r\n\r\nsandbox\r\n--sep--\r\n";
        let http = reqwest::Client::builder().no_proxy().build()?;
        for status in [204, 409] {
            let resp = http
                .post(format!(
                    "http://{addr}/api/preview-stream/upload?{qs}&chooser={chooser}"
                ))
                .header("content-type", "multipart/form-data; boundary=sep")
                .body(body)
                .send()
                .await?;
            assert_eq!(resp.status().as_u16(), status);
        }
        let chosen = tab
            .request(
                "evaluate",
                json!({"expression":"document.querySelector('input').files[0].text()"}),
            )
            .await?;
        assert_eq!(chosen["value"], "sandbox");
        tab.request("record", json!({})).await?;
        tab.request(
            "evaluate",
            json!({"expression":"document.body.style.background='red'"}),
        )
        .await?;
        let video = tab.request("finish", json!({})).await?;
        assert!(
            video["data"]
                .as_str()
                .is_some_and(|s| s.starts_with("GkXf"))
        );
        eprintln!(
            "isolated browser passed PNG + JPEG + authorized input + multipart 204 + replay 409 + WebM"
        );
        assert!(
            settings
                .preview
                .close_tabs("thread", Some(&tab.id))
                .is_err()
        );
        ws.send(Frame::Text(r#"{"type":"releaseControl"}"#.into()))
            .await?;
        loop {
            if let Frame::Text(text) = ws.next().await.ok_or("EOF")?? {
                let event: Value = serde_json::from_str(text.as_str())?;
                if event["controller"] == "agent" {
                    break;
                }
            }
        }
        settings.preview.close_tabs("thread", Some(&tab.id))?;
    }

    server.abort();
    let _ = server.await;
    Ok(())
}
