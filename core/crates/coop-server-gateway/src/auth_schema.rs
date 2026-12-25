//! @layer L3
//! @purpose Contract-aligned auth schemas, explicit scope expansion, RFC3339 timestamps, form parsing, and readiness HMAC proofs
//! @invariants Never emits wildcard `"*"` scopes on the wire; constant-time HMAC checks; zero unwrap/expect
//! @public-surface DESKTOP_READINESS_PATH, DESKTOP_READINESS_HMAC_PREFIX, DESKTOP_BOOTSTRAP_SESSION_ID, AUTH_STANDARD_CLIENT_SCOPES, AUTH_ADMIN_CLIENT_SCOPES, expand_contract_scopes, normalize_session_method, format_unix_secs_rfc3339, compute_desktop_readiness_proof, verify_rolling_bootstrap_token, parse_form_urlencoded, build_environment_descriptor, build_auth_descriptor

use std::collections::BTreeMap;
use std::fmt::Write as _;

use hmac::{Hmac, Mac as _};
use serde_json::{Value, json};
use sha2::Sha256;

use crate::http_auth_handlers::GatewayState;
use crate::origin_guard::{ServerMode, is_loopback_hostname};

type HmacSha256 = Hmac<Sha256>;

pub const DESKTOP_READINESS_PATH: &str = "/.well-known/coop-code/desktop-readiness";
pub const DESKTOP_READINESS_ALIAS_PATH: &str = "/api/desktop/readiness";
pub const DESKTOP_READINESS_LEGACY_PATH: &str = "/.well-known/coop/desktop-readiness";
pub const DESKTOP_READINESS_HMAC_PREFIX: &str = "coop-desktop-readiness:v1:";
pub const DESKTOP_READINESS_CHALLENGE_MAX_LEN: usize = 128;
pub const DESKTOP_BOOTSTRAP_SESSION_ID: &str = "sess_desktop_bootstrap";
pub const BOOTSTRAP_TOKEN_WINDOW_SECS: i64 = 30;

pub const AUTH_TOKEN_EXCHANGE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
pub const AUTH_ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
pub const AUTH_ENV_BOOTSTRAP_TOKEN_TYPE: &str =
    "urn:coop:params:oauth:token-type:environment-bootstrap";

pub const AUTH_STANDARD_CLIENT_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "source-control:write",
    "filesystem:read",
    "filesystem:write",
    "relay:read",
    "access:read",
    "access:write",
    "relay:write",
];

pub const AUTH_ADMIN_CLIENT_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "source-control:write",
    "filesystem:read",
    "filesystem:write",
    "relay:read",
    "access:read",
    "access:write",
    "relay:write",
    "relay:configure",
];

const KNOWN_ENVIRONMENT_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "filesystem:read",
    "filesystem:write",
    "review:write",
    "source-control:write",
    "access:read",
    "access:write",
    "relay:read",
    "relay:write",
    "relay:configure",
];

pub fn admin_client_scopes() -> Vec<String> {
    AUTH_ADMIN_CLIENT_SCOPES
        .iter()
        .map(|scope| (*scope).to_owned())
        .collect()
}

pub fn expand_contract_scopes(raw_scopes: &[String]) -> Vec<String> {
    if raw_scopes.iter().any(|s| s == "*" || s == "admin") {
        return admin_client_scopes();
    }
    let mut out = Vec::with_capacity(raw_scopes.len());
    for scope in raw_scopes {
        if KNOWN_ENVIRONMENT_SCOPES.contains(&scope.as_str()) && !out.contains(scope) {
            out.push(scope.clone());
        }
    }
    out
}

pub fn normalize_session_method(method: &str) -> &'static str {
    match method {
        "dpop-access-token" => "dpop-access-token",
        "bearer-access-token" | "desktop-bootstrap" => "bearer-access-token",
        _ => "browser-session-cookie",
    }
}

pub fn format_unix_secs_rfc3339(unix_secs: i64) -> String {
    let secs = unix_secs.max(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let hour = tod / 3_600;
    let minute = (tod % 3_600) / 60;
    let second = tod % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = u64::try_from(z.rem_euclid(146_097)).unwrap_or(0);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

pub fn compute_desktop_readiness_proof(secret: &str, challenge: &str) -> Option<String> {
    if secret.is_empty() {
        return None;
    }
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    let message = format!("{DESKTOP_READINESS_HMAC_PREFIX}{challenge}");
    mac.update(message.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in mac.finalize().into_bytes() {
        let _ = write!(&mut out, "{byte:02x}");
    }
    Some(out)
}

fn decode_hex_bytes(input: &str) -> Option<Vec<u8>> {
    if input.is_empty() || !input.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    for &[hi_byte, lo_byte] in input.as_bytes().as_chunks::<2>().0 {
        let hi = hex_nibble(hi_byte)?;
        let lo = hex_nibble(lo_byte)?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn verify_rolling_bootstrap_token(secret: &str, candidate: &str, now_secs: i64) -> bool {
    if secret.is_empty() || candidate.is_empty() {
        return false;
    }
    let Some(provided_mac) = decode_hex_bytes(candidate) else {
        return false;
    };
    let center = now_secs.max(0) / BOOTSTRAP_TOKEN_WINDOW_SECS;
    let keys: [Option<Vec<u8>>; 2] = [decode_hex_bytes(secret), Some(secret.as_bytes().to_vec())];
    for key in keys.into_iter().flatten() {
        for window in [center.saturating_sub(1), center, center.saturating_add(1)] {
            if let Ok(mut mac) = HmacSha256::new_from_slice(&key) {
                let msg = format!("coop-desktop-bootstrap:{window}");
                mac.update(msg.as_bytes());
                if mac.verify_slice(&provided_mac).is_ok() {
                    return true;
                }
            }
        }
    }
    false
}

fn percent_decode_form(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_form_urlencoded(body: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(body);
    let mut map = BTreeMap::new();
    for pair in text.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode_form(k), percent_decode_form(v));
    }
    map
}

pub fn auth_policy_for_state(state: &GatewayState) -> &'static str {
    let guard = state.origin_guard.read();
    match guard.server_mode {
        ServerMode::Desktop => "desktop-managed-local",
        ServerMode::Web => {
            if is_loopback_hostname(&guard.bind_host) {
                "loopback-browser"
            } else {
                "remote-reachable"
            }
        }
    }
}

pub fn build_auth_descriptor(state: &GatewayState) -> Value {
    let mode = state.origin_guard.read().server_mode;
    let policy = auth_policy_for_state(state);
    let bootstrap_methods: &[&str] = match mode {
        ServerMode::Desktop => &["desktop-bootstrap", "one-time-token"],
        ServerMode::Web => &["one-time-token"],
    };
    json!({
        "policy": policy,
        "bootstrapMethods": bootstrap_methods,
        "sessionMethods": [
            "browser-session-cookie",
            "bearer-access-token",
            "dpop-access-token",
        ],
        "sessionCookieName": state.auth.cookie_name(),
        "serverUpdateScope": "environment:maintain",
    })
}

fn platform_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

fn platform_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "other"
    }
}

fn environment_label() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("Local"))
}

pub fn build_environment_descriptor(state: &GatewayState) -> Value {
    json!({
        "environmentId": state.environment_id,
        "label": environment_label(),
        "platform": {
            "os": platform_os(),
            "arch": platform_arch(),
            "machine": crate::ws_rpc_settings::platform_machine_kind(state.origin_guard.read().server_mode),
        },
        "serverVersion": env!("CARGO_PKG_VERSION"),
        "orchestrationProtocolVersion": crate::ws_rpc::ORCHESTRATION_PROTOCOL_VERSION,
        "authMode": auth_policy_for_state(state),
        "capabilities": crate::ws_rpc_settings::environment_capabilities(),
    })
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct OAuthTokenBody {
    #[serde(default, alias = "grantType")]
    pub grant_type: Option<String>,
    #[serde(default, alias = "subjectTokenType")]
    pub subject_token_type: Option<String>,
    #[serde(default, alias = "subjectToken")]
    pub subject_token: Option<String>,
    #[serde(default, alias = "requestedTokenType")]
    pub requested_token_type: Option<String>,
    #[serde(default)]
    pub credential: Option<String>,
    #[serde(
        default,
        alias = "desktopBootstrapToken",
        alias = "desktop_bootstrap"
    )]
    pub desktop_bootstrap_token: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

pub fn parse_oauth_token_body(
    content_type: Option<&str>,
    body: &[u8],
) -> Result<OAuthTokenBody, crate::GatewayError> {
    let is_form = content_type.is_some_and(|ct| {
        ct.to_ascii_lowercase()
            .starts_with("application/x-www-form-urlencoded")
    });
    if is_form {
        return Ok(oauth_body_from_form(parse_form_urlencoded(body)));
    }
    if let Ok(parsed) = serde_json::from_slice::<OAuthTokenBody>(body) {
        return Ok(parsed);
    }
    let text = String::from_utf8_lossy(body);
    if text.contains('=') && !text.trim_start().starts_with('{') {
        return Ok(oauth_body_from_form(parse_form_urlencoded(body)));
    }
    Err(crate::GatewayError::BadRequest {
        reason: String::from("invalid /oauth/token body: expected form-urlencoded or JSON"),
    })
}

fn oauth_body_from_form(mut form: BTreeMap<String, String>) -> OAuthTokenBody {
    let take = |map: &mut BTreeMap<String, String>, keys: &[&str]| -> Option<String> {
        for key in keys {
            if let Some(val) = map.remove(*key)
                && !val.trim().is_empty()
            {
                return Some(val);
            }
        }
        None
    };
    OAuthTokenBody {
        grant_type: take(&mut form, &["grant_type", "grantType"]),
        subject_token_type: take(&mut form, &["subject_token_type", "subjectTokenType"]),
        subject_token: take(&mut form, &["subject_token", "subjectToken"]),
        requested_token_type: take(&mut form, &["requested_token_type", "requestedTokenType"]),
        credential: take(&mut form, &["credential"]),
        desktop_bootstrap_token: take(
            &mut form,
            &[
                "desktop_bootstrap_token",
                "desktopBootstrapToken",
                "desktop_bootstrap",
            ],
        ),
        scope: take(&mut form, &["scope"]),
    }
}
