use super::*;

#[test]
fn desktop_webview2_and_webkitgtk_origins_require_desktop_mode_and_loopback_peer() -> TestResult {
    let desktop_cfg = OriginGuardConfig {
        server_mode: ServerMode::Desktop,
        ..OriginGuardConfig::default()
    };
    let web_cfg = OriginGuardConfig {
        server_mode: ServerMode::Web,
        ..OriginGuardConfig::default()
    };
    let loopback_v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let loopback_v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let remote_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));

    for origin in [
        "coop-code://app",
        "coop-code-dev://app",
        "http://coop-code.localhost",
        "coop-code://localhost",
    ] {
        let ok_v4 = evaluate_origin(
            "/api/auth/session",
            &Method::GET,
            "127.0.0.1",
            Some(origin),
            loopback_v4,
            &desktop_cfg,
        )?;
        assert_eq!(ok_v4.cors_allow_origin.as_deref(), Some(origin));
        assert!(!ok_v4.allow_credentials);

        let ok_v6 = evaluate_origin(
            "/api/auth/session",
            &Method::GET,
            "::1",
            Some(origin),
            loopback_v6,
            &desktop_cfg,
        )?;
        assert_eq!(ok_v6.cors_allow_origin.as_deref(), Some(origin));
        assert!(!ok_v6.allow_credentials);

        assert!(
            evaluate_origin(
                "/api/auth/session",
                &Method::GET,
                "127.0.0.1",
                Some(origin),
                loopback_v4,
                &web_cfg,
            )
            .is_err(),
            "desktop origin `{origin}` must fail in Web mode"
        );
        assert!(
            evaluate_origin(
                "/api/auth/session",
                &Method::GET,
                "127.0.0.1",
                Some(origin),
                remote_ip,
                &desktop_cfg,
            )
            .is_err(),
            "desktop origin `{origin}` must fail for non-loopback peer"
        );
    }

    assert!(
        evaluate_origin(
            "/api/auth/session",
            &Method::GET,
            "127.0.0.1",
            Some("http://evil.localhost"),
            loopback_v4,
            &desktop_cfg,
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn host_header_guard_and_mobile_origin_enforcement() -> TestResult {
    let cfg = OriginGuardConfig {
        server_mode: ServerMode::Desktop,
        desktop_mobile_access: true,
        active_tailnet_hosts: vec![String::from("mybox.tail123.ts.net")],
        paired_mobile_origin: Some(String::from("https://mybox.tail123.ts.net")),
        ..OriginGuardConfig::default()
    };
    assert_eq!(validate_host_header("127.0.0.1:4200", &cfg)?, "127.0.0.1");
    assert_eq!(validate_host_header("[::1]:4200", &cfg)?, "::1");
    assert_eq!(validate_host_header("localhost", &cfg)?, "localhost");
    assert_eq!(validate_host_header("coop-code.localhost", &cfg)?, "coop-code.localhost");
    assert_eq!(
        validate_host_header("mybox.tail123.ts.net", &cfg)?,
        "mybox.tail123.ts.net"
    );
    assert!(validate_host_header("evil.example:80", &cfg).is_err());
    assert!(validate_host_header("127.0.0.1@evil.example", &cfg).is_err());

    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    assert!(
        evaluate_origin(
            "/api/mobile/files",
            &Method::POST,
            "mybox.tail123.ts.net",
            Some("https://mybox.tail123.ts.net"),
            loopback,
            &cfg,
        )
        .is_ok()
    );
    assert!(
        evaluate_origin(
            "/api/mobile/files",
            &Method::POST,
            "mybox.tail123.ts.net",
            Some("http://coop-code.localhost"),
            loopback,
            &cfg,
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn desktop_loopback_bound_port_origins_allowed_while_mcp_blocked() -> TestResult {
    let cfg = OriginGuardConfig {
        server_mode: ServerMode::Desktop,
        bound_port: Some(45123),
        ..OriginGuardConfig::default()
    };
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    for origin in [
        "http://127.0.0.1:45123",
        "http://localhost:45123",
        "http://coop-code.localhost",
    ] {
        let ok = evaluate_origin("/api/auth/session", &Method::GET, "127.0.0.1", Some(origin), loopback, &cfg)?;
        assert_eq!(ok.cors_allow_origin.as_deref(), Some(origin));
        assert!(evaluate_origin("/mcp", &Method::POST, "127.0.0.1", Some(origin), loopback, &cfg).is_err());
    }
    assert!(evaluate_origin("/api/auth/session", &Method::GET, "127.0.0.1", Some("http://127.0.0.1:9999"), loopback, &cfg).is_err());
    assert!(evaluate_origin("/api/auth/session", &Method::GET, "127.0.0.1", Some("http://evil.localhost"), loopback, &cfg).is_err());
    Ok(())
}
