//! @layer L3
//! @purpose Negotiate socket framing and local liveness policy.
//! @invariants Forwarded and remote clients keep heartbeats.
//! @public-surface parse_protocol_version, parse_frame_parts_enabled, build_ws_htu, quiet_local
use super::{HOST, HeaderMap, ORCHESTRATION_PROTOCOL_HEADER, WsUpgradeQuery};

pub(super) fn parse_protocol_version(query: &WsUpgradeQuery, headers: &HeaderMap) -> Option<u32> {
    query.orchestration_protocol.as_deref()
        .or_else(|| headers.get(ORCHESTRATION_PROTOCOL_HEADER)?.to_str().ok())
        .and_then(|s| s.trim().parse().ok())
}

pub(super) fn parse_frame_parts_enabled(query: &WsUpgradeQuery) -> bool {
    matches!(query.frame_parts.as_deref(), Some("1" | "true" | "TRUE" | "yes"))
}

pub(super) fn build_ws_htu(headers: &HeaderMap) -> String {
    let host = headers.get(HOST).and_then(|v| v.to_str().ok()).unwrap_or("127.0.0.1");
    let scheme = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok())
        .filter(|p| *p == "https").unwrap_or("http");
    format!("{scheme}://{host}/ws")
}

pub(super) fn quiet_local(query: &WsUpgradeQuery, headers: &HeaderMap) -> bool {
    query.quiet_local.as_deref() == Some("1")
        && !headers.keys().any(|k| k == "forwarded" || k.as_str().starts_with("x-forwarded-"))
        && headers.get(HOST).and_then(|h| h.to_str().ok())
            .and_then(|h| h.parse::<axum::http::uri::Authority>().ok())
            .is_some_and(|h| crate::origin_guard::is_loopback_hostname(h.host().trim_matches(['[', ']'])))
}
