//! Forward desktop mobile and Gemini access commands to the supervised server.
//! Authenticate over IPv4 loopback and validate bounded replies against the request target.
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
    if !valid_access_state(payload, &state) {
        return Err("invalid desktop access state".into());
    }
    Ok(state)
}

fn valid_access_state(payload: &Value, state: &Value) -> bool {
    match (payload.get("target"), state.get("target")) {
        (Some(target), Some(reply)) if target == "geminiMcp" && target == reply => {
            valid_gemini_state(state)
        }
        (None, None) => valid_mobile_state(state),
        _ => false,
    }
}

fn strings(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn nullable_string(value: &Value) -> bool {
    value.is_null() || value.is_string()
}

fn valid_mobile_state(state: &Value) -> bool {
    state["enabled"].is_boolean()
        && state["autoClose"].is_boolean()
        && state["mapped"].is_boolean()
        && state.get("origin").is_some_and(nullable_string)
        && matches!(
            state["status"].as_str(),
            Some(
                "unchecked"
                    | "unsupported"
                    | "notInstalled"
                    | "offline"
                    | "magicDns"
                    | "https"
                    | "identity"
                    | "available"
                    | "portInUse"
                    | "publicPort"
                    | "checkFailed"
            )
        )
        && state
            .get("fileMode")
            .is_none_or(|mode| matches!(mode.as_str(), Some("project" | "folders" | "global")))
        && state.get("folders").is_none_or(strings)
        && state.get("project").is_none_or(nullable_string)
        && state.get("problem").is_none_or(|problem| {
            matches!(
                problem.as_str(),
                Some("serveFailed" | "cleanupFailed" | "requestFailed")
            )
        })
        && state["devices"].as_array().is_some_and(|devices| {
            devices.iter().all(|device| {
                device["sessionId"].as_str().is_some_and(|s| !s.is_empty())
                    && device["name"].is_string()
                    && device["issuedAt"].is_number()
                    && device
                        .get("lastActiveAt")
                        .is_some_and(|v| v.is_null() || v.is_number())
                    && device["connected"].is_boolean()
            })
        })
        && state
            .get("pairing")
            .is_none_or(|p| p["url"].is_string() && p["expiresAt"].is_number())
}

fn counter(value: &Value) -> bool {
    value.as_u64().is_some_and(|v| v < (1_u64 << 53))
}

fn valid_grant(value: &Value) -> bool {
    counter(&value["expiresAtMs"])
        && matches!(
            value["level"].as_str(),
            Some("approval-required" | "auto-accept-edits" | "auto" | "full-access" | "read-only")
        )
}

fn valid_log(entry: &Value) -> bool {
    ["id", "timestampMs", "durationMs", "responseBytes"]
        .iter()
        .all(|key| counter(&entry[*key]))
        && entry["toolName"].is_string()
        && entry["summary"].is_string()
        && entry["truncated"].is_boolean()
        && matches!(
            entry["outcome"].as_str(),
            Some("ok" | "denied" | "invalid" | "error")
        )
}

fn valid_gemini_state(state: &Value) -> bool {
    state["listenerEnabled"].is_boolean()
        && matches!(state["localPort"].as_u64(), Some(1..=65535))
        && state["funnelEnabled"].is_boolean()
        && matches!(state["funnelPort"].as_u64(), Some(8443 | 10000))
        && state["autoCloseFunnel"].is_boolean()
        && state.get("dnsName").is_some_and(nullable_string)
        && ["listener", "tailscale", "funnel", "https", "workspace"]
            .iter()
            .all(|key| {
                matches!(
                    state["checks"][*key].as_str(),
                    Some(
                        "unchecked"
                            | "ready"
                            | "disabled"
                            | "notInstalled"
                            | "offline"
                            | "magicDns"
                            | "https"
                            | "portInUse"
                            | "failed"
                            | "empty"
                    )
                )
            })
        && matches!(
            state["workspaceMode"].as_str(),
            Some("projects" | "folders")
        )
        && strings(&state["folders"])
        && state
            .get("pairing")
            .is_none_or(|p| p["code"].is_string() && valid_grant(p))
        && state["clients"].as_array().is_some_and(|clients| {
            clients.iter().all(|client| {
                client["id"].as_str().is_some_and(|s| !s.is_empty())
                    && client["name"].is_string()
                    && valid_grant(client)
            })
        })
        && state["logs"]
            .as_array()
            .is_some_and(|logs| logs.len() <= 10 && logs.iter().all(valid_log))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn gemini_reply_requires_matching_target_and_valid_nested_fields() {
        let input = json!({"action":"status", "target":"geminiMcp"});
        let state = json!({
            "target":"geminiMcp", "listenerEnabled":true, "localPort":3774,
            "funnelEnabled":false, "funnelPort":8443, "autoCloseFunnel":true, "dnsName":null,
            "workspaceMode":"folders", "folders":["project"],
            "checks":{"listener":"ready","tailscale":"unchecked","funnel":"disabled",
                      "https":"offline","workspace":"empty"},
            "clients":[{"id":"1","name":"client","level":"read-only","expiresAtMs":42}],
            "logs":[{"id":1,"timestampMs":1,"toolName":"read","outcome":"ok",
                     "durationMs":0,"responseBytes":0,"truncated":false,"summary":"read"}]
        });
        assert!(valid_access_state(&input, &state));
        assert!(!valid_access_state(&json!({"action":"status"}), &state));
        let mobile = json!({"enabled":false,"autoClose":true,"mapped":false,
            "status":"unchecked","devices":[],"origin":null});
        assert!(!valid_access_state(&input, &mobile));
        for pointer in [
            "/target",
            "/localPort",
            "/funnelPort",
            "/checks/https",
            "/folders/0",
            "/clients/0/level",
            "/logs/0/durationMs",
            "/logs/0/outcome",
        ] {
            let mut invalid = state.clone();
            if let Some(value) = invalid.pointer_mut(pointer) {
                *value = Value::Null;
            }
            assert!(!valid_access_state(&input, &invalid), "{pointer}");
        }
    }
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
