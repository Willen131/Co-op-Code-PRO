//! The desktop forwards mobile commands exclusively to its own loopback server.
use coop_contracts::MOBILE_ACCESS_CONTROL_PATH;
use hmac::{Hmac, Mac};
use serde_json::Value;
use std::fmt::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_RESPONSE: u64 = 2 * 1024 * 1024;

pub fn desktop_mobile_access_token(secret: &str) -> Option<String> {
    if secret.is_empty() {
        return None;
    }
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(b"coop-desktop-mobile-access");
    let mut token = String::with_capacity(64);
    for b in mac.finalize().into_bytes() {
        write!(&mut token, "{b:02x}").ok()?;
    }
    Some(token)
}

pub async fn handle_manage_mobile_access(
    port: u16,
    bootstrap_secret: &str,
    payload: &Value,
) -> Result<Value, String> {
    let token = desktop_mobile_access_token(bootstrap_secret).ok_or("mobile access unavailable")?;
    send_mobile_access(port, &token, payload).await
}

pub async fn send_mobile_access(port: u16, token: &str, payload: &Value) -> Result<Value, String> {
    if port == 0 || token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("mobile access unavailable".into());
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let send = async {
        let stream = TcpStream::connect(addr)
            .await
            .map_err(|_| "mobile access server unavailable")?;
        exchange(stream, addr, token, payload).await
    };
    tokio::time::timeout(Duration::from_secs(50), send)
        .await
        .map_err(|_| "mobile access request timed out")?
}

async fn exchange(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    addr: SocketAddr,
    token: &str,
    payload: &Value,
) -> Result<Value, String> {
    let body = serde_json::to_string(payload).map_err(|_| "invalid mobile command")?;
    let req = format!(
        "POST {MOBILE_ACCESS_CONTROL_PATH} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|_| "mobile access write failed")?;
    let mut response = String::new();
    let size = stream
        .take(MAX_RESPONSE + 1)
        .read_to_string(&mut response)
        .await
        .map_err(|_| "mobile access read failed")?;
    if size as u64 > MAX_RESPONSE {
        return Err("mobile response too large".into());
    }
    let (head, body) = response
        .split_once("\r\n\r\n")
        .ok_or("invalid mobile response")?;
    if !head.starts_with("HTTP/1.1 200 ") && !head.starts_with("HTTP/1.0 200 ") {
        return Err("mobile access request rejected".into());
    }
    let state: Value = serde_json::from_str(body).map_err(|_| "invalid mobile response")?;
    if !state["enabled"].is_boolean()
        || !state["autoClose"].is_boolean()
        || !state["devices"].is_array()
        || !state["mapped"].is_boolean()
        || !state["status"].is_string()
        || !state
            .get("origin")
            .is_some_and(|v| v.is_null() || v.is_string())
    {
        return Err("invalid mobile state".into());
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn mobile_access_forwards_commands_and_preserves_devices() -> Result<(), String> {
        let token = desktop_mobile_access_token("test-secret").ok_or("missing token")?;
        assert_eq!(
            token,
            "46b713a51ee668eca44bdb499ae8a0380686781c4d55157d644a83e4e091b18f"
        );
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 4567));
        let input = json!({"action":"revoke","sessionId":"sample"});
        let state = json!({"enabled":true,"autoClose":true,"origin":"https://pc.tail.ts.net","mapped":true,"status":"unchecked","devices":[{"sessionId":"other","name":"browser","connected":true,"issuedAt":1,"lastActiveAt":null}]});
        let (client, mut server) = tokio::io::duplex(4096);
        let reply = async {
            let mut buf = [0; 4096];
            let n = server.read(&mut buf).await.map_err(|e| e.to_string())?;
            let raw = std::str::from_utf8(&buf[..n]).map_err(|e| e.to_string())?;
            assert!(raw.starts_with(
                "POST /api/desktop/mobile-access HTTP/1.1\r\nHost: 127.0.0.1:4567\r\n"
            ));
            assert!(raw.contains(&format!("Authorization: Bearer {token}\r\n")));
            assert!(raw.ends_with(&input.to_string()));
            server
                .write_all(
                    format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{state}").as_bytes(),
                )
                .await
                .map_err(|e| e.to_string())?;
            server.shutdown().await.map_err(|e| e.to_string())
        };
        let (actual, ()) = tokio::try_join!(exchange(client, addr, &token, &input), reply)?;
        assert_eq!(actual, state);
        Ok(())
    }
}
