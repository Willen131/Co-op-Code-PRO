use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};

use crate::oauth::{MAX_REDIRECT_URI_LENGTH, McpOAuthUrls};

pub fn compute_pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub fn verify_pkce_s256(verifier: &str, challenge: &str) -> bool {
    if !is_valid_code_verifier(verifier) || !is_valid_code_challenge(challenge) {
        return false;
    }
    let computed = compute_pkce_challenge(verifier);
    timing_safe_eq(computed.as_bytes(), challenge.as_bytes())
}

pub fn timing_safe_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub fn is_valid_code_challenge(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn is_valid_code_verifier(value: &str) -> bool {
    (43..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedUri<'a> {
    scheme: &'a str,
    host: &'a str,
    path_and_query: &'a str,
    canonical_no_fragment: String,
}

pub(crate) fn parse_redirect_uri(value: &str) -> Option<ParsedUri<'_>> {
    if value.is_empty() || value.len() > MAX_REDIRECT_URI_LENGTH || value.contains('#') {
        return None;
    }
    let (scheme, rest) = value.split_once("://")?;
    let is_https = scheme.eq_ignore_ascii_case("https");
    let is_http = scheme.eq_ignore_ascii_case("http");
    if !is_https && !is_http {
        return None;
    }
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let path_and_query = if authority_end < rest.len() { &rest[authority_end..] } else { "/" };
    let host = strip_port(authority)?;
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    if is_http && !loopback {
        return None;
    }
    let canon_scheme = if is_https { "https" } else { "http" };
    Some(ParsedUri {
        scheme: canon_scheme,
        host,
        path_and_query,
        canonical_no_fragment: format!(
            "{canon_scheme}://{}{path_and_query}",
            authority.to_ascii_lowercase()
        ),
    })
}

fn strip_port(authority: &str) -> Option<&str> {
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let close = after_bracket.find(']')?;
        let host = &authority[..=close + 1];
        let rest = &after_bracket[close + 1..];
        if !rest.is_empty() {
            let port = rest.strip_prefix(':')?;
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        return Some(host);
    }
    if let Some((host, port)) = authority.rsplit_once(':') {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return Some(host);
    }
    Some(authority)
}

/// Loopback redirects ignore port (RFC 8252 §7.3); HTTPS redirects match strictly.
pub fn redirect_matches(registered: &str, presented: &str) -> bool {
    let (Some(left), Some(right)) = (parse_redirect_uri(registered), parse_redirect_uri(presented))
    else {
        return false;
    };
    if left.scheme == "https" || right.scheme == "https" {
        return left.canonical_no_fragment == right.canonical_no_fragment;
    }
    left.host.eq_ignore_ascii_case(right.host) && left.path_and_query == right.path_and_query
}

pub(crate) fn same_resource(urls: &McpOAuthUrls, presented: Option<&str>) -> bool {
    let Some(raw) = presented else { return true };
    if raw.contains('#') {
        return false;
    }
    raw.trim_end_matches('/') == urls.resource
}
