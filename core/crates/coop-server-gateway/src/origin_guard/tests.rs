use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::middleware;
use axum::routing::get;
use parking_lot::RwLock;

use super::{OriginGuardConfig, origin_guard_middleware};

#[tokio::test]
async fn missing_connect_info_fails_closed_for_desktop_origin()
-> Result<(), Box<dyn std::error::Error>> {
    let cfg = Arc::new(RwLock::new(OriginGuardConfig::default()));
    let app = Router::new()
        .route("/ping", get(|| async { "ok" }))
        .layer(middleware::from_fn_with_state(cfg, origin_guard_middleware));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    let resp = client
        .get(format!("http://{addr}/ping"))
        .header("Origin", "http://coop-code.localhost")
        .send()
        .await?;
    assert_eq!(resp.status(), 403);
    server.abort();

    let cfg2 = Arc::new(RwLock::new(OriginGuardConfig::default()));
    let app2 =
        Router::new()
            .route("/ping", get(|| async { "ok" }))
            .layer(middleware::from_fn_with_state(
                cfg2,
                origin_guard_middleware,
            ));
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr2 = listener2.local_addr()?;
    let server2 = tokio::spawn(async move {
        let _ = axum::serve(
            listener2,
            app2.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let ok_resp = client
        .get(format!("http://{addr2}/ping"))
        .header("Origin", "http://coop-code.localhost")
        .send()
        .await?;
    assert_eq!(ok_resp.status(), 200);
    let duplicate = client
        .get(format!("http://{addr2}/ping"))
        .header("Origin", "http://coop-code.localhost")
        .header("Origin", "https://other.invalid")
        .send()
        .await?;
    assert_eq!(duplicate.status(), 403);
    server2.abort();
    Ok(())
}

#[test]
fn duplicate_authority_headers_are_rejected_before_routing()
-> Result<(), Box<dyn std::error::Error>> {
    use axum::body::Body;
    use axum::http::Request;
    use axum::http::header::{HOST, ORIGIN};

    let cfg = OriginGuardConfig::default();
    let request = Request::builder()
        .uri("/ping")
        .header(HOST, "localhost")
        .header(ORIGIN, "https://localhost")
        .body(Body::empty())?;
    assert!(super::request_decision(&request, &cfg).is_ok());
    for (name, extra) in [
        (HOST, "localhost"),
        (HOST, "other.invalid"),
        (ORIGIN, "https://localhost"),
        (ORIGIN, "https://other.invalid"),
    ] {
        let mut duplicate = Request::builder().uri("/ping").body(Body::empty())?;
        *duplicate.headers_mut() = request.headers().clone();
        duplicate.headers_mut().append(name, extra.parse()?);
        assert!(super::request_decision(&duplicate, &cfg).is_err());
    }
    Ok(())
}

#[test]
fn web_origin_requires_the_effective_http_or_https_port() {
    let accepts = |host, origin, port| {
        let cfg = OriginGuardConfig {
            server_mode: super::ServerMode::Web,
            bound_port: Some(port),
            ..Default::default()
        };
        super::evaluate_origin(
            "/ws",
            &axum::http::Method::GET,
            host,
            Some(origin),
            std::net::Ipv4Addr::LOCALHOST.into(),
            &cfg,
        )
        .is_ok()
    };
    assert!(accepts("localhost", "http://localhost", 80));
    assert!(accepts("::1", "https://[::1]", 443));
    assert!(accepts("localhost", "http://localhost:45123", 45123));
    assert!(!accepts("localhost", "https://localhost", 80));
    assert!(!accepts("::1", "http://[::1]", 443));
    for origin in [
        "http://localhost",
        "https://localhost",
        "http://localhost:65536",
        "http://localhost:+45123",
        "http://localhost:",
        "http://localhost:45123/path",
        "http://localhost:45123?test",
        "http://[localhost]:45123",
        "http://localhost:45123#",
    ] {
        assert!(!accepts("localhost", origin, 45123), "{origin}");
    }
}

#[test]
fn only_the_paired_tailnet_origin_can_use_the_external_https_port() {
    let cfg = OriginGuardConfig {
        bound_port: Some(45123),
        desktop_mobile_access: true,
        paired_mobile_origin: Some("https://paired.ts.net".into()),
        ..Default::default()
    };
    let accepts = |host, origin| {
        super::evaluate_origin(
            "/ws",
            &axum::http::Method::GET,
            host,
            Some(origin),
            std::net::Ipv4Addr::LOCALHOST.into(),
            &cfg,
        )
        .is_ok()
    };
    assert!(accepts("paired.ts.net", "https://paired.ts.net"));
    assert!(!accepts("other.ts.net", "https://other.ts.net"));
    assert!(!accepts("other.ts.net", "https://paired.ts.net"));
}

#[test]
fn unbound_router_checks_the_host_header_port() -> Result<(), Box<dyn std::error::Error>> {
    for (host, origin, allowed) in [
        ("localhost:5100", "http://localhost", false),
        ("localhost:5100", "http://localhost:5100", true),
        ("localhost", "https://localhost:5100", false),
        ("[::1]:443", "https://[::1]", true),
    ] {
        let request = axum::http::Request::builder()
            .uri("/ws")
            .header("host", host)
            .header("origin", origin)
            .body(axum::body::Body::empty())?;
        assert_eq!(
            super::request_decision(&request, &OriginGuardConfig::default()).is_ok(),
            allowed
        );
    }
    Ok(())
}
