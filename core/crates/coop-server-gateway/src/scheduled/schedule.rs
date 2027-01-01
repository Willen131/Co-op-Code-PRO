//! Validate scheduled task configuration and calculate eligible runs.
use super::*;

pub(super) fn validate_input(input: &Value) -> Db<()> {
    let model = &input["modelSelection"];
    required(model, "model")?;
    if model.get("instanceId").is_some() {
        required(model, "instanceId")?;
    } else {
        required(model, "provider")?;
    }
    let workspace = &input["workspaceStrategy"];
    match required(workspace, "type")? {
        "root" => {}
        "worktree" => {
            required(workspace, "baseRef")?;
        }
        "existing_worktree" => {
            required(workspace, "worktreePath")?;
        }
        _ => return Err(invalid("Invalid workspace strategy.")),
    }
    for key in ["presetId", "threadId"] {
        if !input[key].is_null() {
            required(input, key)?;
        }
    }
    for key in ["silentOnPass", "requireExisting"] {
        if input.get(key).is_some_and(|v| !v.is_boolean()) {
            return Err(invalid("Invalid task flag."));
        }
    }
    if !matches!(
        required(input, "runtimeMode")?,
        "approval-required" | "auto-accept-edits" | "auto" | "full-access"
    ) || !matches!(required(input, "interactionMode")?, "default" | "plan")
        || input.get("threadMode").is_some_and(|v| {
            !matches!(
                v.as_str(),
                Some("continue" | "new_thread" | "fresh_session")
            )
        })
        || input
            .get("createdBy")
            .is_some_and(|v| !matches!(v.as_str(), Some("agent" | "user" | "system")))
        || input.get("creationSource").is_some_and(|v| {
            !matches!(
                v.as_str(),
                Some("web" | "mobile" | "mcp" | "provider" | "server")
            )
        })
        || input
            .get("idleDelaySeconds")
            .is_some_and(|v| !matches!(v.as_u64(), Some(0..=3600)))
        || (!input["localEventKind"].is_null() && input["localEventKind"] != "git.commit")
    {
        return Err(invalid("Invalid scheduled task options."));
    }
    Ok(())
}

type Schedule = (Value, Option<String>, Option<String>);

pub(super) fn normalize(db: &Connection, id: &str, s: &Value, old: &Value) -> Db<Schedule> {
    let schedule = match required(s, "type")? {
        "webhook" => return webhook(db, id, s, old),
        "interval" if matches!(s["everyMs"].as_i64(), Some(60_000..=9_007_199_254_740_991)) => {
            json!({"type":"interval","everyMs":s["everyMs"]})
        }
        "local_event" if s["event"] == "git.commit" => {
            json!({"type":"local_event","event":"git.commit"})
        }
        "fixed_time" => {
            let (hour, min) = required(s, "timeOfDay")?
                .split_once(':')
                .ok_or_else(|| invalid("Invalid time of day."))?;
            if !(1..=2).contains(&hour.len())
                || min.len() != 2
                || !hour.bytes().chain(min.bytes()).all(|c| c.is_ascii_digit())
                || !matches!(hour.parse::<u8>(), Ok(0..=23))
                || !matches!(min.parse::<u8>(), Ok(0..=59))
            {
                return Err(invalid("Invalid time of day."));
            }
            let mut result = json!({"type":"fixed_time","timeOfDay":format!("{hour:0>2}:{min}")});
            if let Some(days) = s.get("weekdays") {
                let days = days
                    .as_array()
                    .ok_or_else(|| invalid("Invalid weekdays."))?;
                if days.iter().any(|d| !matches!(d.as_i64(), Some(0..=6))) {
                    return Err(invalid("Invalid weekdays."));
                }
                result["weekdays"] = json!(days);
            }
            result
        }
        "once" => {
            let raw = required(s, "runAt")?;
            let valid_offset = raw.ends_with('Z')
                || raw.get(raw.len().saturating_sub(6)..).is_some_and(|v| {
                    v.starts_with(['+', '-']) && v.as_bytes().get(3) == Some(&b':')
                });
            if !valid_offset
                || raw.as_bytes().get(10) != Some(&b'T')
                || !matches!(
                    raw.get(11..13).and_then(|v| v.parse::<u8>().ok()),
                    Some(0..=23)
                )
            {
                return Err(invalid("Invalid runAt."));
            }
            let utc: Option<String> = db
                .query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ',?1)
                WHERE date(substr(?1,1,10),'+0 days')=substr(?1,1,10)",
                    [raw],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            json!({"type":"once","runAt":utc.filter(|s|s.len()==24).ok_or_else(||invalid("Invalid runAt."))?})
        }
        _ => return Err(invalid("Invalid task schedule.")),
    };
    Ok((schedule, None, None))
}

fn webhook(db: &Connection, id: &str, s: &Value, old: &Value) -> Db<Schedule> {
    let (token, mut secret): (Option<String>, Option<String>) = db
        .query_row(
            "SELECT webhook_token,webhook_secret FROM scheduled_tasks WHERE task_id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    let sig = &s["signature"];
    let signature = if sig.is_null() {
        secret = None;
        Value::Null
    } else {
        let header = required(sig, "header")?.to_ascii_lowercase();
        if header.parse::<axum::http::HeaderName>().is_err()
            || !matches!(required(sig, "encoding")?, "hex" | "base64")
            || !sig["prefix"].is_string()
        {
            return Err(invalid("Invalid webhook signature settings."));
        }
        if sig.get("secretRef").is_some() {
            return Err(invalid("Webhook secret references are unavailable."));
        }
        if sig.get("secret").is_some() {
            secret = Some(required(sig, "secret")?.to_owned())
        }
        if secret.is_none() {
            return Err(invalid("A webhook signature check needs a signing secret."));
        }
        json!({"header":header,"encoding":sig["encoding"],"prefix":sig["prefix"]})
    };
    let age = &s["maxDeliveryAgeMinutes"];
    if !age.is_null() && !matches!(age.as_u64(), Some(1..=1440)) {
        return Err(invalid("Invalid maximum delivery age."));
    }
    let mut schedule = json!({"type":"webhook","signature":signature,"maxDeliveryAgeMinutes":age});
    if let Some(filters) = s.get("filters").or_else(|| old.get("filters")) {
        let items = filters
            .as_array()
            .ok_or_else(|| invalid("Invalid webhook filters."))?;
        if items.len() > 16 || !items.iter().all(super::webhook::valid_filter) {
            return Err(invalid("Invalid webhook filters."));
        }
        if !items.is_empty() {
            schedule["filters"] = filters.clone();
        }
    }
    if let Some(dedupe) = s.get("dedupe").or_else(|| old.get("dedupe")) {
        if !dedupe.is_object()
            || dedupe
                .get("coalesceWindowSeconds")
                .is_some_and(|v| !matches!(v.as_u64(), Some(10..=3600)))
        {
            return Err(invalid("Invalid webhook deduplication window."));
        }
        for field in ["replayKey", "coalesceKey"] {
            if let Some(v) = dedupe.get(field)
                && !v.as_str().is_some_and(super::webhook::valid_template)
            {
                return Err(invalid("Invalid webhook deduplication key."));
            }
        }
        schedule["dedupe"] = dedupe.clone();
    }
    Ok((
        schedule,
        Some(token.unwrap_or_else(|| random_b64url(32))),
        secret,
    ))
}

pub(super) fn next(db: &Connection, s: &Value, now: &str, enabled: bool) -> Db<Option<String>> {
    if !enabled {
        return Ok(None);
    }
    let result: Option<String> = match required(s, "type")? {
        "webhook" | "local_event" => return Ok(None),
        "once" => Some(required(s, "runAt")?.to_owned()),
        "interval" => {
            let ms = s["everyMs"]
                .as_i64()
                .ok_or_else(|| invalid("Invalid interval."))?
                .max(60_000);
            db.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ',?,?)",
                params![now, format!("+{}.{:03} seconds", ms / 1000, ms % 1000)],
                |r| r.get(0),
            )?
        }
        "fixed_time" => {
            let time = required(s, "timeOfDay")?;
            let days = s["weekdays"].to_string();
            db.query_row("WITH RECURSIVE offsets(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM offsets WHERE i<7),
                dates(day) AS (SELECT date(?1,'localtime','+'||i||' days') FROM offsets)
                SELECT min(strftime('%Y-%m-%dT%H:%M:%fZ',day||'T'||?2||':00','utc')) FROM dates
                WHERE strftime('%Y-%m-%dT%H:%M:%fZ',day||'T'||?2||':00','utc')>?1
                AND (json_array_length(?3)=0 OR CAST(strftime('%w',day) AS INTEGER) IN (SELECT value FROM json_each(?3)))",
                params![now,format!("{time:0>5}"),days],|r|r.get(0))?
        }
        _ => return Err(invalid("Unsupported schedule.")),
    };
    result
        .filter(|date| date.as_str() > now)
        .map(Some)
        .ok_or_else(|| invalid("Scheduled run must be in the future."))
}
