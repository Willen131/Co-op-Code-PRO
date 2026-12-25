use super::*;
use crate::ws_rpc_settings::SettingsStore;
use serde_json::json;

type ResultTest = Result<(), Box<dyn std::error::Error>>;
mod rpc;
mod transport;

#[tokio::test]
async fn tunnel_tracks_disable_even_if_reenabled_before_next_read() -> ResultTest {
    let dir = std::env::temp_dir().join(crate::auth::random_hex(16));
    let store = SettingsStore::open(&dir);
    assert!(!*store.preview_tunnel().borrow());
    store.apply_patch(&json!({"enablePreviewTunnel":true}))?;
    let enabled = store.preview_tunnel();
    assert!(*enabled.borrow());
    store.apply_patch(&json!({"enableAgentBrowserAccess":false}))?;
    assert!(!enabled.has_changed()?);
    store.apply_patch(&json!({"enablePreviewTunnel":false}))?;
    store.apply_patch(&json!({"enablePreviewTunnel":true}))?;
    assert!(enabled.has_changed()?);
    assert!(*SettingsStore::open(&dir).preview_tunnel().borrow());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn loopback_dial_refuses_self_and_never_connects_when_disabled() -> ResultTest {
    let server = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = server.local_addr()?.port();
    let (enabled, rx) = tokio::sync::watch::channel(false);
    let refused = dial(&rx, port, port ^ 1).await.err().ok_or("disabled")?;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(refused.headers()["x-coop-tunnel-disabled"], "1");
    enabled.send(true)?;
    let refused = dial(&rx, port, port).await.err().ok_or("self")?;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(refused.headers()["x-coop-tunnel-port-refused"], "1");
    let mut client = dial(&rx, port, port ^ 1).await.map_err(|_| "connect")?;
    let (mut target, _) = server.accept().await?;
    client.write_all(b"roundtrip").await?;
    let mut data = [0u8; 9];
    target.read_exact(&mut data).await?;
    assert_eq!(&data, b"roundtrip");
    Ok(())
}
