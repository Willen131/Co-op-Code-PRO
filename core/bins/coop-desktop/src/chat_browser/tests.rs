use super::super::*;
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn windows_detection_only_returns_a_listening_local_http_proxy() -> TestResult {
    let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = socket.local_addr()?.to_string();
    let saved = format!("http=localhost:1;HTTPS=http://{address}");
    assert_eq!(
        super::proxy::detect(&saved).as_deref(),
        Some(address.as_str())
    );
    drop(socket);
    assert!(super::proxy::detect(&saved).is_none());
    for invalid in [
        "127.0.0.1:65536",
        "user:pass@localhost:42",
        "socks=localhost:123",
        "https=proxy.invalid:8080",
        "[::1]:009",
    ] {
        assert!(super::proxy::detect(invalid).is_none());
    }
    let rules = super::proxy::System {
        rules: "http=localhost:2;https=127.0.0.1:3".into(),
        bypass: "*.internal;<local>".into(),
        automatic: false,
    };
    assert_eq!(
        rules
            .proxy(&reqwest::Url::parse("https://example.invalid/")?)?
            .and_then(|url| url.port()),
        Some(3)
    );
    assert!(
        rules
            .proxy(&reqwest::Url::parse("https://a.internal/")?)?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn isolated_head_requests_are_deduplicated_and_never_follow_redirects() -> TestResult {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut socket, _) = listener.accept().await?;
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") && request.len() < 4096 {
                request.push(socket.read_u8().await?);
            }
            let request = String::from_utf8_lossy(&request).to_lowercase();
            assert!(!request.contains("authorization:") && !request.contains("cookie:"));
            assert!(request.contains("cache-control: no-store"));
            let status = match request.split("\r\n").next() {
                Some("head /missing http/1.1") => "410 Gone",
                Some("head /redirect http/1.1") => "302 Found",
                Some("head /auth http/1.1") => "403 Forbidden",
                Some("head http://127.0.0.1:1/test http/1.1") => {
                    "407 Proxy Authentication Required"
                }
                _ => return Err(std::io::Error::other("Invalid probe request")),
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\nLocation: http://127.0.0.1:1/ignored\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(reply.as_bytes()).await?;
        }
        std::io::Result::Ok(())
    });
    let results = tokio::task::spawn_blocking(move || {
        let host = LiveDesktopHostPort::default();
        let urls = ["missing", "redirect", "missing", "auth"].map(|p| format!("http://{addr}/{p}"));
        let direct = host.invoke_host(
            TEST_CHAT_BROWSER_PROXY_CHANNEL,
            &json!({"address":"","urls":urls}),
        )?;
        let manual = host.invoke_host(
            TEST_CHAT_BROWSER_PROXY_CHANNEL,
            &json!({"address":addr.to_string(),"urls":["http://127.0.0.1:1/test"]}),
        )?;
        Result::<_, IpcError>::Ok((direct, manual))
    })
    .await??;
    let (direct, manual) = results;
    assert_eq!(direct.as_array().map(Vec::len), Some(3));
    assert_eq!(direct[0]["outcome"], "notFound");
    assert_eq!(direct[0]["route"], "direct");
    assert_eq!(direct[1]["httpStatus"], 302);
    assert_eq!(direct[2]["outcome"], "reachable");
    assert_eq!(manual[0]["outcome"], "proxyAuthRequired");
    assert_eq!(manual[0]["route"], "manual");
    server.await??;
    Ok(())
}

#[test]
fn permission_probe_rejects_unknown_panes_and_does_not_grant_full_disk_access() -> TestResult {
    let host = LiveDesktopHostPort::default();
    assert!(
        host.invoke_host(CHECK_SYSTEM_PERMISSION_CHANNEL, &json!("invalid"))
            .is_err()
    );
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        host.invoke_host(CHECK_SYSTEM_PERMISSION_CHANNEL, &json!("full-disk-access"))?,
        false
    );
    Ok(())
}

#[test]
fn proxy_probe_validates_local_settings_and_rejects_noncanonical_targets() {
    let host = LiveDesktopHostPort::default();
    for payload in [
        json!({"address":"remote:3128","urls":["http://127.0.0.1/"]}),
        json!({"address":"localhost:0","urls":["http://127.0.0.1/"]}),
        json!({"address":"127.0.0.1:3","urls":[]}),
        json!({"address":"","urls":["http://user:pass@127.0.0.1/"]}),
        json!({"address":"","urls":["http://127.0.0.1/path#fragment"]}),
        json!({"address":"","urls":["file:///test"]}),
        json!({"address":"","urls":vec!["http://127.0.0.1/";11]}),
    ] {
        assert!(
            host.invoke_host(TEST_CHAT_BROWSER_PROXY_CHANNEL, &payload)
                .is_err()
        );
    }
}

#[test]
fn clear_site_data_uses_only_the_explicit_chat_partition() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .ok_or("workspace")?
        .join(".tmp")
        .join(format!("chat-site-data-{}", rand::random::<u64>()));
    fs::create_dir_all(&root)?;
    let host = LiveDesktopHostPort {
        home_dir: Some(root.clone()),
        ..Default::default()
    };
    assert!(
        host.invoke_host(CLEAR_CHAT_SITE_DATA_CHANNEL, &Value::Null)
            .is_err()
    );
    let partitions = root.join("desktop-userdata/Partitions");
    let chat = partitions.join("coop-chat-browser");
    let preview = partitions.join("preview");
    for dir in [&preview, &chat] {
        fs::create_dir_all(dir.join("Network"))?;
        fs::write(dir.join("Network/Cookies"), "synthetic")?;
        fs::create_dir(dir.join("IndexedDB"))?;
        fs::write(dir.join("IndexedDB/content"), "synthetic")?;
        fs::write(dir.join("Preferences"), "keep")?;
    }
    fs::write(root.join("desktop-userdata/SingletonLock"), "locked")?;
    assert!(
        host.invoke_host(CLEAR_CHAT_SITE_DATA_CHANNEL, &Value::Null)
            .is_err()
    );
    assert!(chat.join("Network/Cookies").exists());
    fs::remove_file(root.join("desktop-userdata/SingletonLock"))?;
    assert!(
        host.invoke_host(CLEAR_CHAT_SITE_DATA_CHANNEL, &json!({"path":preview}))
            .is_err()
    );
    assert_eq!(
        host.invoke_host(CLEAR_CHAT_SITE_DATA_CHANNEL, &Value::Null)?,
        Value::Null
    );
    assert!(!chat.join("Network/Cookies").exists());
    assert!(!chat.join("IndexedDB").exists());
    assert!(preview.join("Network/Cookies").exists());
    assert!(preview.join("IndexedDB/content").exists());
    assert_eq!(fs::read_to_string(chat.join("Preferences"))?, "keep");
    fs::remove_dir_all(root)?;
    Ok(())
}
