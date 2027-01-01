//! Pairing credentials and the restart-safe approval limit for this database.
use super::{
    AuthService, GatewayError, SessionClaims, SqliteKernel, db_expiry, random_b64url, random_hex,
    verify_dpop_proof,
};
use crate::oauth_approval::PairingLimits;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) fn limits(sqlite: &SqliteKernel) -> Result<PairingLimits, GatewayError> {
    sqlite
        .read(|db| {
            let path = db
                .path()
                .and_then(|p| Path::new(p).parent())
                .filter(|dir| dir.ends_with("userdata"))
                .map(|dir| dir.join("pairing-rate-state.json"));
            Ok(PairingLimits::with_state_path(path, db))
        })
        .map_err(|err| GatewayError::Internal {
            reason: format!("resolve pairing state location: {err}"),
        })?
}

impl AuthService {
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

    pub fn exchange_pairing_credential(
        &self,
        credential: &str,
        dpop_proof: Option<&str>,
        htm: &str,
        htu: &str,
        now_secs: i64,
    ) -> Result<(String, SessionClaims), GatewayError> {
        self.exchange_pairing_for_gateway(credential, dpop_proof, htm, htu, now_secs, true)
    }

    pub(crate) fn exchange_pairing_for_gateway(
        &self,
        credential: &str,
        dpop_proof: Option<&str>,
        htm: &str,
        htu: &str,
        now_secs: i64,
        mobile_enabled: bool,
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
        if credential.is_empty()
            || credential.len() > 512
            || credential
                .get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case("sha256:"))
        {
            return Err(GatewayError::Unauthorized {
                reason: "invalid pairing credential".into(),
            });
        }
        let digest = format!("sha256:{:x}", Sha256::digest(credential.as_bytes()));
        let cred_c = credential.to_owned();
        let proof_key = verified_jkt.clone();
        let pending = self
            .sqlite
            .read(move |tx| {
                let mut stmt = tx.prepare(
                    "SELECT subject, scopes, expires_at, id FROM auth_pairing_links \
                     WHERE (credential = ?1 OR credential = ?3) \
                       AND method = 'one-time-token' AND subject NOT LIKE 'mcp-approval:%' \
                       AND consumed_at IS NULL AND revoked_at IS NULL AND connect_denied = 0 \
                       AND requires_connect_approval = 0 \
                       AND (proof_key_thumbprint IS NULL OR proof_key_thumbprint = ?2)",
                )?;
                let mut rows = stmt.query_map(
                    (cred_c.as_str(), proof_key.as_deref(), digest.as_str()),
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    },
                )?;
                let Some((subject, scopes_json, exp_str, id)) = rows.next().transpose()? else {
                    return Ok(None);
                };
                if db_expiry(&exp_str).is_none_or(|exp| exp <= now_secs) {
                    return Ok(None);
                }
                Ok(Some((
                    subject,
                    PendingLink {
                        id,
                        scopes_json,
                        exp_str,
                        credential: cred_c,
                        digest,
                    },
                )))
            })
            .map_err(|e| GatewayError::Internal {
                reason: format!("consume pairing credential: {e}"),
            })?;
        let Some((subject, link)) = pending else {
            return Err(GatewayError::Unauthorized {
                reason: String::from("invalid, expired, or already-used pairing credential"),
            });
        };
        // Reject before the transaction that consumes the one-time credential.
        crate::auth_tickets::require_enabled_subject(&subject, mobile_enabled)?;
        let scopes: Vec<String> =
            serde_json::from_str(&link.scopes_json).map_err(|_| GatewayError::Unauthorized {
                reason: "invalid pairing scopes".into(),
            })?;
        let renewable = verified_jkt.is_some();
        let method = if renewable {
            "dpop-access-token"
        } else {
            "browser-session-cookie"
        };
        self.issue_checked_session(
            (&subject, scopes, method),
            verified_jkt,
            renewable,
            now_secs,
            Some(link),
        )
    }
}

pub(super) struct PendingLink {
    id: String,
    scopes_json: String,
    exp_str: String,
    credential: String,
    digest: String,
}

impl PendingLink {
    // Revalidate the same authorization and consume only in the session INSERT transaction.
    pub(super) fn consume(
        self,
        tx: &rusqlite::Transaction<'_>,
        subject: &str,
        now: &str,
        proof: Option<&str>,
    ) -> rusqlite::Result<bool> {
        Ok(tx.execute(
            "UPDATE auth_pairing_links SET consumed_at=?1 WHERE id=?2 AND subject=?3 AND scopes=?4
             AND expires_at=?5 AND credential IN (?6, ?7) AND method='one-time-token'
             AND consumed_at IS NULL AND revoked_at IS NULL AND connect_denied=0
             AND requires_connect_approval=0 AND (proof_key_thumbprint IS NULL OR proof_key_thumbprint=?8)",
            (now, self.id, subject, self.scopes_json, self.exp_str, self.credential, self.digest, proof)
        )? == 1)
    }
}
