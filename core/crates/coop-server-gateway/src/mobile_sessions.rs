//! Mobile-only pairing links and live sessions. All SQLite work runs on a blocking worker.
use super::{Command, internal};
use crate::GatewayError;
use crate::auth::{AuthService, time::db_expiry, unix_now_secs};
use coop_contracts::MOBILE_ACCESS_SUBJECT;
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
    let mut listed = devices(auth, files, now)?;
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
            for device in listed {
                if let Some(id) = device["sessionId"].as_str()
                    && target.as_deref().is_none_or(|wanted| wanted == id)
                {
                    auth.revoke_session(id, now)?;
                }
            }
            listed = devices(auth, files, now)?;
        }
        _ => {}
    }
    view["devices"] = Value::Array(listed);
    Ok(view)
}
