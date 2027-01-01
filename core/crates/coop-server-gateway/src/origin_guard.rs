//! Host header guard, multi-scheme desktop Origin allowlist, `/mcp` 403 Origin block, and mobile request classifier
//! WebView2/WebKitGTK/Electron origins require `ServerMode::Desktop` + loopback peer + no CORS credentials; `/mcp` rejects any `Origin` before auth

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE, HOST, ORIGIN, VARY,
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
const CORS_ALLOW_HEADERS: &str = "authorization, baggage, b3, content-type, dpop, traceparent, tracestate, x-coop-orchestration-protocol";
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
    let Some((host, Some(port))) = parse_authority(authority) else {
        return false;
    };
    bound_port.is_none_or(|expected| port == expected)
        && matches!(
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

// Parse the port with the authority so an invalid port can never become an
// omitted one. An Origin is a serialized origin, not a URL with a path.
fn parse_authority(raw: &str) -> Option<(&str, Option<u16>)> {
    if raw.is_empty()
        || raw.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#' | b',')
        })
    {
        return None;
    }
    let (host, suffix) = if let Some(rest) = raw.strip_prefix('[') {
        let (addr, suffix) = rest.split_once(']')?;
        addr.parse::<std::net::Ipv6Addr>().ok()?;
        (addr, suffix)
    } else {
        let (host, suffix) = raw.split_at(raw.find(':').unwrap_or(raw.len()));
        if host.is_empty() || host.contains(['[', ']']) {
            return None;
        }
        (host, suffix)
    };
    if suffix.is_empty() {
        return Some((host, None));
    }
    let digits = suffix.strip_prefix(':')?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = digits.parse::<u16>().ok().filter(|p| *p != 0)?;
    Some((host, Some(port)))
}

pub fn parse_host_header(raw: &str) -> Result<String, GatewayError> {
    parse_authority(raw.trim())
        .map(|(host, _)| host.to_ascii_lowercase())
        .ok_or_else(|| GatewayError::HostRejected {
            host: raw.to_owned(),
        })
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
            v4.is_loopback() || v4.is_private() || (o[0] == 100 && (64..=127).contains(&o[1]))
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

fn default_port(origin: &str) -> Option<u16> {
    match origin.split_once("://")?.0 {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn http_origin(raw: &str) -> Option<(&str, u16)> {
    let (host, port) = parse_authority(raw.split_once("://")?.1)?;
    Some((host, port.unwrap_or(default_port(raw)?)))
}

pub fn validate_host_header(
    raw_host: &str,
    cfg: &OriginGuardConfig,
) -> Result<String, GatewayError> {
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
        && normalized
            .parse::<IpAddr>()
            .is_ok_and(is_private_network_ip)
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
    evaluate_origin_at_port(
        path,
        method,
        parsed_host,
        origin,
        peer_ip,
        cfg,
        cfg.bound_port,
    )
}

fn evaluate_origin_at_port(
    path: &str,
    method: &Method,
    parsed_host: &str,
    origin: Option<&str>,
    peer_ip: IpAddr,
    cfg: &OriginGuardConfig,
    port: Option<u16>,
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
    if is_desktop_renderer_origin(raw_origin) || is_desktop_loopback_origin(raw_origin, port) {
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
    // Tailscale Serve terminates HTTPS on the paired external origin.
    let paired = cfg.desktop_mobile_access
        && is_loopback_ip(peer_ip)
        && cfg.paired_mobile_origin.as_deref() == Some(raw_origin);
    if let Some((host, origin_port)) = http_origin(raw_origin)
        && host.eq_ignore_ascii_case(parsed_host)
        && (paired || port.is_none_or(|expected| origin_port == expected))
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
    let paired_origin =
        cfg.paired_mobile_origin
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
    if let Some(xfh) = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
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

fn request_decision(
    req: &Request<Body>,
    cfg: &OriginGuardConfig,
) -> Result<OriginDecision, String> {
    let headers = req.headers();
    for name in [HOST, ORIGIN] {
        if headers.get_all(&name).iter().nth(1).is_some() {
            return Err(format!("duplicate {name} header"));
        }
    }
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let raw_host = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let parsed_host = validate_host_header(raw_host, cfg).map_err(|err| err.to_string())?;
    let origin = headers
        .get(ORIGIN)
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| "invalid Origin header")?;
    // Embedded routers can lack a listener port. In that case use the
    // request authority, including the scheme default if both omit it.
    let port = cfg.bound_port.or_else(|| {
        parse_authority(raw_host.trim())
            .and_then(|(_, port)| port)
            .or_else(|| origin.and_then(default_port))
    });
    evaluate_origin_at_port(
        req.uri().path(),
        req.method(),
        &parsed_host,
        origin,
        peer_ip,
        cfg,
        port,
    )
    .map_err(|err| err.to_string())
}

/// Axum middleware enforcing Host validation, `/mcp` 403 Origin block, mobile Origin check, and desktop CORS.
pub async fn origin_guard_middleware(
    State(cfg): State<std::sync::Arc<parking_lot::RwLock<OriginGuardConfig>>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let decision = match request_decision(&req, &cfg.read()) {
        Ok(d) => d,
        Err(err) => return (StatusCode::FORBIDDEN, err).into_response(),
    };
    if req.method() == Method::OPTIONS && decision.cors_allow_origin.is_some() {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(resp.headers_mut(), &decision);
        return resp;
    }
    let gzip = crate::compression::snapshot_request(&req);
    let mut resp = next.run(req).await;
    if gzip {
        resp = crate::compression::snapshot_response(resp).await;
    }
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
mod tests;
