//! Mobile-only pairing links and live sessions. All SQLite work runs on a blocking worker.
use super::{Command, internal};
use crate::GatewayError;
use crate::auth::{AuthService, SessionInvalidationEvent, time::db_expiry, unix_now_secs};
use coop_contracts::MOBILE_ACCESS_SUBJECT;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

pub(super) fn revoke_links(auth: &AuthService) -> Result<(), GatewayError> {
    auth.sqlite
        .submit_write(move |tx| {
            tx.execute(
                "UPDATE auth_pairing_links SET revoked_at=?1
                 WHERE subject=?2 AND consumed_at IS NULL AND revoked_at IS NULL",
                (unix_now_secs().to_string(), MOBILE_ACCESS_SUBJECT),
            )?;
            Ok(())
        })
        .map_err(|_| internal())
}

// A phone can pair several times with one proof key. Keep revocation scoped
// to mobile access, even if another client also uses that key.
fn revoke_devices(
    auth: &AuthService,
    target: Option<String>,
    now: i64,
) -> Result<(), GatewayError> {
    let revoked = auth
        .sqlite
        .submit_write(move |tx| {
            let key = if let Some(id) = &target {
                tx.query_row(
                    "SELECT NULLIF(proof_key_thumbprint, '') FROM auth_sessions
                     WHERE session_id=?1 AND subject=?2 AND revoked_at IS NULL",
                    (id, MOBILE_ACCESS_SUBJECT),
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
            } else {
                None
            };
            let mut stmt = tx.prepare(
                "UPDATE auth_sessions SET revoked_at=?1
                 WHERE subject=?2 AND revoked_at IS NULL
                   AND (?3 IS NULL OR session_id=?3 OR proof_key_thumbprint=?4)
                 RETURNING session_id",
            )?;
            let ids = stmt.query_map(
                (now.to_string(), MOBILE_ACCESS_SUBJECT, target, key),
                |row| row.get::<_, String>(0),
            )?;
            Ok(ids.collect::<Result<Vec<_>, _>>()?)
        })
        .map_err(|_| internal())?;
    for session_id in revoked {
        auth.remember_mobile_revocation(&session_id);
        let _ = auth
            .invalidation_tx
            .send(SessionInvalidationEvent::SessionRevoked {
                session_id,
                jkt: None,
            });
    }
    Ok(())
}

fn devices(
    auth: &AuthService,
    files: &crate::MobileFilesService,
    now: i64,
) -> Result<Vec<Value>, GatewayError> {
    auth.sqlite
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT session_id, client_browser, client_os,
                        COALESCE(NULLIF(client_user_agent,''),client_label,client_device_type),
                        issued_at, last_connected_at, expires_at
                 FROM auth_sessions WHERE subject=?1 AND revoked_at IS NULL ORDER BY issued_at DESC",
            )?;
            let mut rows = stmt.query([MOBILE_ACCESS_SUBJECT])?;
            let mut devices = Vec::new();
            while let Some(row) = rows.next()? {
                if db_expiry(&row.get::<_, String>(6)?).is_none_or(|exp| exp <= now) {
                    continue;
                }
                let sid: String = row.get(0)?;
                let mut name = [row.get::<_, Option<String>>(1)?, row.get(2)?]
                    .into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                if name.is_empty() {
                    name = row.get(3)?;
                }
                let Some(issued) = db_expiry(&row.get::<_, String>(4)?) else { continue };
                let last = row.get::<_, Option<String>>(5)?.as_deref().and_then(db_expiry);
                devices.push(json!({
                    "sessionId":sid,
                    "name":name,
                    "issuedAt":issued*1000,
                    "lastActiveAt":last.map(|t|t*1000),
                    "connected": files.mobile_connected(&sid)
                }));
            }
            Ok(devices)
        })
        .map_err(|_| internal())
}

pub(super) fn populate(
    files: &crate::MobileFilesService,
    auth: &AuthService,
    op: Option<Command>,
    origin: Option<String>,
    mut view: Value,
) -> Result<Value, GatewayError> {
    let now = unix_now_secs();
    match op {
        Some(Command::Pair) => {
            if let Some(origin) = origin {
                revoke_links(auth)?;
                let (_, credential) = auth.create_pairing_credential(
                    MOBILE_ACCESS_SUBJECT,
                    &["orchestration:read".into(), "orchestration:operate".into()],
                    180,
                    None,
                    now,
                )?;
                view["pairing"] = json!({"url":format!("{origin}/pair#token={credential}"),"expiresAt":(now+180)*1000});
            } else {
                view["problem"] = json!("requestFailed");
            }
        }
        Some(Command::Revoke { .. } | Command::RevokeAll) => {
            let target = if let Some(Command::Revoke { session_id }) = op {
                Some(session_id)
            } else {
                revoke_links(auth)?;
                None
            };
            revoke_devices(auth, target, now)?;
        }
        _ => {}
    }
    view["devices"] = Value::Array(devices(auth, files, now)?);
    Ok(view)
}
