use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn rejects_mixed_and_empty_dns_answers() -> Result {
    let good = [
        "8.8.8.8:443".parse()?,
        "[2606:4700:4700::1111]:443".parse()?,
    ];
    for tls in [false, true] {
        assert_eq!(
            checked_answers(good.to_vec(), tls)?.collect::<Vec<_>>(),
            good
        );
        assert!(checked_answers(Vec::new(), tls).is_err());
        for ip in [
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "169.254.169.254",
            "127.1.2.3",
            "192.168.0.1",
            "172.16.0.1",
            "172.31.0.1",
            "224.0.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "::",
            "::1",
            "fd00::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "2001:db8::1",
        ] {
            let address = SocketAddr::new(ip.parse()?, 443);
            assert!(
                checked_answers(vec![good[0], address], tls).is_err(),
                "{ip}"
            );
            assert!(!allowed_url(
                &Url::parse(&format!("https://{address}/x"))?,
                true
            ));
        }
    }
    Ok(())
}

#[test]
fn tun_only_for_https_name_resolution() -> Result {
    let mut cfg = DownloadConfig::new(std::env::temp_dir());
    cfg.proxy = ProxyConfig::None;
    let direct = build_http_client(&cfg)?;
    for ip in ["198.18.0.0", "198.18.0.14", "198.19.255.255"] {
        let addr = SocketAddr::new(ip.parse()?, 443);
        assert!(checked_answers(vec![addr], true).is_ok());
        assert!(checked_answers(vec![addr], false).is_err());
        assert!(checked_answers(vec![addr, "192.168.0.1:443".parse()?], true).is_err());
        assert!(!public_domain(ip));
        assert!(!direct.permits(&Url::parse(&format!("https://{ip}/file"))?));
    }
    assert!(direct.permits(&Url::parse("https://github.com/file")?));
    assert!(!direct.permits(&Url::parse("http://127.0.0.1/file")?));
    Ok(())
}

#[test]
fn default_and_proxied_downloads_fail_closed() -> Result {
    let mut config = DownloadConfig::new(std::env::temp_dir());
    let direct = build_with(&config, |_| None, || None)?;
    let environment = build_with(
        &config,
        |key| (key == "HTTPS_PROXY").then(|| "http://localhost:8080".into()),
        || None,
    )?;
    config.proxy = ProxyConfig::Custom("http://127.0.0.1:9000".into());
    let proxied = build_http_client(&config)?;
    for policy in [direct, environment, proxied] {
        assert!(policy.permits(&Url::parse("https://example.org/file")?));
        for raw in [
            "http://127.0.0.1:9000",
            "https://127.0.0.1",
            "https://[::1]",
            "https://0xa9fea9fe",
            "https://0177.1",
            "https://[fc00::1]",
            "https://router.local",
            "https://metadata.google.internal",
            "https://100.64.2.1",
            "https://198.18.0.14",
            "https://198.19.255.255",
            "https://10.1.2.3",
            "https://localhost.",
            "https://example.org@127.0.0.1",
            "https://intranet",
        ] {
            assert!(!policy.permits(&Url::parse(raw)?), "{raw}");
        }
    }
    Ok(())
}

#[test]
fn only_local_system_https_proxies_are_selected() {
    assert_eq!(
        local_proxy("http=proxy.org:8080;https=127.0.0.1:7890").as_deref(),
        Some("http://127.0.0.1:7890/")
    );
    assert_eq!(
        local_proxy("localhost:8080").as_deref(),
        Some("http://127.0.0.1:8080/")
    );
    assert_eq!(
        local_proxy("[::1]:7890").as_deref(),
        Some("http://[::1]:7890/")
    );
    for bad in [
        "http=127.0.0.1:80",
        "proxy.test:80",
        "user@localhost:123",
        "10.0.0.1:8080",
        "localhost:0",
    ] {
        assert!(local_proxy(bad).is_none(), "{bad}");
    }
}

#[tokio::test]
async fn resolver_blocks_system_loopback_answers() -> Result {
    for https_only in [false, true] {
        let result = PublicResolver { https_only }
            .resolve("localhost".parse()?)
            .await;
        assert!(
            matches!(result,Err(err) if err.downcast_ref::<std::io::Error>()
            .is_some_and(|e|e.kind()==std::io::ErrorKind::PermissionDenied))
        );
    }
    Ok(())
}

#[tokio::test]
async fn connect_uses_proxy_dns_and_rechecks_redirects() -> Result {
    for mode in ["HTTPS_PROXY", "https_proxy", "custom", "system"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let mut config = DownloadConfig::new(std::env::temp_dir());
        config.timeout = Duration::from_secs(4);
        if mode == "custom" {
            config.proxy = ProxyConfig::Custom(endpoint.clone());
        }
        let policy = build_with(
            &config,
            |key| (key == mode).then(|| endpoint.clone()),
            || (mode == "system").then(|| endpoint.clone()),
        )?;
        assert!(policy.get("https://198.18.0.14", 0, "test").await.is_err());
        let handle = tokio::spawn(async move {
            let (socket, _) = listener.accept().await?;
            let mut stream = BufReader::new(socket);
            let mut line = String::new();
            stream.read_line(&mut line).await?;
            stream
                .get_mut()
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await?;
            Ok::<_, std::io::Error>(line)
        });
        let dest = "https://cdn.example.invalid/asset";
        assert!(policy.get(dest, 0, "test").await.is_err());
        let line = tokio::time::timeout(Duration::from_secs(4), handle).await???;
        assert_eq!(line, "CONNECT cdn.example.invalid:443 HTTP/1.1\r\n");
        for next in [
            "http://example.org",
            "https://198.18.0.14",
            "https://169.254.169.254",
            "https://127.0.0.1",
        ] {
            assert!(!allowed_redirect(
                &Url::parse(dest)?,
                &Url::parse(next)?,
                true
            ));
        }
    }
    Ok(())
}
