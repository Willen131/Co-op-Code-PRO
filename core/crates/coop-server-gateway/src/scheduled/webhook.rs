//! Authenticate inbound scheduled task webhooks and deduplicate deliveries.
use super::*;
use crate::{
    MobileRequestClass, OriginGuardConfig, auth::constant_time_eq, classify_mobile_request,
};
use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;

mod expressions;
#[cfg(test)]
#[path = "webhook_tests.rs"]
mod tests;
use expressions::Expressions;
pub(super) use expressions::{valid_filter, valid_template};

const MAX_BYTES: usize = 1024 * 1024;
const LOG_LIMIT: usize = 64 * 1024;
const QUEUE_LIMIT: i64 = 20;

pub(super) fn claim(tx: &Connection, task: &Value, key: &str) -> Db<String> {
    let raw:String=tx.query_row("UPDATE scheduled_task_webhook_pending SET state='running'
       WHERE task_id=? AND delivery_id=? AND state IN ('pending','dispatching') AND due_at<=unixepoch('subsec')*1000
       RETURNING request_json",params![required(task,"id")?,key],|r|r.get(0))?;
    let mut req: Value =
        serde_json::from_str(&raw).map_err(|_| invalid("Invalid webhook request."))?;
    let header = task["schedule"]["signature"]["header"].as_str();
    req["headers"] = expressions::redact_headers(&req["headers"], header);
    req["query"] = json!(expressions::redact_query(
        req["query"].as_str().unwrap_or_default()
    ));
    let (prompt, missing) = Expressions::new(&req, header).render(required(task, "prompt")?)?;
    tx.execute("UPDATE scheduled_task_webhook_deliveries SET rendered_prompt=substr(?,1,65536),missing_fields_json=? WHERE delivery_id=?",
        params![prompt,json!(missing).to_string(),key])?;
    Ok(prompt)
}

impl ScheduledTasks {
    pub async fn webhook(
        &self,
        hook_id: String,
        token: String,
        request: Request<Body>,
    ) -> Response {
        let (parts, body) = request.into_parts();
        let Some(ConnectInfo(peer)) = parts.extensions.get::<ConnectInfo<SocketAddr>>() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !matches!(
            classify_mobile_request(peer.ip(), &parts.headers, &OriginGuardConfig::default()),
            Ok(MobileRequestClass::Local)
        ) || parts.headers.contains_key("tailscale-funnel-request")
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        if !matches!(parts.method.as_str(), "GET" | "POST" | "PATCH" | "PUT") {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        if parts
            .headers
            .get("content-length")
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
            .is_some_and(|n| n > MAX_BYTES as u64)
        {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let raw = match to_bytes(body, MAX_BYTES).await {
            Ok(raw) => raw,
            Err(err) => {
                let status = if std::error::Error::source(&err)
                    .is_some_and(|e| e.to_string().contains("length limit exceeded"))
                {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                };
                return status.into_response();
            }
        };
        let mut headers = serde_json::Map::new();
        for name in parts.headers.keys() {
            let values = parts
                .headers
                .get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .collect::<Vec<_>>();
            headers.insert(name.to_string(), json!(values.join(", ")));
        }
        let request = json!({"method":parts.method.as_str(),"path":format!("/api/hooks/{}",store::encode_id(&hook_id)),
            "query":parts.uri.query().unwrap_or_default(),"headers":headers,"bodyText":String::from_utf8_lossy(&raw)});
        let sqlite = self.sqlite.clone();
        let result = tokio::task::spawn_blocking(move || {
            sqlite.submit_write_sized(raw.len(), move |db| {
                receive(db, &hook_id, &token, request, raw)
            })
        })
        .await;
        match result {
            Ok(Ok((StatusCode::ACCEPTED, id))) => {
                self.notify_changed();
                (StatusCode::ACCEPTED, Json(json!({"deliveryId":id}))).into_response()
            }
            Ok(Ok((status, _))) => status.into_response(),
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
}

fn verified(sig: &Value, secret: Option<&str>, headers: &Value, body: &[u8]) -> bool {
    let Some(secret) = secret.filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(name) = sig["header"].as_str() else {
        return false;
    };
    let Some(header) = headers[name.to_ascii_lowercase()].as_str().map(str::trim) else {
        return false;
    };
    let Some(prefix) = sig["prefix"].as_str() else {
        return false;
    };
    let Some((start, candidate)) = header.split_at_checked(prefix.len()) else {
        return false;
    };
    if !start.eq_ignore_ascii_case(prefix) {
        return false;
    }
    let tag = match sig["encoding"].as_str() {
        Some("hex")
            if candidate.len() == 64 && candidate.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            (0..64)
                .step_by(2)
                .map(|i| u8::from_str_radix(&candidate[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()
                .ok()
        }
        Some("base64") => STANDARD.decode(candidate).ok(),
        _ => None,
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    tag.is_some_and(|tag| mac.verify_slice(&tag).is_ok())
}

fn receive(
    db: &Connection,
    id: &str,
    token: &str,
    request: Value,
    raw: Bytes,
) -> Db<(StatusCode, String)> {
    let credentials=db.query_row("SELECT webhook_token,webhook_secret FROM scheduled_tasks WHERE task_id=? AND webhook_token IS NOT NULL",
        [id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional()?;
    let missing = || Ok((StatusCode::NOT_FOUND, String::new()));
    let Some((expected, secret)) = credentials else {
        return missing();
    };
    if expected.is_empty() || !constant_time_eq(&Sha256::digest(token), &Sha256::digest(expected)) {
        return missing();
    }
    let task = store::find(db, id, false)?.ok_or_else(|| invalid("Task no longer exists."))?;
    let schedule = &task["schedule"];
    if schedule["type"] != "webhook" {
        return missing();
    }
    let signature = &schedule["signature"];
    let delivery_id = format!("delivery:{}", random_hex(16));
    let (now, received): (i64, String) = db.query_row(
        "SELECT CAST(unixepoch('subsec')*1000 AS INTEGER),strftime('%Y-%m-%dT%H:%M:%fZ','now')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut signature_verified = false;
    let mut error = None;
    let signature_header = signature["header"].as_str();
    let (status, outcome, owner) = if task["enabled"] != true {
        (StatusCode::CONFLICT, "disabled", None)
    } else if !signature.is_null()
        && !verified(signature, secret.as_deref(), &request["headers"], &raw)
    {
        (StatusCode::FORBIDDEN, "rejected_signature", None)
    } else {
        signature_verified = !signature.is_null();
        let expressions = Expressions::new(&request, signature_header);
        if let Some((i, filter)) = schedule["filters"]
            .as_array()
            .and_then(|a| a.iter().enumerate().find(|(_, f)| !expressions.matches(f)))
        {
            error = Some(format!(
                "Filter {} ({}) did not match.",
                i + 1,
                filter["path"].as_str().unwrap_or_default()
            ));
            (StatusCode::ACCEPTED, "filtered", None)
        } else {
            let (outcome, owner) = enqueue(db, &task, &request, &expressions, &delivery_id, now)?;
            (
                if outcome == "rate_limited" {
                    StatusCode::TOO_MANY_REQUESTS
                } else {
                    StatusCode::ACCEPTED
                },
                outcome,
                owner,
            )
        }
    };
    let headers = expressions::redact_headers(&request["headers"], signature_header);
    let query = expressions::redact_query(request["query"].as_str().unwrap_or_default());
    let body = String::from_utf8_lossy(&raw[..raw.len().min(LOG_LIMIT)]);
    db.execute("INSERT INTO scheduled_task_webhook_deliveries
        (delivery_id,task_id,received_at,method,query,headers_json,body,body_bytes,body_truncated,outcome,
         signature_verified,missing_fields_json,rendered_prompt,error)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,'[]',NULL,?)",
        params![delivery_id,id,received,request["method"].as_str(),query,headers.to_string(),body,
            raw.len(),raw.len()>LOG_LIMIT,outcome,signature_verified,error])?;
    if let Some(owner) = owner {
        db.execute("UPDATE scheduled_task_webhook_deliveries SET method=?,query=?,headers_json=?,body=?,body_bytes=?,body_truncated=?
            WHERE task_id=? AND delivery_id=?",
            params![request["method"].as_str(),query,headers.to_string(),body,raw.len(),raw.len()>LOG_LIMIT,id,owner])?;
    }
    let (bucket, keep) = match outcome {
        "filtered" => ("outcome='filtered'", 20),
        "coalesced" | "duplicate" => ("outcome IN ('coalesced','duplicate')", 20),
        _ => ("outcome NOT IN ('coalesced','duplicate','filtered')", 50),
    };
    db.execute(
        &format!(
            "DELETE FROM scheduled_task_webhook_deliveries WHERE rowid IN
        (SELECT rowid FROM scheduled_task_webhook_deliveries WHERE task_id=? AND {bucket}
         ORDER BY received_at DESC,rowid DESC LIMIT -1 OFFSET ?)"
        ),
        params![id, keep],
    )?;
    Ok((status, delivery_id))
}

fn enqueue(
    db: &Connection,
    task: &Value,
    request: &Value,
    expressions: &Expressions<'_>,
    delivery: &str,
    now: i64,
) -> Db<(&'static str, Option<String>)> {
    let id = required(task, "id")?;
    let dedupe = &task["schedule"]["dedupe"];
    let replay = expressions.key(&dedupe["replayKey"]);
    if let Some(key) = &replay {
        db.execute(
            "DELETE FROM scheduled_task_webhook_replay_keys WHERE expires_at<=?",
            [now],
        )?;
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduled_task_webhook_replay_keys
             WHERE task_id=? AND replay_key=?)",
            params![id, key],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(("duplicate", None));
        }
    }
    let key = expressions.key(&dedupe["coalesceKey"]);
    let mut owner = None;
    if let Some(key) = &key {
        db.execute(
            "UPDATE scheduled_task_webhook_pending SET state='dispatching'
           WHERE task_id=? AND coalesce_key=? AND state='pending' AND due_at<=?",
            params![id, key, now],
        )?;
        owner = db
            .query_row(
                "SELECT delivery_id FROM scheduled_task_webhook_pending
            WHERE task_id=? AND coalesce_key=? AND state='pending'",
                params![id, key],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
    }
    let outcome = if let Some(owner) = owner.as_deref() {
        // The primary key remains the owner. Keep only the latest request's ID,
        // compacting older, unbounded arrays on their next coalesced delivery.
        db.execute("UPDATE scheduled_task_webhook_pending SET request_json=?,delivery_ids_json=json_array(?) WHERE delivery_id=?",
            params![request.to_string(),delivery,owner])?;
        "coalesced"
    } else {
        let pending:i64=db.query_row("SELECT count(*) FROM scheduled_task_webhook_pending WHERE task_id=? AND state IN ('pending','dispatching','running')",[id],|r|r.get(0))?;
        if pending >= QUEUE_LIMIT {
            return Ok(("rate_limited", None));
        }
        let delay = if key.is_some() {
            dedupe["coalesceWindowSeconds"]
                .as_i64()
                .unwrap_or(120)
                .clamp(10, 3600)
                * 1000
        } else {
            0
        };
        db.execute(
            "INSERT INTO scheduled_task_webhook_pending
            (delivery_id,task_id,coalesce_key,due_at,task_json,request_json,delivery_ids_json)
            VALUES (?1,?2,?3,?4,?5,?6,json_array(?1))",
            params![
                delivery,
                id,
                key.as_deref().unwrap_or(delivery),
                now + delay,
                task.to_string(),
                request.to_string()
            ],
        )?;
        "accepted"
    };
    if let Some(key) = replay {
        db.execute("INSERT INTO scheduled_task_webhook_replay_keys (task_id,replay_key,delivery_id,expires_at)
            VALUES(?,?,?,?)",params![id,key,owner.as_deref().unwrap_or(delivery),now+7*86_400_000])?;
    }
    Ok((outcome, owner))
}
