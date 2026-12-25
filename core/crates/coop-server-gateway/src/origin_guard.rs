//! @layer L3
//! @purpose Host header guard, multi-scheme desktop Origin allowlist, `/mcp` 403 Origin block, and mobile request classifier
//! @invariants WebView2/WebKitGTK/Electron origins require `ServerMode::Desktop` + loopback peer + no CORS credentials; `/mcp` rejects any `Origin` before auth
//! @public-surface ServerMode, OriginGuardConfig, OriginDecision, MobileRequestClass, DESKTOP_RENDERER_ORIGINS, validate_host_header, evaluate_origin, classify_mobile_request, origin_guard_middleware

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS,
    ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE, HOST,
    ORIGIN, VARY,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::GatewayError;

/// Exact desktop renderer origins (Electron, Win32 WebView2, Linux WebKitGTK).
pub const DESKTOP_RENDERER_ORIGINS: &[&str] = &[
    "coop-code://app",
    "coop-code-dev://app",
    "http://coop-code.localhost",
    "http://coop-code-dev.localhost",
    "coop-code://localhost",
    "coop-code-dev://localhost",
];

const CORS_ALLOW_METHODS: &str = "GET, POST, OPTIONS";
const CORS_ALLOW_HEADERS: &str =
    "authorization, baggage, b3, content-type, dpop, traceparent, tracestate, x-coop-orchestration-protocol";
const CORS_MAX_AGE: &str = "600";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerMode {
    Desktop,
    Web,
}

#[derive(Debug, Clone)]
pub struct OriginGuardConfig {
    pub server_mode: ServerMode,
    pub bind_host: String,
    pub bound_port: Option<u16>,
    pub desktop_mobile_access: bool,
    pub active_tailnet_hosts: Vec<String>,
    pub paired_mobile_origin: Option<String>,
    pub paired_mobile_login: Option<String>,
    pub dev_url: Option<String>,
    pub dev_allowed_origins: Vec<String>,
}

impl Default for OriginGuardConfig {
    fn default() -> Self {
        Self {
            server_mode: ServerMode::Desktop,
            bind_host: String::from("127.0.0.1"),
            bound_port: None,
            desktop_mobile_access: false,
            active_tailnet_hosts: Vec::new(),
            paired_mobile_origin: None,
            paired_mobile_login: None,
            dev_url: None,
            dev_allowed_origins: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginDecision {
    pub cors_allow_origin: Option<String>,
    pub allow_credentials: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobileRequestClass {
    Local,
    Mobile,
}

pub fn is_desktop_renderer_origin(origin: &str) -> bool {
    DESKTOP_RENDERER_ORIGINS.contains(&origin)
}

pub fn is_desktop_loopback_origin(origin: &str, bound_port: Option<u16>) -> bool {
    let Some(authority) = origin.strip_prefix("http://") else {
        return false;
    };
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'/' | b'?' | b'#' | b'@'))
    {
        return false;
    }
    let (host, port_str) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((addr, after)) = rest.split_once("]:") else {
            return false;
        };
        (addr, after)
    } else {
        let Some((h, p)) = authority.rsplit_once(':') else {
            return false;
        };
        (h, p)
    };
    let Ok(port) = port_str.parse::<u16>() else {
        return false;
    };
    if port == 0 {
        return false;
    }
    if let Some(expected) = bound_port
        && port != expected
    {
        return false;
    }
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

pub fn parse_host_header(raw: &str) -> Result<String, GatewayError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'/' | b'\\' | b'@'))
    {
        return Err(GatewayError::HostRejected {
            host: raw.to_owned(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((addr, after)) = rest.split_once(']') else {
            return Err(GatewayError::HostRejected {
                host: raw.to_owned(),
            });
        };
        if !after.is_empty() {
            let Some(port) = after.strip_prefix(':') else {
                return Err(GatewayError::HostRejected {
                    host: raw.to_owned(),
                });
            };
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return Err(GatewayError::HostRejected {
                    host: raw.to_owned(),
                });
            }
        }
        return Ok(addr.to_ascii_lowercase());
    }
    let host = match trimmed.rsplit_once(':') {
        Some((h, port)) if !h.contains(':') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => {
            return Err(GatewayError::HostRejected {
                host: raw.to_owned(),
            });
        }
        None => trimmed,
    };
    if host.is_empty() {
        return Err(GatewayError::HostRejected {
            host: raw.to_owned(),
        });
    }
    Ok(host.to_ascii_lowercase())
}

pub fn is_loopback_hostname(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    lower.parse::<IpAddr>().is_ok_and(is_loopback_ip)
}

pub fn is_tailnet_hostname(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower.ends_with(".ts.net") {
        return true;
    }
    if let Ok(IpAddr::V6(v6)) = lower.parse::<IpAddr>() {
        let segs = v6.segments();
        return segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0;
    }
    false
}

pub fn is_private_network_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_link_local() {
                return false;
            }
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || (o[0] == 100 && (64..=127).contains(&o[1]))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_network_ip(IpAddr::V4(v4));
            }
            v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

fn origin_host(origin: &str) -> Option<String> {
    let after_scheme = origin.split_once("://")?.1;
    let authority = after_scheme.split('/').next()?;
    parse_host_header(authority).ok()
}

fn origin_port(origin: &str) -> Option<u16> {
    let after_scheme = origin.split_once("://")?.1;
    let authority = after_scheme.split('/').next()?;
    let port_str = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once("]:")?.1
    } else {
        authority.rsplit_once(':')?.1
    };
    port_str.parse::<u16>().ok()
}

fn same_origin_port_matches(raw_origin: &str, bound_port: Option<u16>) -> bool {
    let Some(expected) = bound_port else {
        return true;
    };
    origin_port(raw_origin).is_none_or(|port| port == expected)
}

pub fn validate_host_header(raw_host: &str, cfg: &OriginGuardConfig) -> Result<String, GatewayError> {
    let host = parse_host_header(raw_host)?;
    let normalized = host.trim_end_matches('.');
    if is_loopback_hostname(normalized) || is_tailnet_hostname(normalized) {
        return Ok(normalized.to_owned());
    }
    if cfg
        .active_tailnet_hosts
        .iter()
        .any(|h| h.trim_end_matches('.').eq_ignore_ascii_case(normalized))
    {
        return Ok(normalized.to_owned());
    }
    let bind_norm = cfg.bind_host.trim().to_ascii_lowercase();
    if !bind_norm.is_empty() && bind_norm == normalized {
        return Ok(normalized.to_owned());
    }
    if matches!(bind_norm.as_str(), "0.0.0.0" | "::" | "[::]")
        && normalized.parse::<IpAddr>().is_ok_and(is_private_network_ip)
    {
        return Ok(normalized.to_owned());
    }
    if cfg
        .dev_url
        .as_deref()
        .and_then(origin_host)
        .is_some_and(|h| h == normalized)
    {
        return Ok(normalized.to_owned());
    }
    if cfg
        .dev_allowed_origins
        .iter()
        .filter_map(|o| origin_host(o))
        .any(|h| h == normalized)
    {
        return Ok(normalized.to_owned());
    }
    Err(GatewayError::HostRejected {
        host: raw_host.to_owned(),
    })
}

fn is_mcp_path(path: &str) -> bool {
    path == "/mcp" || path.starts_with("/mcp/")
}

fn is_mobile_api_path(path: &str) -> bool {
    path == "/api/mobile" || path.starts_with("/api/mobile/")
}

pub fn evaluate_origin(
    path: &str,
    method: &Method,
    parsed_host: &str,
    origin: Option<&str>,
    peer_ip: IpAddr,
    cfg: &OriginGuardConfig,
) -> Result<OriginDecision, GatewayError> {
    if is_mcp_path(path) {
        if let Some(raw_origin) = origin {
            return Err(GatewayError::OriginRejected {
                origin: raw_origin.to_owned(),
            });
        }
        return Ok(OriginDecision {
            cors_allow_origin: None,
            allow_credentials: false,
        });
    }
    if is_mobile_api_path(path) {
        if let Some(raw_origin) = origin {
            let matches_paired = cfg
                .paired_mobile_origin
                .as_deref()
                .is_some_and(|paired| paired == raw_origin);
            if !matches_paired {
                return Err(GatewayError::OriginRejected {
                    origin: raw_origin.to_owned(),
                });
            }
            return Ok(OriginDecision {
                cors_allow_origin: Some(raw_origin.to_owned()),
                allow_credentials: false,
            });
        }
        if cfg.desktop_mobile_access
            && !matches!(*method, Method::GET | Method::HEAD)
            && cfg.paired_mobile_origin.is_some()
            && !is_loopback_hostname(parsed_host)
        {
            return Err(GatewayError::OriginRejected {
                origin: String::from("<missing>"),
            });
        }
        return Ok(OriginDecision {
            cors_allow_origin: None,
            allow_credentials: false,
        });
    }
    let Some(raw_origin) = origin else {
        return Ok(OriginDecision {
            cors_allow_origin: None,
            allow_credentials: false,
        });
    };
    if is_desktop_renderer_origin(raw_origin)
        || is_desktop_loopback_origin(raw_origin, cfg.bound_port)
    {
        if cfg.server_mode == ServerMode::Desktop
            && is_loopback_ip(peer_ip)
            && is_loopback_hostname(parsed_host)
        {
            return Ok(OriginDecision {
                cors_allow_origin: Some(raw_origin.to_owned()),
                allow_credentials: false,
            });
        }
        if is_desktop_renderer_origin(raw_origin) {
            return Err(GatewayError::OriginRejected {
                origin: raw_origin.to_owned(),
            });
        }
    }
    if cfg.dev_url.as_deref() == Some(raw_origin) {
        return Ok(OriginDecision {
            cors_allow_origin: Some(raw_origin.to_owned()),
            allow_credentials: true,
        });
    }
    if cfg.dev_allowed_origins.iter().any(|o| o == raw_origin) {
        return Ok(OriginDecision {
            cors_allow_origin: Some(raw_origin.to_owned()),
            allow_credentials: false,
        });
    }
    if let Some(orig_host) = origin_host(raw_origin)
        && orig_host == parsed_host
        && same_origin_port_matches(raw_origin, cfg.bound_port)
        && (raw_origin.starts_with("http://") || raw_origin.starts_with("https://"))
    {
        return Ok(OriginDecision {
            cors_allow_origin: None,
            allow_credentials: false,
        });
    }
    Err(GatewayError::OriginRejected {
        origin: raw_origin.to_owned(),
    })
}

pub fn classify_mobile_request(
    peer_ip: IpAddr,
    headers: &HeaderMap,
    cfg: &OriginGuardConfig,
) -> Result<MobileRequestClass, GatewayError> {
    if !is_loopback_ip(peer_ip) {
        return Err(GatewayError::OriginRejected {
            origin: peer_ip.to_string(),
        });
    }
    let raw_host = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host = parse_host_header(raw_host)?;
    let has_forwarded = headers
        .keys()
        .any(|k| k.as_str().starts_with("x-forwarded-"));
    let ts_login = headers
        .get("tailscale-user-login")
        .and_then(|v| v.to_str().ok());
    if is_loopback_hostname(&host) && !has_forwarded && ts_login.is_none() {
        return Ok(MobileRequestClass::Local);
    }
    if headers.contains_key("tailscale-funnel-request") {
        return Err(GatewayError::OriginRejected {
            origin: String::from("tailscale-funnel-request"),
        });
    }
    let paired_origin = cfg
        .paired_mobile_origin
        .as_deref()
        .ok_or_else(|| GatewayError::OriginRejected {
            origin: host.clone(),
        })?;
    let expected_host = origin_host(paired_origin).ok_or_else(|| GatewayError::OriginRejected {
        origin: paired_origin.to_owned(),
    })?;
    if host != expected_host {
        return Err(GatewayError::HostRejected { host });
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok());
    if proto != Some("https") {
        return Err(GatewayError::OriginRejected {
            origin: String::from("non-https-mobile-transport"),
        });
    }
    if let Some(xfh) = headers.get("x-forwarded-host").and_then(|v| v.to_str().ok())
        && parse_host_header(xfh)? != host
    {
        return Err(GatewayError::HostRejected {
            host: xfh.to_owned(),
        });
    }
    if let Some(expected_login) = cfg.paired_mobile_login.as_deref() {
        let matches_login = ts_login.is_some_and(|l| l.eq_ignore_ascii_case(expected_login));
        if !matches_login {
            return Err(GatewayError::OriginRejected {
                origin: String::from("tailscale-login-mismatch"),
            });
        }
    }
    Ok(MobileRequestClass::Mobile)
}

/// Axum middleware enforcing Host validation, `/mcp` 403 Origin block, mobile Origin check, and desktop CORS.
pub async fn origin_guard_middleware(
    State(cfg): State<std::sync::Arc<parking_lot::RwLock<OriginGuardConfig>>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let guard_cfg = cfg.read().clone();
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let path = req.uri().path().to_owned();
    let method = req.method().clone();
    let raw_host = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let parsed_host = match validate_host_header(raw_host, &guard_cfg) {
        Ok(h) => h,
        Err(err) => return (StatusCode::FORBIDDEN, err.to_string()).into_response(),
    };
    let origin = match req.headers().get(ORIGIN) {
        Some(val) => match val.to_str() {
            Ok(s) => Some(s),
            Err(_) => {
                return (StatusCode::FORBIDDEN, "invalid Origin header").into_response();
            }
        },
        None => None,
    };
    let decision = match evaluate_origin(&path, &method, &parsed_host, origin, peer_ip, &guard_cfg) {
        Ok(d) => d,
        Err(err) => return (StatusCode::FORBIDDEN, err.to_string()).into_response(),
    };
    if method == Method::OPTIONS && decision.cors_allow_origin.is_some() {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(resp.headers_mut(), &decision);
        return resp;
    }
    let mut resp = next.run(req).await;
    if decision.cors_allow_origin.is_some() {
        apply_cors_headers(resp.headers_mut(), &decision);
    }
    resp
}

fn apply_cors_headers(headers: &mut HeaderMap, decision: &OriginDecision) {
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = &decision.cors_allow_origin
        && let Ok(val) = HeaderValue::from_str(origin)
    {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(CORS_ALLOW_METHODS),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(CORS_ALLOW_HEADERS),
    );
    headers.insert(
        ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static(CORS_MAX_AGE),
    );
    if decision.allow_credentials {
        headers.insert(
            ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
    }
}

#[cfg(test)]
mod tests {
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

        let resp = reqwest::Client::new()
            .get(format!("http://{addr}/ping"))
            .header("Origin", "http://coop-code.localhost")
            .send()
            .await?;
        assert_eq!(resp.status(), 403);
        server.abort();

        let cfg2 = Arc::new(RwLock::new(OriginGuardConfig::default()));
        let app2 = Router::new()
            .route("/ping", get(|| async { "ok" }))
            .layer(middleware::from_fn_with_state(cfg2, origin_guard_middleware));
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr2 = listener2.local_addr()?;
        let server2 = tokio::spawn(async move {
            let _ = axum::serve(
                listener2,
                app2.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let ok_resp = reqwest::Client::new()
            .get(format!("http://{addr2}/ping"))
            .header("Origin", "http://coop-code.localhost")
            .send()
            .await?;
        assert_eq!(ok_resp.status(), 200);
        server2.abort();
        Ok(())
    }
}
