//! @layer L3
//! @purpose Shared auth primitives: HMAC-SHA256 signer, session/WS ticket claims, cookie builders, and 30/60s LRU rate limiter
//! @invariants Constant-time HMAC verification and LRU-bounded (4096) sliding-window rate limiter
//! @public-surface HmacPayloadSigner, SessionClaims, WebSocketTicketUse, WebSocketTicketClaims, AuthenticatedSession, SessionInvalidationEvent, AuthRateLimiter, unix_now_secs, random_b64url, random_hex, constant_time_eq, scoped_cookie_name, build_session_cookie, extract_cookie

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac as _};
use rand::RngCore as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::GatewayError;

type HmacSha256 = Hmac<Sha256>;

pub const DEFAULT_SESSION_TTL_SECS: i64 = 30 * 86_400;
pub const DPOP_RENEWABLE_ACCESS_TTL_SECS: i64 = 3_600;
pub const WS_TICKET_TTL_SECS: i64 = 300;
pub const AUTH_RATE_LIMIT_MAX_ATTEMPTS: usize = 30;
pub const AUTH_RATE_LIMIT_WINDOW_SECS: i64 = 60;
pub const AUTH_RATE_LIMIT_MAX_BUCKETS: usize = 4_096;
pub const MAX_PROOF_KEY_TRACKING: usize = 4_096;
pub const LEGACY_SESSION_COOKIE_NAME: &str = "coop_session";

pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub fn random_b64url(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn random_hex(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(len * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Clone)]
pub struct HmacPayloadSigner {
    key: Arc<[u8]>,
}

impl HmacPayloadSigner {
    pub fn new(key: impl Into<Vec<u8>>) -> Result<Self, GatewayError> {
        let key_vec = key.into();
        if key_vec.is_empty() {
            return Err(GatewayError::Internal {
                reason: String::from("signing key must not be empty"),
            });
        }
        Ok(Self {
            key: Arc::from(key_vec),
        })
    }

    pub fn sign<T: Serialize>(&self, payload: &T) -> Result<String, GatewayError> {
        let json = serde_json::to_vec(payload).map_err(|e| GatewayError::Internal {
            reason: format!("serialize signed payload: {e}"),
        })?;
        let payload_b64 = URL_SAFE_NO_PAD.encode(json);
        let mut mac = HmacSha256::new_from_slice(&self.key).map_err(|e| GatewayError::Internal {
            reason: format!("hmac key init: {e}"),
        })?;
        mac.update(payload_b64.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        Ok(format!("{payload_b64}.{sig_b64}"))
    }

    pub fn verify_and_decode<T: DeserializeOwned>(&self, token: &str) -> Result<T, GatewayError> {
        let Some((payload_b64, sig_b64)) = token.split_once('.') else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("malformed signed token"),
            });
        };
        if sig_b64.contains('.') {
            return Err(GatewayError::Unauthorized {
                reason: String::from("malformed signed token segments"),
            });
        }
        let sig = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| GatewayError::Unauthorized {
                reason: String::from("invalid token signature encoding"),
            })?;
        let mut mac = HmacSha256::new_from_slice(&self.key).map_err(|e| GatewayError::Internal {
            reason: format!("hmac key init: {e}"),
        })?;
        mac.update(payload_b64.as_bytes());
        mac.verify_slice(&sig)
            .map_err(|_| GatewayError::Unauthorized {
                reason: String::from("invalid token signature"),
            })?;
        let raw = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| GatewayError::Unauthorized {
                reason: String::from("invalid token payload encoding"),
            })?;
        serde_json::from_slice(&raw).map_err(|e| GatewayError::Unauthorized {
            reason: format!("invalid token claims: {e}"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionClaims {
    pub v: u8,
    pub kind: String,
    pub sid: String,
    pub sub: String,
    pub scopes: Vec<String>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jkt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtc: Option<coop_primitives::RuntimeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plk: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rnw: Option<u8>,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSocketTicketUse {
    Rpc,
    Media,
}

impl WebSocketTicketUse {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rpc => "rpc",
            Self::Media => "media",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "rpc" => Some(Self::Rpc),
            "media" => Some(Self::Media),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSocketTicketClaims {
    pub v: u8,
    pub kind: String,
    pub sid: String,
    pub aud: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jkt: Option<String>,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedSession {
    pub session_id: String,
    pub subject: String,
    pub scopes: Vec<String>,
    pub method: String,
    pub jkt: Option<String>,
    pub is_mobile_access: bool,
    pub is_mcp_client: bool,
    pub expires_at: i64,
    pub renewable: bool,
}

impl AuthenticatedSession {
    pub fn has_scope(&self, required: &str) -> bool {
        self.scopes
            .iter()
            .any(|s| s == "*" || s == "admin" || s == required)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionInvalidationEvent {
    SessionRevoked {
        session_id: String,
        jkt: Option<String>,
    },
    MobileDisabled,
}

/// Sliding-window IP rate limiter (`30` attempts / `60s`, LRU-bounded to `4096` buckets).
#[derive(Debug, Default)]
pub struct AuthRateLimiter {
    clock: u64,
    buckets: HashMap<String, (u64, VecDeque<i64>)>,
}

impl AuthRateLimiter {
    pub fn check_and_record(&mut self, key: &str, now_secs: i64) -> Result<(), GatewayError> {
        self.clock = self.clock.saturating_add(1);
        let cutoff = now_secs - AUTH_RATE_LIMIT_WINDOW_SECS;
        if !self.buckets.contains_key(key)
            && self.buckets.len() >= AUTH_RATE_LIMIT_MAX_BUCKETS
            && let Some(oldest_key) = self
                .buckets
                .iter()
                .min_by_key(|(_, (touched, _))| *touched)
                .map(|(k, _)| k.clone())
        {
            self.buckets.remove(&oldest_key);
        }
        let entry = self
            .buckets
            .entry(key.to_owned())
            .or_insert_with(|| (self.clock, VecDeque::new()));
        entry.0 = self.clock;
        while entry.1.front().is_some_and(|&ts| ts <= cutoff) {
            entry.1.pop_front();
        }
        if entry.1.len() >= AUTH_RATE_LIMIT_MAX_ATTEMPTS {
            return Err(GatewayError::RateLimited {
                reason: String::from("auth rate limit exceeded (30 requests per 60s)"),
            });
        }
        entry.1.push_back(now_secs);
        Ok(())
    }
}

pub fn scoped_cookie_name(port: u16, scope_seed: Option<&str>) -> String {
    match scope_seed {
        Some(seed) => {
            let digest = Sha256::digest(seed.as_bytes());
            let mut hex = String::with_capacity(12);
            for b in &digest[..6] {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            format!("coop_session_{port}_{hex}")
        }
        None => format!("coop_session_{port}"),
    }
}

pub fn build_session_cookie(name: &str, token: &str, max_age_secs: i64, is_https: bool) -> String {
    let secure = if is_https { "; Secure" } else { "" };
    format!(
        "{name}={token}; HttpOnly; Path=/; SameSite=Lax; Max-Age={}{secure}",
        max_age_secs.max(0)
    )
}

pub fn extract_cookie<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    for part in cookie_header.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == name
            && !v.trim().is_empty()
        {
            return Some(v.trim());
        }
    }
    None
}
