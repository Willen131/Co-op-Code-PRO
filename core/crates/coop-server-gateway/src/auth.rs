//! `AuthService` core: SQLite-backed pairing credentials, dev token exchange, session issuance, and HMAC-SHA256 verification
//! Every successful session verification checks SQLite `auth_sessions` for revocation/expiry.
//! Recent mobile revocations can reject a request before a SQLite read.

use std::collections::HashMap;
use std::sync::Arc;

use coop_contracts::MOBILE_ACCESS_SUBJECT;
use coop_server_runtime::{SERVER_SIGNING_KEY_BYTES, SERVER_SIGNING_KEY_NAME, ServerSecretStore};
use coop_sqlite::SqliteKernel;
use parking_lot::{Mutex, RwLock};
use tokio::sync::broadcast;

mod pairing;
mod session_guard;
pub(crate) use session_guard::SessionGuard;

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
#[path = "auth_time.rs"]
pub(crate) mod time;
use self::time::{claim_expiry, db_expiry};

use crate::GatewayError;
use crate::auth_schema::{
    DESKTOP_BOOTSTRAP_SESSION_ID, admin_client_scopes, normalize_session_method,
    verify_rolling_bootstrap_token,
};
pub use crate::auth_types::{
    AUTH_RATE_LIMIT_MAX_ATTEMPTS, AUTH_RATE_LIMIT_MAX_BUCKETS, AUTH_RATE_LIMIT_WINDOW_SECS,
    AuthRateLimiter, AuthenticatedSession, DEFAULT_SESSION_TTL_SECS,
    DPOP_RENEWABLE_ACCESS_TTL_SECS, HmacPayloadSigner, LEGACY_SESSION_COOKIE_NAME,
    MAX_PROOF_KEY_TRACKING, SessionClaims, SessionInvalidationEvent, WS_TICKET_TTL_SECS,
    WebSocketTicketClaims, WebSocketTicketUse, build_session_cookie, constant_time_eq,
    extract_cookie, random_b64url, random_hex, scoped_cookie_name, unix_now_secs,
};
pub use crate::dpop::{
    DPOP_CLOCK_SKEW_SECS, DpopError, DpopJwk, VerifiedDpopProof, compute_ath, jwk_thumbprint,
    normalize_htu, sign_dpop_proof, verify_dpop_proof,
};

pub(crate) struct DbSessionRow {
    pub(crate) revoked_at: Option<String>,
    pub(crate) expires_at: i64,
    pub(crate) jkt: Option<String>,
}

pub struct AuthService {
    pub(crate) sqlite: Arc<SqliteKernel>,
    pub(crate) secrets: Arc<ServerSecretStore>,
    pub(crate) signer: HmacPayloadSigner,
    pub(crate) dev_auth_token: Option<String>,
    pub(crate) bootstrap_token: Option<String>,
    pub(crate) bootstrap_secret: Option<String>,
    pub(crate) cookie_name: String,
    pub(crate) previous_cookie: Option<String>,
    pub(crate) external_mcp:
        std::sync::OnceLock<std::sync::Weak<crate::external_mcp::control::Registration>>,
    pub(crate) external_grants: Mutex<crate::external_mcp::grants::Registry>,
    pub(crate) pairing_limits: crate::oauth_approval::PairingLimits,
    rate_limiter: Mutex<AuthRateLimiter>,
    pub(crate) invalidation_tx: broadcast::Sender<SessionInvalidationEvent>,
    latest_session_by_jkt: RwLock<HashMap<String, String>>,
    revoked_mobile: Mutex<std::collections::VecDeque<String>>,
}

impl AuthService {
    pub fn new(
        sqlite: Arc<SqliteKernel>,
        secrets: Arc<ServerSecretStore>,
        cookie_name: impl Into<String>,
        dev_auth_token: Option<String>,
        bootstrap_token: Option<String>,
    ) -> Result<Self, GatewayError> {
        Self::new_with_bootstrap(
            sqlite,
            secrets,
            cookie_name,
            dev_auth_token,
            bootstrap_token,
            None,
        )
    }

    pub fn new_with_bootstrap(
        sqlite: Arc<SqliteKernel>,
        secrets: Arc<ServerSecretStore>,
        cookie_name: impl Into<String>,
        dev_auth_token: Option<String>,
        bootstrap_token: Option<String>,
        bootstrap_secret: Option<String>,
    ) -> Result<Self, GatewayError> {
        let key = secrets
            .get_or_create_random(SERVER_SIGNING_KEY_NAME, SERVER_SIGNING_KEY_BYTES)
            .map_err(|e| GatewayError::Internal {
                reason: format!("load server signing key: {e}"),
            })?;
        let signer = HmacPayloadSigner::new(key.expose_secret().to_vec())?;
        let (invalidation_tx, _) = broadcast::channel(128);
        let pairing_limits = pairing::limits(&sqlite)?;
        let service = Self {
            sqlite,
            secrets,
            signer,
            dev_auth_token,
            bootstrap_token: bootstrap_token.filter(|t| !t.is_empty()),
            bootstrap_secret: bootstrap_secret.filter(|s| !s.is_empty()),
            cookie_name: cookie_name.into(),
            previous_cookie: None,
            external_grants: Default::default(),
            external_mcp: Default::default(),
            pairing_limits,
            rate_limiter: Mutex::new(AuthRateLimiter::default()),
            invalidation_tx,
            latest_session_by_jkt: RwLock::new(HashMap::new()),
            revoked_mobile: Mutex::default(),
        };
        if service.bootstrap_token.is_some() || service.bootstrap_secret.is_some() {
            service.ensure_desktop_bootstrap_session(unix_now_secs())?;
        }
        Ok(service)
    }

    pub fn with_bootstrap_secret(
        mut self,
        bootstrap_secret: Option<String>,
    ) -> Result<Self, GatewayError> {
        let already_ensured = self.bootstrap_token.is_some() || self.bootstrap_secret.is_some();
        self.bootstrap_secret = bootstrap_secret.filter(|s| !s.is_empty());
        if !already_ensured && self.bootstrap_secret.is_some() {
            self.ensure_desktop_bootstrap_session(unix_now_secs())?;
        }
        Ok(self)
    }

    pub fn with_previous_cookie(mut self, name: String) -> Self {
        if self.cookie_name != name && name != LEGACY_SESSION_COOKIE_NAME {
            self.previous_cookie = Some(name);
        }
        self
    }

    pub fn cookie_name(&self) -> &str {
        &self.cookie_name
    }

    pub fn secrets(&self) -> &ServerSecretStore {
        &self.secrets
    }

    pub fn subscribe_invalidation(&self) -> broadcast::Receiver<SessionInvalidationEvent> {
        self.invalidation_tx.subscribe()
    }

    // Deny only. Eviction or restart always falls back to the authoritative
    // SQLite check. A newly paired device has a fresh random session ID.
    pub(crate) fn remember_mobile_revocation(&self, sid: &str) {
        let mut revoked = self.revoked_mobile.lock();
        if revoked.len() >= MAX_PROOF_KEY_TRACKING {
            revoked.pop_front();
        }
        revoked.push_back(sid.to_owned());
    }

    pub(crate) fn mobile_revoked(&self, sid: &str) -> bool {
        self.revoked_mobile.lock().iter().rev().any(|id| id == sid)
    }

    pub fn notify_mobile_disabled(&self) {
        let _ = self
            .invalidation_tx
            .send(SessionInvalidationEvent::MobileDisabled);
    }

    pub fn check_rate_limit(&self, client_ip: &str, now_secs: i64) -> Result<(), GatewayError> {
        self.rate_limiter
            .lock()
            .check_and_record(client_ip, now_secs)
    }

    pub fn issue_session(
        &self,
        subject: &str,
        scopes: Vec<String>,
        method: &str,
        jkt: Option<String>,
        renewable: bool,
        now_secs: i64,
    ) -> Result<(String, SessionClaims), GatewayError> {
        self.issue_checked_session((subject, scopes, method), jkt, renewable, now_secs, None)
    }

    fn issue_checked_session(
        &self,
        (subject, scopes, method): (&str, Vec<String>, &str),
        jkt: Option<String>,
        renewable: bool,
        now_secs: i64,
        credential: Option<pairing::PendingLink>,
    ) -> Result<(String, SessionClaims), GatewayError> {
        let sid = format!("sess_{}", random_hex(16));
        let db_expires_at = now_secs + DEFAULT_SESSION_TTL_SECS;
        let token_exp = if renewable {
            now_secs + DPOP_RENEWABLE_ACCESS_TTL_SECS
        } else {
            db_expires_at
        };
        let scopes_json = serde_json::to_string(&scopes).map_err(|e| GatewayError::Internal {
            reason: e.to_string(),
        })?;
        let sid_c = sid.clone();
        let subj_c = subject.to_owned();
        let method_c = method.to_owned();
        let jkt_c = jkt.clone();
        let issued_s = now_secs.to_string();
        let expires_s = db_expires_at.to_string();
        let claims = SessionClaims {
            v: 2,
            kind: String::from("session"),
            sid: sid.clone(),
            sub: subject.to_owned(),
            scopes,
            method: method.to_owned(),
            jkt: jkt.clone(),
            rtc: None,
            plk: None,
            rnw: if renewable { Some(1) } else { None },
            iat: now_secs,
            exp: token_exp,
        };
        let token = self.signer.sign(&claims)?;
        let inserted = self.sqlite
            .submit_write(move |tx| {
                if let Some(link) = credential
                    && !link.consume(tx, &subj_c, &issued_s, jkt_c.as_deref())?
                {
                    return Ok(false);
                }
                tx.execute(
                    "INSERT INTO auth_sessions \
                     (session_id, subject, scopes, method, issued_at, expires_at, proof_key_thumbprint) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    (
                        sid_c.as_str(),
                        subj_c.as_str(),
                        scopes_json.as_str(),
                        method_c.as_str(),
                        issued_s.as_str(),
                        expires_s.as_str(),
                        jkt_c.as_deref(),
                    ),
                )?;
                Ok(true)
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("persist auth session: {e}"),
            })?;
        if !inserted {
            return Err(GatewayError::Unauthorized {
                reason: "pairing credential no longer available".into(),
            });
        }
        if let Some(ref thumb) = jkt {
            let mut map = self.latest_session_by_jkt.write();
            if map.len() >= MAX_PROOF_KEY_TRACKING
                && !map.contains_key(thumb)
                && let Some(first) = map.keys().next().cloned()
            {
                map.remove(&first);
            }
            map.insert(thumb.clone(), sid.clone());
        }
        Ok((token, claims))
    }

    pub fn ensure_desktop_bootstrap_session(
        &self,
        now_secs: i64,
    ) -> Result<AuthenticatedSession, GatewayError> {
        let scopes = admin_client_scopes();
        let scopes_json = serde_json::to_string(&scopes).map_err(|e| GatewayError::Internal {
            reason: e.to_string(),
        })?;
        let min_valid_exp = now_secs.saturating_add(DEFAULT_SESSION_TTL_SECS / 2);
        let expected_scopes = scopes_json.clone();
        let existing_exp = self
            .sqlite
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT subject, scopes, method, revoked_at, expires_at, proof_key_thumbprint \
                     FROM auth_sessions WHERE session_id = ?1",
                )?;
                let mut rows = stmt.query([DESKTOP_BOOTSTRAP_SESSION_ID])?;
                let Some(row) = rows.next()? else {
                    return Ok(None);
                };
                let subject: String = row.get(0)?;
                let stored_scopes: String = row.get(1)?;
                let method: String = row.get(2)?;
                let revoked: Option<String> = row.get(3)?;
                let exp_raw: String = row.get(4)?;
                let jkt: Option<String> = row.get(5)?;
                Ok((revoked.is_none()
                    && jkt.is_none()
                    && subject == "desktop-local"
                    && method == "bearer-access-token"
                    && stored_scopes == expected_scopes)
                    .then(|| db_expiry(&exp_raw))
                    .flatten()
                    .filter(|&exp| exp >= min_valid_exp))
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("query desktop bootstrap session: {e}"),
            })?;
        let expires_at = if let Some(exp) = existing_exp {
            exp
        } else {
            let fresh_exp = now_secs.saturating_add(DEFAULT_SESSION_TTL_SECS);
            let issued_s = now_secs.to_string();
            let expires_s = fresh_exp.to_string();
            self.sqlite
                .submit_write(move |tx| {
                    tx.execute(
                        "INSERT INTO auth_sessions \
                         (session_id, subject, scopes, method, issued_at, expires_at, proof_key_thumbprint) \
                         VALUES (?1, 'desktop-local', ?2, 'bearer-access-token', ?3, ?4, NULL) \
                         ON CONFLICT(session_id) DO UPDATE SET \
                           subject = excluded.subject, \
                           scopes = excluded.scopes, \
                           method = excluded.method, \
                           issued_at = excluded.issued_at, \
                           expires_at = excluded.expires_at, \
                           revoked_at = NULL",
                        (DESKTOP_BOOTSTRAP_SESSION_ID, scopes_json.as_str(), issued_s.as_str(), expires_s.as_str()),
                    )?;
                    Ok(())
                })
                .map_err(|e| GatewayError::Internal {
                    reason: format!("persist desktop bootstrap session: {e}"),
                })?;
            fresh_exp
        };
        Ok(AuthenticatedSession {
            session_id: String::from(DESKTOP_BOOTSTRAP_SESSION_ID),
            subject: String::from("desktop-local"),
            scopes,
            method: String::from("bearer-access-token"),
            jkt: None,
            is_mobile_access: false,
            is_mcp_client: false,
            expires_at,
            renewable: false,
        })
    }

    pub fn matches_desktop_bootstrap_credential(&self, candidate: &str, now_secs: i64) -> bool {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(expected) = self.bootstrap_token.as_deref()
            && constant_time_eq(expected.as_bytes(), trimmed.as_bytes())
        {
            return true;
        }
        self.bootstrap_secret
            .as_deref()
            .is_some_and(|secret| verify_rolling_bootstrap_token(secret, trimmed, now_secs))
    }

    pub fn exchange_desktop_bootstrap(
        &self,
        candidate: &str,
        method: &str,
        now_secs: i64,
    ) -> Result<(String, SessionClaims), GatewayError> {
        if !self.matches_desktop_bootstrap_credential(candidate, now_secs) {
            return Err(GatewayError::Unauthorized {
                reason: String::from("invalid desktop bootstrap token"),
            });
        }
        let normalized = normalize_session_method(method);
        self.issue_session(
            "desktop-local",
            admin_client_scopes(),
            normalized,
            None,
            false,
            now_secs,
        )
    }

    pub fn exchange_dev_auth_token(
        &self,
        candidate: &str,
        now_secs: i64,
    ) -> Result<(String, SessionClaims), GatewayError> {
        let Some(expected) = self.dev_auth_token.as_deref() else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("dev auth token is not configured"),
            });
        };
        if !constant_time_eq(expected.as_bytes(), candidate.as_bytes()) {
            return Err(GatewayError::Unauthorized {
                reason: String::from("invalid dev auth token"),
            });
        }
        self.issue_session(
            "dev-user",
            admin_client_scopes(),
            "browser-session-cookie",
            None,
            false,
            now_secs,
        )
    }

    pub(crate) fn load_db_session(&self, sid: &str) -> Result<Option<DbSessionRow>, GatewayError> {
        let sid_c = sid.to_owned();
        self.sqlite
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT revoked_at, expires_at, proof_key_thumbprint \
                     FROM auth_sessions WHERE session_id = ?1",
                )?;
                let mut rows = stmt.query_map([sid_c.as_str()], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?;
                Ok(rows
                    .next()
                    .transpose()?
                    .and_then(|(revoked_at, exp_str, jkt)| {
                        Some(DbSessionRow {
                            revoked_at,
                            expires_at: db_expiry(&exp_str)?,
                            jkt,
                        })
                    }))
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("query auth_sessions: {e}"),
            })
    }

    pub fn verify_session_token(
        &self,
        token: &str,
        now_secs: i64,
    ) -> Result<AuthenticatedSession, GatewayError> {
        let claims: SessionClaims = self.signer.verify_and_decode(token)?;
        if claims.kind != "session" || !matches!(claims.v, 1 | 2) {
            return Err(GatewayError::Unauthorized {
                reason: String::from("token kind is not session"),
            });
        }
        let Some(row) = self.load_db_session(&claims.sid)? else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("session not found"),
            });
        };
        if row.revoked_at.is_some() {
            return Err(GatewayError::Unauthorized {
                reason: String::from("session has been revoked"),
            });
        }
        let Some(token_exp) = claim_expiry(claims.iat, claims.exp) else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("invalid session timestamps"),
            });
        };
        let effective_exp = if claims.plk == Some(1) {
            row.expires_at
        } else {
            token_exp.min(row.expires_at)
        };
        if effective_exp <= now_secs {
            return Err(GatewayError::Unauthorized {
                reason: String::from("session expired"),
            });
        }
        let is_mobile = claims.sub == MOBILE_ACCESS_SUBJECT;
        let is_mcp = claims.method == "mcp-client"
            || claims.sub == "mcp-client"
            || claims.rtc.is_some()
            || claims.plk.is_some();
        Ok(AuthenticatedSession {
            session_id: claims.sid,
            subject: claims.sub,
            scopes: claims.scopes,
            method: claims.method,
            jkt: claims.jkt.or(row.jkt),
            is_mobile_access: is_mobile,
            is_mcp_client: is_mcp,
            expires_at: effective_exp,
            renewable: claims.rnw == Some(1),
        })
    }
}
