//! Isolate local and funnel pairing attempts across restarts.
//! Only active credential ID digests, failure counts and lock deadlines reach disk.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::ConnectInfo;
use axum::http::{Extensions, HeaderMap, header};
use coop_mcp::oauth::McpAccess;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::GatewayError;
use crate::auth::{AuthRateLimiter, AuthService, time::db_expiry, unix_now_secs};
#[path = "state_file.rs"]
mod state_file;
use state_file::{load, lock_state, save};

pub(super) const LIMITED: &str = "Too many pairing code attempts. Wait a minute and try again.";
pub(super) const INVALID: &str = "Invalid, expired or insufficient pairing code.";
pub(super) const MAX_FAILURES: usize = 10;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Source {
    Local(IpAddr),
    Funnel(IpAddr),
}

fn loopback_host(headers: &HeaderMap) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(raw) = hosts.next().and_then(|h| h.to_str().ok()) else {
        return false;
    };
    if hosts.next().is_some() || raw.trim() != raw {
        return false;
    }
    let Ok(host) = crate::origin_guard::parse_host_header(raw) else {
        return false;
    };
    if let Some((_, port)) = raw.rsplit_once(':')
        && !raw.ends_with(']')
        && !port.parse::<u16>().is_ok_and(|p| p != 0)
    {
        return false;
    }
    if raw.starts_with('[') {
        return matches!(host.parse(), Ok(ip @ IpAddr::V6(_)) if crate::is_loopback_ip(ip));
    }
    host == "localhost" || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

pub(super) fn source(headers: &HeaderMap, extensions: &Extensions) -> Source {
    let Some(peer) = extensions.get::<ConnectInfo<SocketAddr>>() else {
        return Source::Funnel(Ipv4Addr::UNSPECIFIED.into());
    };
    let ip = peer.0.ip().to_canonical();
    if !ip.is_loopback() {
        return Source::Funnel(ip);
    }
    let proxied = headers.keys().any(|header| {
        let name = header.as_str();
        matches!(name, "forwarded" | "x-real-ip")
            || name.starts_with("x-forwarded-")
            || name.starts_with("tailscale-")
    });
    if !proxied && loopback_host(headers) {
        return Source::Local(ip);
    }
    // Only the last hop appended by the loopback proxy is meaningful, even with repeated fields.
    let forwarded = headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|v| v.as_bytes().rsplit(|&b| b == b',').next())
        .and_then(|v| std::str::from_utf8(v).ok())
        .and_then(|v| v.trim_ascii().parse::<IpAddr>().ok());
    Source::Funnel(forwarded.unwrap_or(ip).to_canonical())
}

// The external guard accepts loopback authorities or HTTPS tailnet authorities only.
// A direct client cannot turn itself into a different source by adding proxy headers.
pub(super) fn public_oauth_source(headers: &HeaderMap, extensions: &Extensions) -> Source {
    if loopback_host(headers)
        && let Some(peer) = extensions.get::<ConnectInfo<SocketAddr>>()
        && peer.0.ip().to_canonical().is_loopback()
    {
        return Source::Local(peer.0.ip().to_canonical());
    }
    source(headers, extensions)
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Failures {
    credentials: BTreeSet<String>,
    count: usize,
    locked_until_secs: i64,
}

impl Failures {
    fn prune(&mut self, now: i64) -> io::Result<()> {
        if self.count > MAX_FAILURES
            || (self.count == MAX_FAILURES) != (self.locked_until_secs > 0)
            || self.locked_until_secs < 0
            || self.credentials.iter().any(|id| {
                id.len() != 64
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            })
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if self.count == 0 || (self.locked_until_secs != 0 && now >= self.locked_until_secs) {
            *self = Self::default();
        }
        Ok(())
    }

    fn reconcile(&mut self, active: &BTreeSet<String>) {
        if self.credentials != *active && self.credentials.is_disjoint(active) {
            *self = Self::default();
        } else {
            self.credentials.retain(|id| active.contains(id));
        }
    }

    fn reserve(&mut self, credentials: BTreeSet<String>, now: i64) -> Self {
        let count = self.count + 1;
        let locked_until_secs = if count == MAX_FAILURES {
            now.saturating_add(crate::AUTH_RATE_LIMIT_WINDOW_SECS)
        } else {
            0
        };
        std::mem::replace(
            self,
            Self {
                credentials,
                count,
                locked_until_secs,
            },
        )
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Buckets {
    local: Failures,
    funnel: Failures,
}

impl Buckets {
    fn is_empty(&self) -> bool {
        self.local.count == 0 && self.funnel.count == 0
    }

    fn reconcile(&mut self, active: &BTreeSet<String>) {
        self.local.reconcile(active);
        self.funnel.reconcile(active);
    }

    fn select(&mut self, local: bool) -> &mut Failures {
        if local {
            &mut self.local
        } else {
            &mut self.funnel
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PairingState {
    ordinary: Buckets,
    gemini: Buckets,
}

impl PairingState {
    fn reconcile(&mut self, active: &ActiveCredentials) {
        self.ordinary.reconcile(&active.ordinary);
        self.gemini.reconcile(&active.gemini);
    }

    fn select(&mut self, desktop: bool, local: bool) -> &mut Failures {
        if desktop {
            self.gemini.select(local)
        } else {
            self.ordinary.select(local)
        }
    }
}

#[derive(Default)]
struct DecisionLimits {
    local: AuthRateLimiter,
    funnel_ip: AuthRateLimiter,
    funnel_global: AuthRateLimiter,
}

#[derive(Default)]
pub(crate) struct PairingLimits {
    registration: Mutex<AuthRateLimiter>,
    approval: Mutex<AuthRateLimiter>,
    ordinary: Mutex<DecisionLimits>,
    external: Mutex<DecisionLimits>,
    buckets: Arc<Mutex<PairingState>>,
    path: Option<PathBuf>,
}

impl PairingLimits {
    /// Called under external_grants after the desktop commits a replacement PIN.
    /// Durable failure counts are reconciled against live credential IDs separately.
    pub(crate) fn begin_external_pair(&self) {
        *self.external.lock() = DecisionLimits::default();
    }

    pub(super) fn admit_public_oauth(&self, endpoint: &str, source: Source, now: i64) -> bool {
        let limiter = match endpoint {
            "/oauth/mcp/register" => &self.registration,
            "/oauth/mcp/approval" => &self.approval,
            _ => return false,
        };
        let key = match source {
            Source::Local(ip) => format!("local:{ip}"),
            Source::Funnel(ip) => format!("funnel:{ip}"),
        };
        limiter.lock().check_and_record(&key, now).is_ok()
    }

    pub(crate) fn with_state_path(
        path: Option<PathBuf>,
        db: &rusqlite::Connection,
    ) -> Result<Self, GatewayError> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let init = || -> io::Result<Self> {
            if path.file_name().is_none()
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let path = std::path::absolute(path)?;
            let _guard = lock_state(&path, true)?;
            let now = unix_now_secs();
            let mut buckets = match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => PairingState::default(),
                Err(e) => return Err(e),
                Ok(_) => load(&path, now)?,
            };
            if !buckets.ordinary.is_empty() || !buckets.gemini.is_empty() {
                let active = active_credentials(db, now).map_err(io::Error::other)?;
                buckets.reconcile(&active);
            }
            save(&path, &buckets)?;
            Ok(Self {
                buckets: Arc::new(Mutex::new(buckets)),
                path: Some(path),
                ..Self::default()
            })
        };
        init().map_err(|e| GatewayError::Internal {
            reason: format!("Cannot initialize pairing rate state: {}", e.kind()),
        })
    }

    fn admit(&self, external: bool, source: Source, now: i64) -> Result<(), &'static str> {
        let mut limits = if external {
            self.external.lock()
        } else {
            self.ordinary.lock()
        };
        let (limiter, key) = match source {
            Source::Local(ip) => (&mut limits.local, format!("mcp-decision:local:{ip}")),
            Source::Funnel(ip) => {
                limits
                    .funnel_global
                    .check_and_record("mcp-decision:funnel-global", now)
                    .map_err(|_| LIMITED)?;
                (
                    &mut limits.funnel_ip,
                    format!("mcp-decision:funnel-ip:{ip}"),
                )
            }
        };
        limiter.check_and_record(&key, now).map_err(|_| LIMITED)
    }
}

fn normalize_code(code: &str, peer: bool) -> Option<String> {
    let code = code.trim();
    if code.is_empty()
        || code.len() > 512
        || code
            .get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("sha256:"))
    {
        return None;
    }
    let upper = code.to_ascii_uppercase();
    let tagged = upper.split_once('-').is_some_and(|(prefix, token)| {
        matches!(prefix, "READ" | "SUPERVISED" | "EDITS" | "AUTO" | "FULL")
            && token.len() == 12
            && token
                .chars()
                .all(|c| "23456789ABCDEFGHJKLMNPQRSTUVWXYZ".contains(c))
    });
    if peer && tagged {
        return None;
    }
    Some(if tagged { upper } else { code.to_owned() })
}

#[derive(Default)]
struct ActiveCredentials {
    ordinary: BTreeSet<String>,
    gemini: BTreeSet<String>,
}

// Use the active-link index order and exclude expired rows in either supported timestamp format.
fn active_credentials(tx: &rusqlite::Connection, now: i64) -> rusqlite::Result<ActiveCredentials> {
    let mut active = tx.prepare(
        "SELECT id, expires_at, subject GLOB 'mcp-approval:gemini:*' FROM auth_pairing_links
         WHERE revoked_at IS NULL AND consumed_at IS NULL AND method = 'one-time-token'
         AND subject != ?1 AND proof_key_thumbprint IS NULL
         AND requires_connect_approval = 0 AND connect_denied = 0
         ORDER BY expires_at, rowid",
    )?;
    let mut rows = active.query([coop_contracts::MOBILE_ACCESS_SUBJECT])?;
    let mut credentials = ActiveCredentials::default();
    while let Some(row) = rows.next()? {
        if db_expiry(&row.get::<_, String>(1)?).is_some_and(|exp| exp > now) {
            let id: String = row.get(0)?;
            let digest = format!("{:x}", Sha256::digest(id.as_bytes()));
            if row.get::<_, bool>(2)? {
                credentials.gemini.insert(digest);
            } else {
                credentials.ordinary.insert(digest);
            }
        }
    }
    Ok(credentials)
}

pub(super) fn consume_pairing(
    service: &AuthService,
    code: &str,
    access: McpAccess,
    peer: bool,
    external: bool,
    source: Source,
    now: i64,
) -> Result<(), &'static str> {
    let limits = &service.pairing_limits;
    let local = matches!(source, Source::Local(_));
    limits.admit(external, source, now)?;
    let buckets = Arc::clone(&limits.buckets);
    let path = limits.path.clone();
    let code = normalize_code(code, peer);
    let level = json!(access);
    let level = level.as_str().ok_or(INVALID)?.to_owned();
    service.sqlite.submit_write(move |tx| {
        let mut buckets = buckets.lock();
        let _guard = if let Some(path) = path.as_deref() {
            let guard = lock_state(path, false)?;
            *buckets = load(path, now)?;
            Some(guard)
        } else {
            None
        };
        let active = active_credentials(tx, now)?;
        buckets.reconcile(&active);
        // Legacy external clients can use ordinary codes when no desktop PIN exists.
        // Check only credentials covered by the reserved budget, even on that fallback.
        let desktop = external && !active.gemini.is_empty();
        let prefix = if desktop {
            "mcp-approval:gemini:"
        } else if peer {
            "mcp-approval:peer-link:"
        } else {
            "mcp-approval:"
        };
        let allowed = format!("{prefix}{level}");
        let credentials = if desktop { active.gemini } else { active.ordinary };
        let state = buckets.select(desktop, local);
        if path.is_none() {
            state.prune(now)?;
        }
        if state.locked_until_secs > now {
            return Ok(Err(LIMITED));
        }
        // Reserve before checking the code. Storage failures cannot grant free guesses.
        let previous = state.reserve(credentials, now);
        if let Some(path) = path.as_deref() {
            save(path, &buckets)?;
        }
        let digest = code.as_ref().map(|s| format!("sha256:{:x}", Sha256::digest(s.as_bytes())));
        let row = tx.query_row(
            "SELECT id, scopes, expires_at FROM auth_pairing_links
             WHERE (credential = ?1 OR credential = ?2) AND method = 'one-time-token'
             AND (subject = ?3 OR (NOT ?5 AND subject NOT LIKE 'mcp-approval:%'))
             AND subject != ?4 AND proof_key_thumbprint IS NULL
             AND requires_connect_approval = 0 AND connect_denied = 0
             AND revoked_at IS NULL AND consumed_at IS NULL",
            (&code, &digest, &allowed, coop_contracts::MOBILE_ACCESS_SUBJECT, desktop),
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        ).optional()?;
        if let Some((id, raw, expiry)) = row
            && db_expiry(&expiry).is_some_and(|exp| exp > now)
            && let Ok(scopes) = serde_json::from_str::<Vec<String>>(&raw)
            && access.scopes().iter().all(|s| scopes.iter().any(|held| held == s))
            && tx.execute(
                "UPDATE auth_pairing_links SET consumed_at = ?1 WHERE id = ?2 AND consumed_at IS NULL",
                (now.to_string(), id),
            )? == 1
        {
            *buckets.select(desktop, local) = previous;
            if let Some(path) = path.as_deref() {
                save(path, &buckets)?;
            }
            return Ok(Ok(()));
        }
        Ok(Err(INVALID))
    }).map_err(|_| INVALID)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_rotation_reopens_only_external_decisions() -> Result<(), &'static str> {
        let limits = PairingLimits::default();
        let now = 1_800_000_000;
        let funnel = || Source::Funnel(Ipv4Addr::new(203, 0, 113, 7).into());
        let local = || Source::Local(Ipv4Addr::LOCALHOST.into());
        for _ in 0..crate::AUTH_RATE_LIMIT_MAX_ATTEMPTS {
            for external in [false, true] {
                limits.admit(external, funnel(), now)?;
                limits.admit(external, local(), now)?;
            }
            assert!(limits.admit_public_oauth("/oauth/mcp/register", funnel(), now));
            assert!(limits.admit_public_oauth("/oauth/mcp/approval", funnel(), now));
        }
        assert_eq!(limits.admit(true, funnel(), now), Err(LIMITED));
        assert_eq!(limits.admit(true, local(), now), Err(LIMITED));
        limits.begin_external_pair();
        limits.admit(true, funnel(), now)?;
        limits.admit(true, local(), now)?;
        assert_eq!(limits.admit(false, funnel(), now), Err(LIMITED));
        assert_eq!(limits.admit(false, local(), now), Err(LIMITED));
        assert!(!limits.admit_public_oauth("/oauth/mcp/register", funnel(), now));
        assert!(!limits.admit_public_oauth("/oauth/mcp/approval", funnel(), now));
        Ok(())
    }

    #[test]
    fn registration_ip_eviction_does_not_reopen_approval() {
        let limits = PairingLimits::default();
        let now = 1_800_000_000;
        let approve = || {
            let source = Source::Funnel(Ipv4Addr::new(203, 0, 113, 7).into());
            limits.admit_public_oauth("/oauth/mcp/approval", source, now)
        };
        for _ in 0..crate::AUTH_RATE_LIMIT_MAX_ATTEMPTS {
            assert!(approve());
        }
        for n in 0..=crate::AUTH_RATE_LIMIT_MAX_BUCKETS {
            let source = Source::Funnel(Ipv4Addr::from(n as u32).into());
            assert!(limits.admit_public_oauth("/oauth/mcp/register", source, now));
        }
        assert!(!approve());
    }

    #[test]
    fn funnel_ip_eviction_cannot_reset_local_or_global_limits()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let limits = PairingLimits::default();
        let now = 1_800_000_000;
        let local = Ipv4Addr::LOCALHOST.into();
        for external in [false, true] {
            for _ in 0..crate::AUTH_RATE_LIMIT_MAX_ATTEMPTS {
                limits.admit(external, Source::Local(local), now)?;
                limits.admit(external, Source::Funnel(local), now)?;
            }
        }
        for limiter in [&limits.ordinary, &limits.external] {
            let mut decisions = limiter.lock();
            for n in 0..=crate::AUTH_RATE_LIMIT_MAX_BUCKETS {
                let key = format!("mcp-decision:funnel-ip:2001:db8::{n:x}");
                decisions.funnel_ip.check_and_record(&key, now)?;
            }
        }
        for external in [false, true] {
            for source in [Source::Local(local), Source::Funnel(local)] {
                assert_eq!(limits.admit(external, source, now), Err(LIMITED));
            }
        }
        Ok(())
    }
}
