//! @layer L3
//! @purpose `AuthService` core: SQLite-backed pairing credentials, dev token exchange, session issuance, and HMAC-SHA256 verification
//! @invariants Every session verification checks SQLite `auth_sessions` for revocation/expiry; DPoP replay markers persist atomically in `ServerSecretStore`
//! @public-surface AuthService (plus re-exports from auth_types and dpop)

use std::collections::HashMap;
use std::sync::Arc;

use coop_contracts::MOBILE_ACCESS_SUBJECT;
use coop_server_runtime::{
    SERVER_SIGNING_KEY_BYTES, SERVER_SIGNING_KEY_NAME, ServerSecretStore,
};
use coop_sqlite::SqliteKernel;
use parking_lot::{Mutex, RwLock};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
#[path = "auth_time.rs"]
pub(crate) mod time;
use self::time::{claim_expiry, db_expiry};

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
use crate::GatewayError;
use crate::auth_schema::{
    DESKTOP_BOOTSTRAP_SESSION_ID, admin_client_scopes, normalize_session_method,
    verify_rolling_bootstrap_token,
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
    rate_limiter: Mutex<AuthRateLimiter>,
    pub(crate) invalidation_tx: broadcast::Sender<SessionInvalidationEvent>,
    latest_session_by_jkt: RwLock<HashMap<String, String>>,
}

impl AuthService {
    pub fn new(
        sqlite: Arc<SqliteKernel>,
        secrets: Arc<ServerSecretStore>,
        cookie_name: impl Into<String>,
        dev_auth_token: Option<String>,
        bootstrap_token: Option<String>,
    ) -> Result<Self, GatewayError> {
        let key = secrets
            .get_or_create_random(SERVER_SIGNING_KEY_NAME, SERVER_SIGNING_KEY_BYTES)
            .map_err(|e| GatewayError::Internal {
                reason: format!("load server signing key: {e}"),
            })?;
        let signer = HmacPayloadSigner::new(key.expose_secret().to_vec())?;
        let (invalidation_tx, _) = broadcast::channel(128);
        let service = Self {
            sqlite,
            secrets,
            signer,
            dev_auth_token,
            bootstrap_token: bootstrap_token.filter(|t| !t.is_empty()),
            bootstrap_secret: None,
            cookie_name: cookie_name.into(),
            previous_cookie: None,
            rate_limiter: Mutex::new(AuthRateLimiter::default()),
            invalidation_tx,
            latest_session_by_jkt: RwLock::new(HashMap::new()),
        };
        if service.bootstrap_token.is_some() {
            service.ensure_desktop_bootstrap_session(unix_now_secs())?;
        }
        Ok(service)
    }

    pub fn with_bootstrap_secret(
        mut self,
        bootstrap_secret: Option<String>,
    ) -> Result<Self, GatewayError> {
        self.bootstrap_secret = bootstrap_secret.filter(|s| !s.is_empty());
        if self.bootstrap_secret.is_some() {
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

    pub fn notify_mobile_disabled(&self) {
        let _ = self
            .invalidation_tx
            .send(SessionInvalidationEvent::MobileDisabled);
    }

    pub fn check_rate_limit(&self, client_ip: &str, now_secs: i64) -> Result<(), GatewayError> {
        self.rate_limiter.lock().check_and_record(client_ip, now_secs)
    }

    pub fn create_pairing_credential(
        &self,
        subject: &str,
        scopes: &[String],
        ttl_secs: i64,
        label: Option<&str>,
        now_secs: i64,
    ) -> Result<(String, String), GatewayError> {
        let id = format!("pair_{}", random_hex(12));
        let credential = random_b64url(32);
        let scopes_json = serde_json::to_string(scopes).map_err(|e| GatewayError::Internal {
            reason: e.to_string(),
        })?;
        let created_at = now_secs.to_string();
        let expires_at = (now_secs + ttl_secs.max(1)).to_string();
        let id_c = id.clone();
        let cred_c = format!("sha256:{:x}", Sha256::digest(credential.as_bytes()));
        let subj_c = subject.to_owned();
        let label_c = label.map(ToOwned::to_owned);
        self.sqlite
            .submit_write(move |tx| {
                tx.execute(
                    "INSERT INTO auth_pairing_links \
                     (id, credential, method, scopes, subject, label, created_at, expires_at) \
                     VALUES (?1, ?2, 'one-time-token', ?3, ?4, ?5, ?6, ?7)",
                    (
                        id_c.as_str(),
                        cred_c.as_str(),
                        scopes_json.as_str(),
                        subj_c.as_str(),
                        label_c.as_deref(),
                        created_at.as_str(),
                        expires_at.as_str(),
                    ),
                )?;
                Ok(())
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("insert pairing link: {e}"),
            })?;
        Ok((id, credential))
    }

    pub fn revoke_pairing_link(&self, id: &str, now_secs: i64) -> Result<bool, GatewayError> {
        let id_c = id.to_owned();
        let now_s = now_secs.to_string();
        self.sqlite
            .submit_write(move |tx| {
                let n = tx.execute(
                    "UPDATE auth_pairing_links SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                    (now_s.as_str(), id_c.as_str()),
                )?;
                Ok(n > 0)
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("revoke pairing link: {e}"),
            })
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
        self.sqlite
            .submit_write(move |tx| {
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
                Ok(())
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("persist auth session: {e}"),
            })?;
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
        let claims = SessionClaims {
            v: 2,
            kind: String::from("session"),
            sid,
            sub: subject.to_owned(),
            scopes,
            method: method.to_owned(),
            jkt,
            rtc: None,
            plk: None,
            rnw: if renewable { Some(1) } else { None },
            iat: now_secs,
            exp: token_exp,
        };
        let token = self.signer.sign(&claims)?;
        Ok((token, claims))
    }

    pub fn exchange_pairing_credential(
        &self,
        credential: &str,
        dpop_proof: Option<&str>,
        htm: &str,
        htu: &str,
        now_secs: i64,
    ) -> Result<(String, SessionClaims), GatewayError> {
        let verified_jkt = match dpop_proof {
            Some(jwt) => Some(
                verify_dpop_proof(jwt, htm, htu, None, now_secs, &self.secrets)
                    .map_err(|e| GatewayError::Unauthorized {
                        reason: e.to_string(),
                    })?
                    .jkt,
            ),
            None => None,
        };
        if credential.is_empty() || credential.len() > 512 || credential.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("sha256:")) {
            return Err(GatewayError::Unauthorized { reason: "invalid pairing credential".into() });
        }
        let digest = format!("sha256:{:x}", Sha256::digest(credential.as_bytes()));
        let cred_c = credential.to_owned();
        let proof_key = verified_jkt.clone();
        let now_s = now_secs.to_string();
        let consumed: Option<(String, String)> = self
            .sqlite
            .submit_write(move |tx| {
                let mut stmt = tx.prepare(
                    "SELECT subject, scopes, expires_at, id FROM auth_pairing_links \
                     WHERE (credential = ?1 OR credential = ?3) \
                       AND method = 'one-time-token' AND subject NOT LIKE 'mcp-approval:%' \
                       AND consumed_at IS NULL AND revoked_at IS NULL AND connect_denied = 0 \
                       AND requires_connect_approval = 0 \
                       AND (proof_key_thumbprint IS NULL OR proof_key_thumbprint = ?2)",
                )?;
                let mut rows = stmt.query_map((cred_c.as_str(), proof_key.as_deref(), digest.as_str()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                let Some((subject, scopes_json, exp_str, id)) = rows.next().transpose()? else {
                    return Ok(None);
                };
                if db_expiry(&exp_str).is_none_or(|exp| exp <= now_secs) {
                    return Ok(None);
                }
                let updated = tx.execute(
                    "UPDATE auth_pairing_links SET consumed_at = ?1 \
                     WHERE id = ?2 AND consumed_at IS NULL AND revoked_at IS NULL",
                    (now_s.as_str(), id.as_str()),
                )?;
                if updated == 0 {
                    return Ok(None);
                }
                Ok(Some((subject, scopes_json)))
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("consume pairing credential: {e}"),
            })?;
        let Some((subject, scopes_json)) = consumed else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("invalid, expired, or already-used pairing credential"),
            });
        };
        let scopes: Vec<String> = serde_json::from_str(&scopes_json).unwrap_or_default();
        let renewable = verified_jkt.is_some();
        let method = if renewable {
            "dpop-access-token"
        } else {
            "browser-session-cookie"
        };
        self.issue_session(&subject, scopes, method, verified_jkt, renewable, now_secs)
    }

    pub fn ensure_desktop_bootstrap_session(
        &self,
        now_secs: i64,
    ) -> Result<AuthenticatedSession, GatewayError> {
        let scopes = admin_client_scopes();
        let expires_at = now_secs + DEFAULT_SESSION_TTL_SECS;
        let scopes_json = serde_json::to_string(&scopes).map_err(|e| GatewayError::Internal {
            reason: e.to_string(),
        })?;
        let issued_s = now_secs.to_string();
        let expires_s = expires_at.to_string();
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
                    (
                        DESKTOP_BOOTSTRAP_SESSION_ID,
                        scopes_json.as_str(),
                        issued_s.as_str(),
                        expires_s.as_str(),
                    ),
                )?;
                Ok(())
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("persist desktop bootstrap session: {e}"),
            })?;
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
                Ok(rows.next().transpose()?.and_then(|(revoked_at, exp_str, jkt)| {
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
        let is_mcp = claims.method == "mcp-client" || claims.sub == "mcp-client"
            || claims.rtc.is_some() || claims.plk.is_some();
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
