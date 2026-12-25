//! @layer L3
//! @purpose PeerLinks transport origin validation, Coop-Peer-Hop anti-chaining, Coop-Mode-Limit clamping, and manual-redirect HTTP client
//! @invariants Plain HTTP allowed only on loopback or tailnet (*.ts.net / fd7a:115c:a1e0::/48); zero HTTP redirects; strict mode ceiling clamp
//! @public-surface COOP_PEER_HOP_HEADER, PEER_LINK_REDIRECT_URI, ModeLimitCeiling, PeerHttpResponse, PeerHttpTransport, ReqwestPeerHttpTransport, validate_peer_origin, assert_not_chained, clamp_mode_limit, namespace_client_request_id, extract_query_param

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use coop_mcp::{COOP_LINK_EXPIRES_AT_HEADER, COOP_MODE_LIMIT_HEADER};
use coop_primitives::{InteractionMode, RuntimeMode};
use sha2::{Digest as _, Sha256};

use crate::RuntimeError;

pub const COOP_PEER_HOP_HEADER: &str = "coop-peer-hop";
pub const PEER_LINK_REDIRECT_URI: &str = "http://127.0.0.1/coop-peer-link";
pub const PEER_LINK_DEFAULT_TTL_SECS: u64 = 30 * 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeLimitCeiling {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
}

impl ModeLimitCeiling {
    pub fn to_header_value(self) -> String {
        format!("{}/{}", self.runtime_mode.as_str(), self.interaction_mode.as_str())
    }

    pub fn parse_header_value(raw: &str) -> Option<Self> {
        let (r, i) = raw.trim().split_once('/')?;
        let runtime_mode = match r {
            "approval-required" => RuntimeMode::ApprovalRequired,
            "auto-accept-edits" => RuntimeMode::AutoAcceptEdits,
            "auto" => RuntimeMode::Auto,
            "full-access" => RuntimeMode::FullAccess,
            _ => return None,
        };
        let interaction_mode = match i {
            "plan" => InteractionMode::Plan,
            "default" => InteractionMode::Default,
            _ => return None,
        };
        Some(Self {
            runtime_mode,
            interaction_mode,
        })
    }

    /// Clamps `self` so it never exceeds `ceiling` in either runtime or interaction privilege.
    pub fn clamp(self, ceiling: Self) -> Self {
        Self {
            runtime_mode: self.runtime_mode.clamp_ceiling(ceiling.runtime_mode),
            interaction_mode: self.interaction_mode.min(ceiling.interaction_mode),
        }
    }
}

/// Computes effective outbound `Coop-Mode-Limit` by clamping requested mode against link & caller ceilings.
pub fn clamp_mode_limit(
    requested: ModeLimitCeiling,
    link_ceiling: ModeLimitCeiling,
    caller_ceiling: Option<ModeLimitCeiling>,
) -> ModeLimitCeiling {
    let clamped = requested.clamp(link_ceiling);
    match caller_ceiling {
        Some(caller) => clamped.clamp(caller),
        None => clamped,
    }
}

/// Anti-chaining fence (`Coop-Peer-Hop`): forbids any inbound peer-linked agent or non-zero hop
/// from invoking outbound peer links (prevents transitive A -> B -> C privilege escalation).
pub fn assert_not_chained(inbound_hop: u8, inbound_peer_linked: bool) -> Result<(), RuntimeError> {
    if inbound_hop > 0 || inbound_peer_linked {
        return Err(RuntimeError::PeerLinkChainingDenied { inbound_hop });
    }
    Ok(())
}

/// Parses `Coop-Peer-Hop` header value (absent -> 0; unparseable -> conservative 1).
pub fn parse_peer_hop_header(headers: &BTreeMap<String, String>) -> u8 {
    let Some(raw) = find_header_ci(headers, COOP_PEER_HOP_HEADER) else {
        return 0;
    };
    raw.trim().parse::<u8>().unwrap_or(1)
}

/// Namespaces `clientRequestId` as `fwd:<sha256(namespace + "\n" + client_request_id)>`.
pub fn namespace_client_request_id(namespace: &str, client_request_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(namespace.as_bytes());
    hasher.update(b"\n");
    hasher.update(client_request_id.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(4 + digest.len() * 2);
    hex.push_str("fwd:");
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Validates peer origin: `https:` always allowed; `http:` allowed ONLY on loopback or tailnet
/// (`*.ts.net` or `fd7a:115c:a1e0::/48`). Returns normalized origin without trailing slash.
pub fn validate_peer_origin(raw: &str) -> Result<String, RuntimeError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = trimmed.split_once("://").ok_or_else(|| RuntimeError::PeerLink {
        reason: format!("invalid peer origin `{raw}`"),
    })?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(RuntimeError::PeerLink {
            reason: format!("peer origin must not contain credentials: `{raw}`"),
        });
    }
    let host = extract_host(authority).to_ascii_lowercase();
    if host.is_empty() {
        return Err(RuntimeError::PeerLink {
            reason: format!("invalid peer origin `{raw}`"),
        });
    }
    let scheme_lower = scheme.to_ascii_lowercase();
    let origin = format!("{scheme_lower}://{authority}");
    match scheme_lower.as_str() {
        "https" => Ok(origin),
        "http" if is_loopback_host(&host) || is_tailnet_host(&host) => Ok(origin),
        "http" => Err(RuntimeError::PeerLink {
            reason: format!("plain http peer origin rejected for non-loopback/tailnet host `{host}`"),
        }),
        other => Err(RuntimeError::PeerLink {
            reason: format!("unsupported peer origin scheme `{other}`"),
        }),
    }
}

fn extract_host(authority: &str) -> &str {
    if let Some(bracketed) = authority.strip_prefix('[')
        && let Some((host, _)) = bracketed.split_once(']')
    {
        return host;
    }
    authority.split(':').next().unwrap_or(authority)
}

fn is_loopback_host(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn is_tailnet_host(host: &str) -> bool {
    if host.ends_with(".ts.net") {
        return true;
    }
    if let Ok(std::net::IpAddr::V6(addr)) = host.parse::<std::net::IpAddr>() {
        let segs = addr.segments();
        return segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0;
    }
    false
}

pub fn find_header_ci<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    headers
        .iter()
        .find(|(k, _)| k.to_ascii_lowercase() == lower)
        .map(|(_, v)| v.as_str())
}

pub fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_owned());
        }
    }
    None
}

/// Builds standard outbound peer MCP headers carrying Bearer auth, anti-chaining `Coop-Peer-Hop: 1`,
/// and clamped `Coop-Mode-Limit`.
pub fn build_outbound_peer_headers(
    bearer_token: &str,
    clamped_mode: ModeLimitCeiling,
    sender_thread: Option<&str>,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert(String::from("authorization"), format!("Bearer {bearer_token}"));
    headers.insert(String::from(COOP_PEER_HOP_HEADER), String::from("1"));
    headers.insert(
        String::from(COOP_MODE_LIMIT_HEADER),
        clamped_mode.to_header_value(),
    );
    if let Some(sender) = sender_thread {
        headers.insert(String::from("coop-sender-thread"), sender.to_owned());
    }
    headers
}

pub fn extract_rolling_expires_at(headers: &BTreeMap<String, String>) -> Option<i64> {
    find_header_ci(headers, COOP_LINK_EXPIRES_AT_HEADER)?
        .trim()
        .parse::<i64>()
        .ok()
}

#[derive(Debug, Clone)]
pub struct PeerHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub type BoxHttpFuture<'a> =
    Pin<Box<dyn Future<Output = Result<PeerHttpResponse, RuntimeError>> + Send + 'a>>;

pub trait PeerHttpTransport: Send + Sync {
    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        timeout: Duration,
    ) -> BoxHttpFuture<'a>;

    fn post_json<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        body: &'a [u8],
        timeout: Duration,
    ) -> BoxHttpFuture<'a>;
}

/// Production HTTP transport using `reqwest::Client` with `redirect::Policy::none()`.
pub struct ReqwestPeerHttpTransport {
    client: reqwest::Client,
}

impl ReqwestPeerHttpTransport {
    pub fn new() -> Result<Self, RuntimeError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| RuntimeError::PeerLink {
                reason: format!("build reqwest client: {e}"),
            })?;
        Ok(Self { client })
    }

    async fn send_request(
        &self,
        builder: reqwest::RequestBuilder,
        headers: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<PeerHttpResponse, RuntimeError> {
        let mut req = builder.timeout(timeout);
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req.send().await.map_err(|e| RuntimeError::PeerLink {
            reason: format!("peer HTTP request failed: {e}"),
        })?;
        let status = resp.status().as_u16();
        let mut resp_headers = BTreeMap::new();
        for (k, v) in resp.headers() {
            if let Ok(val) = v.to_str() {
                resp_headers.insert(k.as_str().to_ascii_lowercase(), val.to_owned());
            }
        }
        let body = resp.bytes().await.map_err(|e| RuntimeError::PeerLink {
            reason: format!("read peer HTTP body: {e}"),
        })?;
        Ok(PeerHttpResponse {
            status,
            headers: resp_headers,
            body: body.to_vec(),
        })
    }
}

impl PeerHttpTransport for ReqwestPeerHttpTransport {
    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        timeout: Duration,
    ) -> BoxHttpFuture<'a> {
        Box::pin(async move {
            self.send_request(self.client.get(url), headers, timeout)
                .await
        })
    }

    fn post_json<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        body: &'a [u8],
        timeout: Duration,
    ) -> BoxHttpFuture<'a> {
        Box::pin(async move {
            let builder = self
                .client
                .post(url)
                .header("content-type", "application/json")
                .body(body.to_vec());
            self.send_request(builder, headers, timeout).await
        })
    }
}
