//! Issue MCP authorization codes and bearer grants
//! Single-use approval state binds each grant to its original tool surface
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac as _};
use parking_lot::Mutex;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::McpError;
pub use crate::oauth_util::{
    compute_pkce_challenge, is_valid_code_challenge, is_valid_code_verifier, redirect_matches,
    timing_safe_eq, verify_pkce_s256,
};
use crate::oauth_util::{parse_redirect_uri, same_resource};

type HmacSha256 = Hmac<Sha256>;

pub const AUTHORIZATION_CODE_TTL_MS: u64 = 60_000;
const APPROVAL_TTL_MS: u64 = 10 * 60_000;
pub const CLIENT_SESSION_TTL_SECS: u64 = 30 * 24 * 60 * 60;
pub const MAX_CLIENT_NAME_LENGTH: usize = 100;
pub const MAX_REDIRECT_URIS: usize = 10;
pub const MAX_REDIRECT_URI_LENGTH: usize = 512;
pub const MAX_UNBOUNDED_CLIENT_ID_REDIRECT_URIS: usize = 5;
pub const MAX_CLIENT_ID_LENGTH: usize = 10_240;
pub const DEFAULT_CLIENT_NAME: &str = "MCP client";
pub const MCP_PEER_LINK_SOFTWARE_ID: &str = "coop-code-peer-link";
pub const MCP_OAUTH_SCOPES: &[&str] = &["orchestration:read", "orchestration:operate"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpOAuthUrls {
    pub issuer: String,
    pub resource: String,
}

impl McpOAuthUrls {
    pub fn from_origin(origin: impl Into<String>) -> Self {
        let issuer = origin.into().trim_end_matches('/').to_owned();
        let resource = format!("{issuer}/mcp");
        Self { issuer, resource }
    }

    pub fn resource_metadata_url(&self) -> String {
        format!("{}/.well-known/oauth-protected-resource/mcp", self.issuer)
    }

    pub fn protected_resource_metadata(&self) -> McpProtectedResourceMetadata {
        McpProtectedResourceMetadata {
            resource: self.resource.clone(),
            authorization_servers: vec![self.issuer.clone()],
            scopes_supported: MCP_OAUTH_SCOPES.iter().map(|s| (*s).to_owned()).collect(),
            bearer_methods_supported: vec![String::from("header")],
            resource_name: String::from("Co-op Code"),
        }
    }

    pub fn authorization_server_metadata(&self) -> McpAuthorizationServerMetadata {
        McpAuthorizationServerMetadata {
            issuer: self.issuer.clone(),
            authorization_endpoint: format!("{}/oauth/mcp/authorize", self.issuer),
            token_endpoint: format!("{}/oauth/mcp/token", self.issuer),
            registration_endpoint: format!("{}/oauth/mcp/register", self.issuer),
            response_types_supported: vec![String::from("code")],
            grant_types_supported: vec![String::from("authorization_code")],
            code_challenge_methods_supported: vec![String::from("S256")],
            token_endpoint_auth_methods_supported: vec![String::from("none")],
            scopes_supported: MCP_OAUTH_SCOPES.iter().map(|s| (*s).to_owned()).collect(),
            authorization_response_iss_parameter_supported: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProtectedResourceMetadata {
    pub resource: String,
    pub authorization_servers: Vec<String>,
    pub scopes_supported: Vec<String>,
    pub bearer_methods_supported: Vec<String>,
    pub resource_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuthorizationServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: String,
    pub response_types_supported: Vec<String>,
    pub grant_types_supported: Vec<String>,
    pub code_challenge_methods_supported: Vec<String>,
    pub token_endpoint_auth_methods_supported: Vec<String>,
    pub scopes_supported: Vec<String>,
    pub authorization_response_iss_parameter_supported: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpClientRegistration {
    pub client_name: Option<String>,
    pub redirect_uris: Vec<String>,
    pub software_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpOAuthClient {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: String,
    pub peer_link: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ClientIdPayload {
    v: u8,
    n: String,
    r: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    p: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationRequest {
    pub client: McpOAuthClient,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub state: Option<String>,
    pub resource: String,
    pub issuer: String,
}

#[derive(Debug, Clone)]
pub struct AuthorizeParams<'a> {
    pub client_id: &'a str,
    pub redirect_uri: &'a str,
    pub response_type: &'a str,
    pub code_challenge: &'a str,
    pub code_challenge_method: &'a str,
    pub resource: Option<&'a str>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTokenRequest {
    pub grant_type: String,
    pub code: Option<String>,
    pub redirect_uri: Option<String>,
    pub client_id: Option<String>,
    pub code_verifier: Option<String>,
    pub resource: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpAccess {
    ReadOnly,
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl McpAccess {
    pub fn scopes(self) -> &'static [&'static str] {
        match self {
            Self::ReadOnly => &["orchestration:read"],
            Self::FullAccess => &[
                "orchestration:read", "orchestration:operate", "settings:write", "source-control:write",
            ],
            _ => MCP_OAUTH_SCOPES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpBearerClaims {
    pub v: u8,
    pub kind: String,
    pub sub: String,
    pub aud: String,
    pub scopes: Vec<String>,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtc: Option<McpAccess>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plk: Option<u8>,
    pub iat: u64,
    pub exp: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: u64,
    pub scope: String,
    pub claims: McpBearerClaims,
}

#[derive(Debug, Clone)]
struct PendingCode {
    external: bool,
    ceiling: Option<McpAccess>,
    client_id: String,
    client_name: String,
    peer_link: bool,
    redirect_uri: String,
    code_challenge: String,
    resource: String,
    scopes: Vec<String>,
    expires_at_ms: u64,
}

type WallClockFn = Arc<dyn Fn() -> u64 + Send + Sync>;

struct OAuthInner {
    signing_key: Vec<u8>,
    links_enabled: bool,
    clock: WallClockFn,
    codes: Mutex<HashMap<String, PendingCode>>,
    approvals: Mutex<HashMap<String, (String, u64)>>,
}

#[derive(Clone)]
pub struct McpOAuthEngine {
    inner: Arc<OAuthInner>,
}

impl McpOAuthEngine {
    pub fn new(signing_key: Vec<u8>, links_enabled: bool) -> Self {
        let clock: WallClockFn = Arc::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        });
        Self::with_clock(signing_key, links_enabled, clock)
    }

    pub fn with_clock(signing_key: Vec<u8>, links_enabled: bool, clock: WallClockFn) -> Self {
        Self {
            inner: Arc::new(OAuthInner {
                signing_key,
                links_enabled,
                clock,
                codes: Mutex::new(HashMap::new()),
                approvals: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn generate_random(links_enabled: bool) -> Self {
        let mut key = vec![0u8; 32];
        rand::thread_rng().fill_bytes(&mut key);
        Self::new(key, links_enabled)
    }

    pub fn register(&self, input: &McpClientRegistration) -> Result<McpOAuthClient, McpError> {
        let raw_name = input.client_name.as_deref().unwrap_or("").trim();
        let name: String = if raw_name.is_empty() {
            DEFAULT_CLIENT_NAME.to_owned()
        } else {
            raw_name.chars().take(MAX_CLIENT_NAME_LENGTH).collect()
        };
        if input.redirect_uris.is_empty() || input.redirect_uris.len() > MAX_REDIRECT_URIS {
            return Err(oauth_err(
                "invalid_redirect_uri",
                format!("Register between 1 and {MAX_REDIRECT_URIS} redirect URIs."),
            ));
        }
        if !input.redirect_uris.iter().all(|uri| parse_redirect_uri(uri).is_some()) {
            return Err(oauth_err(
                "invalid_redirect_uri",
                "Redirect URIs must be https, or http on localhost, 127.0.0.1 or [::1].",
            ));
        }
        let peer_link = input.software_id.as_deref() == Some(MCP_PEER_LINK_SOFTWARE_ID);
        if peer_link && !self.inner.links_enabled {
            return Err(oauth_err(
                "invalid_client_metadata",
                "Linked environments is off on that machine.",
            ));
        }
        let payload = ClientIdPayload {
            v: 1,
            n: name.clone(),
            r: input.redirect_uris.clone(),
            p: peer_link.then_some(1),
        };
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload)?);
        let sig = self.sign_domain("mcp-client-id", &encoded)?;
        let client_id = format!("{encoded}.{sig}");
        if input.redirect_uris.len() > MAX_UNBOUNDED_CLIENT_ID_REDIRECT_URIS
            && client_id.len() > MAX_CLIENT_ID_LENGTH
        {
            return Err(oauth_err(
                "invalid_redirect_uri",
                "Registered client metadata exceeds the maximum client_id length.",
            ));
        }
        Ok(McpOAuthClient {
            client_id,
            client_name: name,
            redirect_uris: input.redirect_uris.clone(),
            token_endpoint_auth_method: String::from("none"),
            peer_link,
        })
    }

    pub fn parse_client_id(&self, client_id: &str) -> Option<McpOAuthClient> {
        let mut parts = client_id.split('.');
        let body = parts.next()?;
        let sig = parts.next()?;
        if parts.next().is_some() || body.is_empty() || sig.is_empty() {
            return None;
        }
        if !self.verify_domain("mcp-client-id", body, sig) {
            return None;
        }
        let decoded = URL_SAFE_NO_PAD.decode(body).ok()?;
        let payload: ClientIdPayload = serde_json::from_slice(&decoded).ok()?;
        if payload.v != 1 {
            return None;
        }
        Some(McpOAuthClient {
            client_id: client_id.to_owned(),
            client_name: payload.n,
            redirect_uris: payload.r,
            token_endpoint_auth_method: String::from("none"),
            peer_link: payload.p == Some(1),
        })
    }

    pub fn validate_authorization(
        &self,
        urls: &McpOAuthUrls,
        params: AuthorizeParams<'_>,
    ) -> Result<AuthorizationRequest, McpError> {
        let client = self
            .parse_client_id(params.client_id)
            .ok_or_else(|| oauth_err("invalid_client", "The client is unknown."))?;
        if !client.redirect_uris.iter().any(|reg| redirect_matches(reg, params.redirect_uri)) {
            return Err(oauth_err(
                "invalid_redirect_uri",
                "redirect_uri does not match a registered URI.",
            ));
        }
        if params.response_type != "code" {
            return Err(oauth_err("unsupported_response_type", "Only response_type=code is supported."));
        }
        if params.code_challenge_method != "S256" || !is_valid_code_challenge(params.code_challenge) {
            return Err(oauth_err(
                "invalid_request",
                "A valid 43-char base64url S256 code_challenge is required.",
            ));
        }
        if !same_resource(urls, params.resource) {
            return Err(oauth_err("invalid_target", "resource does not match this /mcp endpoint."));
        }
        Ok(AuthorizationRequest {
            client,
            redirect_uri: params.redirect_uri.to_owned(),
            code_challenge: params.code_challenge.to_owned(),
            state: params.state,
            resource: urls.resource.clone(),
            issuer: urls.issuer.clone(),
        })
    }

    fn approval_key(&self, holder: &str, auth: &AuthorizationRequest) -> Result<String, McpError> {
        self.sign_domain("mcp-csrf", &serde_json::to_string(&(holder, auth))?)
    }

    pub fn sign_csrf_token(&self, holder: &str, auth: &AuthorizationRequest) -> Result<String, McpError> {
        let key = self.approval_key(holder, auth)?;
        let now = (self.inner.clock)();
        let mut approvals = self.inner.approvals.lock();
        approvals.retain(|_, (_, expiry)| *expiry > now);
        if let Some((token, _)) = approvals.get(&key) {
            return Ok(token.clone());
        }
        if approvals.len() >= 4096 {
            return Err(oauth_err("temporarily_unavailable", "Too many pending approvals."));
        }
        let mut nonce = [0; 32];
        rand::thread_rng().fill_bytes(&mut nonce);
        let token = self.sign_domain("mcp-approval", &format!("{key}.{}", URL_SAFE_NO_PAD.encode(nonce)))?;
        approvals.insert(key, (token.clone(), now.saturating_add(APPROVAL_TTL_MS)));
        Ok(token)
    }

    pub fn verify_csrf_token(&self, holder: &str, auth: &AuthorizationRequest, token: &str) -> bool {
        self.check_approval(holder, auth, token, false)
    }

    pub fn consume_csrf_token(&self, holder: &str, auth: &AuthorizationRequest, token: &str) -> bool {
        self.check_approval(holder, auth, token, true)
    }

    fn check_approval(&self, holder: &str, auth: &AuthorizationRequest, token: &str, consume: bool) -> bool {
        let Ok(key) = self.approval_key(holder, auth) else { return false };
        let mut approvals = self.inner.approvals.lock();
        let valid = approvals.get(&key).is_some_and(|(expected, expiry)| {
            *expiry > (self.inner.clock)() && timing_safe_eq(expected.as_bytes(), token.as_bytes())
        });
        if valid && consume {
            approvals.remove(&key);
        }
        valid
    }

    pub fn cancel_approval(&self, holder: &str, auth: &AuthorizationRequest) {
        if let Ok(key) = self.approval_key(holder, auth) {
            self.inner.approvals.lock().remove(&key);
        }
    }

    pub fn approve_access(&self, auth: &AuthorizationRequest, access: McpAccess) -> String {
        let scopes = access.scopes().iter().map(|s| (*s).to_owned()).collect();
        self.mint_code(auth, scopes, (access != McpAccess::ReadOnly).then_some(access), false)
    }

    pub fn approve_external_access(&self, auth: &AuthorizationRequest, access: McpAccess) -> String {
        let scopes = access.scopes().iter().filter(|s| MCP_OAUTH_SCOPES.contains(s))
            .map(|s| (*s).to_owned()).collect();
        self.mint_code(auth, scopes, Some(access), true)
    }

    pub fn mint_authorization_code(&self, auth: &AuthorizationRequest, scopes: Vec<String>) -> String {
        self.mint_code(auth, scopes, None, false)
    }

    fn mint_code(&self, auth: &AuthorizationRequest, scopes: Vec<String>, ceiling: Option<McpAccess>, external: bool) -> String {
        let mut raw = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut raw);
        let code = URL_SAFE_NO_PAD.encode(raw);
        let now = (self.inner.clock)();
        let mut codes = self.inner.codes.lock();
        codes.retain(|_, pending| pending.expires_at_ms > now);
        codes.insert(
            code.clone(),
            PendingCode {
                external,
                ceiling,
                client_id: auth.client.client_id.clone(),
                client_name: auth.client.client_name.clone(),
                peer_link: auth.client.peer_link,
                redirect_uri: auth.redirect_uri.clone(),
                code_challenge: auth.code_challenge.clone(),
                resource: auth.resource.clone(),
                scopes,
                expires_at_ms: now.saturating_add(AUTHORIZATION_CODE_TTL_MS),
            },
        );
        code
    }

    pub fn exchange_code(&self, urls: &McpOAuthUrls, req: &McpTokenRequest) -> Result<McpTokenResponse, McpError> {
        if req.grant_type != "authorization_code" {
            return Err(oauth_err("unsupported_grant_type", "Only authorization_code is supported."));
        }
        let code = req.code.as_deref().filter(|s| !s.is_empty());
        let redirect_uri = req.redirect_uri.as_deref().filter(|s| !s.is_empty());
        let client_id = req.client_id.as_deref().filter(|s| !s.is_empty());
        let verifier = req.code_verifier.as_deref().filter(|s| !s.is_empty());
        let (Some(code), Some(redirect_uri), Some(client_id), Some(verifier)) =
            (code, redirect_uri, client_id, verifier)
        else {
            return Err(oauth_err(
                "invalid_request",
                "code, redirect_uri, client_id and code_verifier are required.",
            ));
        };
        if self.parse_client_id(client_id).is_none() {
            return Err(oauth_err("invalid_client", "The client is unknown."));
        }
        // RFC 6749 §4.1.2: presented code is single-use and spent even when checks fail.
        let pending = self.inner.codes.lock().remove(code);
        let now_ms = (self.inner.clock)();
        let Some(pending) = pending else {
            return Err(oauth_err("invalid_grant", "The authorization code is invalid or expired."));
        };
        if pending.expires_at_ms <= now_ms
            || pending.client_id != client_id
            || pending.redirect_uri != redirect_uri
            || pending.resource != urls.resource
            || !same_resource(urls, req.resource.as_deref())
            || !verify_pkce_s256(verifier, &pending.code_challenge)
        {
            return Err(oauth_err("invalid_grant", "The authorization code is invalid or expired."));
        }
        self.mint_bearer_token(pending, now_ms)
    }

    pub fn verify_bearer_token(&self, token: &str, expected_resource: &str) -> Option<McpBearerClaims> {
        let mut parts = token.split('.');
        let body = parts.next()?;
        let sig = parts.next()?;
        if parts.next().is_some() || body.is_empty() || sig.is_empty() {
            return None;
        }
        if !self.verify_domain("mcp-bearer", body, sig) {
            return None;
        }
        let decoded = URL_SAFE_NO_PAD.decode(body).ok()?;
        let claims: McpBearerClaims = serde_json::from_slice(&decoded).ok()?;
        let now_secs = (self.inner.clock)() / 1_000;
        if claims.kind != "mcp-client" || claims.aud != expected_resource || claims.exp <= now_secs {
            return None;
        }
        Some(claims)
    }

    pub fn revoke_external_codes(&self) {
        self.inner.codes.lock().retain(|_, pending| !pending.external);
    }

    pub fn pending_code_count(&self) -> usize {
        self.inner.codes.lock().len()
    }

    fn mint_bearer_token(
        &self,
        pending: PendingCode,
        now_ms: u64,
    ) -> Result<McpTokenResponse, McpError> {
        let iat = now_ms / 1_000;
        let exp = iat.saturating_add(CLIENT_SESSION_TTL_SECS);
        let scope = pending.scopes.join(" ");
        let claims = McpBearerClaims {
            v: 1,
            kind: String::from("mcp-client"),
            sub: pending.client_name,
            aud: pending.resource,
            scopes: pending.scopes,
            method: if pending.external { "external-mcp" }
                else if pending.peer_link { "peer-link" } else { "mcp-oauth" }.into(),
            rtc: pending.ceiling,
            plk: pending.peer_link.then_some(1),
            iat,
            exp,
        };
        // A second approval in the same second must never reissue a revoked bearer.
        let mut payload = serde_json::to_value(&claims)?;
        if pending.external {
            let mut nonce = [0u8; 16];
            rand::thread_rng().fill_bytes(&mut nonce);
            payload["jti"] = URL_SAFE_NO_PAD.encode(nonce).into();
        }
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload)?);
        let sig = self.sign_domain("mcp-bearer", &body)?;
        Ok(McpTokenResponse {
            access_token: format!("{body}.{sig}"),
            token_type: String::from("Bearer"),
            expires_in: CLIENT_SESSION_TTL_SECS,
            scope,
            claims,
        })
    }

    fn sign_domain(&self, domain: &str, payload: &str) -> Result<String, McpError> {
        let mut mac = HmacSha256::new_from_slice(&self.inner.signing_key)
            .map_err(|_| oauth_err("server_error", "Invalid HMAC signing key."))?;
        mac.update(domain.as_bytes());
        mac.update(b".");
        mac.update(payload.as_bytes());
        Ok(URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
    }

    fn verify_domain(&self, domain: &str, payload: &str, signature: &str) -> bool {
        let Ok(expected) = self.sign_domain(domain, payload) else {
            return false;
        };
        timing_safe_eq(expected.as_bytes(), signature.as_bytes())
    }
}

fn oauth_err(error: &str, description: impl Into<String>) -> McpError {
    McpError::OAuth {
        error: error.to_owned(),
        description: description.into(),
    }
}

#[cfg(test)]
#[path = "oauth_approval_tests.rs"]
mod approval_tests;
