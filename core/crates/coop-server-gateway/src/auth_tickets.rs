//! @layer L3
//! @purpose DPoP 1h access-token renewal, SQLite session revocation, 5m WS tickets, and HTTP credential extraction for `AuthService`
//! @invariants Checks SQLite revocation before renewing or validating tickets; enforces DPoP proof for `jkt`-bound sessions and `rpc` tickets
//! @public-surface (methods on AuthService)

use axum::http::HeaderMap;
use axum::http::header::{AUTHORIZATION, COOKIE};
use coop_contracts::MOBILE_ACCESS_SUBJECT;

use crate::GatewayError;
use crate::auth::AuthService;
use crate::auth::time::{claim_expiry, db_expiry};
use crate::auth_schema::{DESKTOP_BOOTSTRAP_SESSION_ID, expand_contract_scopes};
use crate::auth_types::{
    AuthenticatedSession, DPOP_RENEWABLE_ACCESS_TTL_SECS, LEGACY_SESSION_COOKIE_NAME,
    SessionClaims, SessionInvalidationEvent, WS_TICKET_TTL_SECS, WebSocketTicketClaims,
    WebSocketTicketUse, build_session_cookie, extract_cookie,
};
use crate::dpop::verify_dpop_proof;

fn require_client_transport(session: &AuthenticatedSession) -> Result<(), GatewayError> {
    if session.is_mcp_client || session.subject == "cloud-connect" {
        return Err(GatewayError::Unauthorized { reason: "session restricted to its issuing transport".into() });
    }
    Ok(())
}

impl AuthService {
    pub fn renew_dpop_access_token(
        &self,
        current_token: &str,
        dpop_jwt: &str,
        htm: &str,
        htu: &str,
        now_secs: i64,
    ) -> Result<(String, SessionClaims), GatewayError> {
        let claims: SessionClaims = self.signer.verify_and_decode(current_token)?;
        if claims.kind != "session"
            || claims.rnw != Some(1)
            || claim_expiry(claims.iat, claims.exp).is_none()
        {
            return Err(GatewayError::Unauthorized {
                reason: String::from("token is not a renewable DPoP access token"),
            });
        }
        let Some(row) = self.load_db_session(&claims.sid)? else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("session not found"),
            });
        };
        if row.revoked_at.is_some() || row.expires_at <= now_secs {
            return Err(GatewayError::Unauthorized {
                reason: String::from("renewable session window expired or revoked"),
            });
        }
        let proof = verify_dpop_proof(dpop_jwt, htm, htu, None, now_secs, &self.secrets)
            .map_err(|e| GatewayError::Unauthorized {
                reason: e.to_string(),
            })?;
        let bound_jkt = claims.jkt.clone().or(row.jkt);
        if bound_jkt.as_deref() != Some(proof.jkt.as_str()) {
            return Err(GatewayError::Unauthorized {
                reason: String::from("DPoP key thumbprint does not match session"),
            });
        }
        let renewed = SessionClaims {
            iat: now_secs,
            exp: (now_secs + DPOP_RENEWABLE_ACCESS_TTL_SECS).min(row.expires_at),
            jkt: Some(proof.jkt),
            ..claims
        };
        let token = self.signer.sign(&renewed)?;
        Ok((token, renewed))
    }

    pub fn revoke_session(&self, session_id: &str, now_secs: i64) -> Result<bool, GatewayError> {
        let existing_jkt = self.load_db_session(session_id)?.and_then(|r| r.jkt);
        let sid_c = session_id.to_owned();
        let now_s = now_secs.to_string();
        let updated = self
            .sqlite
            .submit_write(move |tx| {
                let n = tx.execute(
                    "UPDATE auth_sessions SET revoked_at = ?1 \
                     WHERE session_id = ?2 AND revoked_at IS NULL",
                    (now_s.as_str(), sid_c.as_str()),
                )?;
                Ok(n > 0)
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("revoke session: {e}"),
            })?;
        let _ = self
            .invalidation_tx
            .send(SessionInvalidationEvent::SessionRevoked {
                session_id: session_id.to_owned(),
                jkt: existing_jkt,
            });
        Ok(updated)
    }

    pub fn issue_ws_ticket(
        &self,
        session: &AuthenticatedSession,
        use_kind: WebSocketTicketUse,
        now_secs: i64,
    ) -> Result<(String, WebSocketTicketClaims), GatewayError> {
        require_client_transport(session)?;
        let claims = WebSocketTicketClaims {
            v: 1,
            kind: String::from("websocket"),
            sid: session.session_id.clone(),
            aud: use_kind.as_str().to_owned(),
            jkt: match use_kind {
                WebSocketTicketUse::Rpc => session.jkt.clone(),
                WebSocketTicketUse::Media => None,
            },
            iat: now_secs,
            exp: now_secs + WS_TICKET_TTL_SECS,
        };
        let ticket = self.signer.sign(&claims)?;
        Ok((ticket, claims))
    }

    pub fn verify_ws_ticket(
        &self,
        ticket: &str,
        use_kind: WebSocketTicketUse,
        dpop_jwt: Option<&str>,
        htm: &str,
        htu: &str,
        now_secs: i64,
    ) -> Result<AuthenticatedSession, GatewayError> {
        let claims: WebSocketTicketClaims = self.signer.verify_and_decode(ticket)?;
        if claims.kind != "websocket" || claims.aud != use_kind.as_str() {
            return Err(GatewayError::Unauthorized {
                reason: String::from("invalid websocket ticket audience"),
            });
        }
        if claim_expiry(claims.iat, claims.exp).is_none_or(|exp| exp <= now_secs) {
            return Err(GatewayError::Unauthorized {
                reason: String::from("websocket ticket expired"),
            });
        }
        if let Some(expected_jkt) = claims.jkt.as_deref() {
            let jwt = dpop_jwt.ok_or_else(|| GatewayError::Unauthorized {
                reason: String::from("DPoP proof required for jkt-bound websocket ticket"),
            })?;
            let proof = verify_dpop_proof(jwt, htm, htu, Some(ticket), now_secs, &self.secrets)
                .map_err(|e| GatewayError::Unauthorized {
                    reason: e.to_string(),
                })?;
            if proof.jkt != expected_jkt {
                return Err(GatewayError::Unauthorized {
                    reason: String::from("DPoP key thumbprint mismatch on websocket ticket"),
                });
            }
        }
        let session = self.load_active_session_by_id(&claims.sid, now_secs)?;
        require_client_transport(&session)?;
        Ok(session)
    }

    pub fn load_active_session_by_id(
        &self,
        sid: &str,
        now_secs: i64,
    ) -> Result<AuthenticatedSession, GatewayError> {
        let resolved_sid = if sid == "desktop-bootstrap"
            && (self.bootstrap_token.is_some() || self.bootstrap_secret.is_some())
        {
            DESKTOP_BOOTSTRAP_SESSION_ID
        } else {
            sid
        };
        let sid_c = resolved_sid.to_owned();
        let row = self
            .sqlite
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT subject, scopes, method, expires_at, revoked_at, proof_key_thumbprint \
                     FROM auth_sessions WHERE session_id = ?1",
                )?;
                let mut rows = stmt.query_map([sid_c.as_str()], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                })?;
                rows.next().transpose().map_err(Into::into)
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("load session: {e}"),
            })?;
        let Some((subject, scopes_json, method, exp_str, revoked_at, jkt)) = row else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("session not found"),
            });
        };
        let Some(exp) = db_expiry(&exp_str).filter(|&exp| revoked_at.is_none() && exp > now_secs)
        else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("session revoked or expired"),
            });
        };
        let raw_scopes: Vec<String> = serde_json::from_str(&scopes_json).unwrap_or_default();
        let scopes = expand_contract_scopes(&raw_scopes);
        Ok(AuthenticatedSession {
            session_id: resolved_sid.to_owned(),
            is_mobile_access: subject == MOBILE_ACCESS_SUBJECT,
            is_mcp_client: method == "mcp-client" || subject == "mcp-client",
            subject,
            scopes,
            method,
            jkt,
            expires_at: exp,
            renewable: false,
        })
    }

    pub fn logout_cookie_headers(&self, is_https: bool) -> Vec<String> {
        let mut out = vec![build_session_cookie(&self.cookie_name, "", 0, is_https)];
        if let Some(name) = &self.previous_cookie {
            out.push(build_session_cookie(name, "", 0, is_https));
        }
        if self.cookie_name != LEGACY_SESSION_COOKIE_NAME {
            out.push(build_session_cookie(LEGACY_SESSION_COOKIE_NAME, "", 0, is_https));
        }
        out
    }

    pub fn authenticate_http_headers(
        &self,
        headers: &HeaderMap,
        htm: &str,
        htu: &str,
        now_secs: i64,
    ) -> Result<AuthenticatedSession, GatewayError> {
        if let Some(auth) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
            if let Some(bearer) = auth.strip_prefix("Bearer ").map(str::trim) {
                if self.matches_desktop_bootstrap_credential(bearer, now_secs) {
                    return self.ensure_desktop_bootstrap_session(now_secs);
                }
                let session = self.verify_session_token(bearer, now_secs)?;
                if session.jkt.is_some() {
                    return Err(GatewayError::Unauthorized {
                        reason: String::from(
                            "DPoP-bound session requires DPoP authorization scheme",
                        ),
                    });
                }
                require_client_transport(&session)?;
                return Ok(session);
            }
            if let Some(dpop_tok) = auth.strip_prefix("DPoP ").map(str::trim) {
                let dpop_jwt = headers
                    .get("dpop")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| GatewayError::Unauthorized {
                        reason: String::from("missing DPoP proof header"),
                    })?;
                let session = self.verify_session_token(dpop_tok, now_secs)?;
                let proof =
                    verify_dpop_proof(dpop_jwt, htm, htu, Some(dpop_tok), now_secs, &self.secrets)
                        .map_err(|e| GatewayError::Unauthorized {
                            reason: e.to_string(),
                        })?;
                if session.jkt.as_deref() != Some(proof.jkt.as_str()) {
                    return Err(GatewayError::Unauthorized {
                        reason: String::from("DPoP thumbprint does not match session"),
                    });
                }
                require_client_transport(&session)?;
                return Ok(session);
            }
        }
        let cookie_header = headers.get(COOKIE).and_then(|v| v.to_str().ok());
        let names = [Some(self.cookie_name.as_str()), self.previous_cookie.as_deref(), Some(LEGACY_SESSION_COOKIE_NAME)];
        if let Some(tok) = cookie_header.and_then(|c| names.into_iter().flatten().find_map(|name| extract_cookie(c, name))) {
            if self.matches_desktop_bootstrap_credential(tok, now_secs) {
                return self.ensure_desktop_bootstrap_session(now_secs);
            }
            let session = self.verify_session_token(tok, now_secs)?;
            require_client_transport(&session)?;
            if session.jkt.is_some() || session.method == "dpop-access-token" {
                return Err(GatewayError::Unauthorized { reason: "proof-bound token requires DPoP".into() });
            }
            return Ok(session);
        }
        Err(GatewayError::Unauthorized {
            reason: String::from("missing authentication credentials"),
        })
    }
}
