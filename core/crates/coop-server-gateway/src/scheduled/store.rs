//! Store task definitions, token rotation and webhook delivery history.
use super::*;
use rusqlite::Row;
use std::fmt::Write as _;

pub(super) fn encode_id(id: &str) -> String {
    let mut encoded = String::new();
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            encoded.push(char::from(b));
        } else {
            let _ = write!(encoded, "%{b:02X}");
        }
    }
    encoded
}

fn json_column(row: &Row<'_>, name: &str) -> rusqlite::Result<Value> {
    serde_json::from_str(&row.get::<_, String>(name)?).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            row.as_ref().column_index(name).unwrap_or(0),
            rusqlite::types::Type::Text,
            Box::new(err),
        )
    })
}

fn task(row: &Row<'_>, visible: bool) -> rusqlite::Result<Value> {
    let text = |name: &str| row.get::<_, Option<String>>(name);
    let id = row.get::<_, String>("task_id")?;
    let mut schedule = json_column(row, "schedule_json")?;
    if let Some(sig) = schedule.get_mut("signature").and_then(Value::as_object_mut) {
        sig.remove("secret");
        sig.remove("secretRef");
    }
    let mut task = json!({
        "id":id,"title":text("title")?,"prompt":text("prompt")?,"enabled":row.get::<_,bool>("enabled")?,
        "schedule":schedule,"projectId":text("project_id")?,"threadId":text("thread_id")?,
        "threadMode":text("thread_mode")?,"workspaceStrategy":json_column(row,"workspace_strategy_json")?,
        "modelSelection":json_column(row,"model_selection_json")?,"runtimeMode":text("runtime_mode")?,
        "interactionMode":text("interaction_mode")?,"createdBy":text("created_by")?,
        "creationSource":text("creation_source")?,"createdAt":text("created_at")?,"updatedAt":text("updated_at")?,
        "nextRunAt":text("next_run_at")?,"lastRunAt":text("last_run_at")?,"lastRunStatus":text("last_run_status")?,
        "lastRunError":text("last_run_error")?,"runCount":row.get::<_,i64>("run_count")?,
        "presetId":text("preset_id")?,"localEventKind":text("local_event_kind")?,
        "silentOnPass":row.get::<_,bool>("silent_on_pass")?,"idleDelaySeconds":row.get::<_,i64>("idle_delay_seconds")?
    });
    if visible
        && schedule["type"] == "webhook"
        && let Some(token) = text("webhook_token")?
    {
        task["webhook"] = json!({"path":format!("/api/hooks/{}/{token}",encode_id(&id)),"url":null,
            "hasSecret":row.get_ref("webhook_secret")?.data_type()!=rusqlite::types::Type::Null});
    }
    Ok(task)
}

pub(super) fn list(db: &Connection, visible: bool) -> Db<Value> {
    let mut stmt =
        db.prepare("SELECT * FROM scheduled_tasks ORDER BY created_at DESC, task_id ASC")?;
    let tasks = stmt
        .query_map([], |row| task(row, visible))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"tasks":tasks}))
}

pub(crate) fn find(db: &Connection, id: &str, visible: bool) -> Db<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT * FROM scheduled_tasks WHERE task_id=?",
            [id],
            |row| task(row, visible),
        )
        .optional()?)
}

pub(super) fn load(db: &Connection, id: &str) -> Db<Value> {
    find(db, id, true)?.ok_or_else(|| invalid("Scheduled task not found."))
}

pub(crate) fn mutate(db: &Connection, method: &str, input: &Value, settings: &Value) -> Db<Value> {
    let now: String = db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
        r.get(0)
    })?;
    if method == "scheduledTasks.upsert" {
        let id = upsert(db, input, &now, settings)?;
        return Ok(json!({"task":load(db,&id)?}));
    }
    let id = required(input, "id")?;
    let old = load(db, id)?;
    match method {
        "scheduledTasks.delete" => {
            for table in [
                "scheduled_task_webhook_deliveries",
                "scheduled_task_webhook_replay_keys",
                "scheduled_task_webhook_relay_deliveries",
                "scheduled_task_webhook_pending",
                "scheduled_tasks",
            ] {
                db.execute(&format!("DELETE FROM {table} WHERE task_id=?"), [id])?;
            }
            return Ok(json!({"id":id}));
        }
        "scheduledTasks.rotateWebhookToken" => {
            if old["schedule"]["type"] != "webhook" {
                return Err(invalid("Only webhook tasks have tokens."));
            }
            db.execute(
                "UPDATE scheduled_tasks SET webhook_token=?,updated_at=? WHERE task_id=?",
                params![random_b64url(32), now, id],
            )?;
        }
        "scheduledTasks.setEnabled" => {
            let enabled = input["enabled"]
                .as_bool()
                .ok_or_else(|| invalid("Invalid enabled flag."))?;
            if old["enabled"] != enabled {
                let next = schedule::next(db, &old["schedule"], &now, enabled)?;
                db.execute("UPDATE scheduled_tasks SET enabled=?,next_run_at=?,updated_at=? WHERE task_id=?",params![enabled,next,now,id])?;
            }
        }
        _ => return Err(invalid("Unknown scheduled task mutation.")),
    }
    Ok(json!({"task":load(db,id)?}))
}

fn upsert(db: &Connection, input: &Value, now: &str, settings: &Value) -> Db<String> {
    let id = if input.get("id").is_some() {
        required(input, "id")?.to_owned()
    } else if input.get("commandId").is_some() {
        format!("scheduled-task:{}", required(input, "commandId")?)
    } else {
        format!("scheduled-task:{}", random_hex(16))
    };
    let old = find(db, &id, false)?.unwrap_or(Value::Null);
    if input["requireExisting"] == true && old.is_null() {
        return Err(invalid("Scheduled task not found."));
    }
    let mut draft = input.clone();
    let resolved = presets::apply(&mut draft, settings, &old["presetId"])
        .map_err(|reason| invalid(&reason))?;
    let read_only = resolved.as_ref().is_some_and(|preset| preset.read_only);
    let input = &draft;
    let title = required(input, "title")?;
    let prompt = required(input, "prompt")?;
    let project = required(input, "projectId")?;
    let enabled = input["enabled"]
        .as_bool()
        .ok_or_else(|| invalid("Invalid enabled flag."))?;
    schedule::validate_input(input)?;
    let (schedule, token, secret) =
        schedule::normalize(db, &id, &input["schedule"], &old["schedule"])?;
    let next = if old["enabled"] == enabled && old["schedule"] == schedule {
        old["nextRunAt"].as_str().map(str::to_owned)
    } else {
        schedule::next(db, &schedule, now, enabled)?
    };
    let kept = |name: &str| input.get(name).unwrap_or(&old[name]);
    let mut mode = kept("threadMode").as_str().unwrap_or("new_thread");
    if input.get("threadMode").is_none() && mode == "new_thread" && input["threadId"].is_string() {
        mode = "continue";
    }
    let mut thread = input["threadId"].as_str().or(old["threadId"].as_str());
    if mode == "new_thread" || (old["projectId"] != project && thread == old["threadId"].as_str()) {
        thread = None;
    }
    if let Some(dest) = thread {
        let modes = resolved
            .as_ref()
            .map(|_| (&input["runtimeMode"], &input["interactionMode"]));
        presets::check_binding(db, dest, project, resolved.as_ref(), modes)?;
    }
    let preset = resolved.as_ref().map(|preset| preset.id.as_str());
    let event = if schedule["type"] == "local_event" {
        Some("git.commit")
    } else if old["schedule"]["type"] == "local_event" {
        input["localEventKind"].as_str()
    } else {
        kept("localEventKind").as_str()
    };
    let silent = input["silentOnPass"].as_bool().unwrap_or(
        preset.is_some() && preset == old["presetId"].as_str() && old["silentOnPass"] == true,
    );
    if !read_only && (silent || event.is_some()) {
        return Err(invalid(
            "Silent or local-event checks require a read-only preset.",
        ));
    }
    let idle = kept("idleDelaySeconds").as_i64().unwrap_or(60);
    db.execute("INSERT INTO scheduled_tasks
        (task_id,title,prompt,enabled,schedule_json,project_id,thread_id,thread_mode,workspace_strategy_json,
         model_selection_json,runtime_mode,interaction_mode,created_by,creation_source,created_at,updated_at,
         next_run_at,last_run_status,run_count,webhook_token,webhook_secret,preset_id,local_event_kind,silent_on_pass,idle_delay_seconds)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'never',0,?,?,?,?,?,?)
        ON CONFLICT(task_id) DO UPDATE SET
        title=excluded.title,prompt=excluded.prompt,enabled=excluded.enabled,schedule_json=excluded.schedule_json,
        project_id=excluded.project_id,thread_id=excluded.thread_id,thread_mode=excluded.thread_mode,
        workspace_strategy_json=excluded.workspace_strategy_json,model_selection_json=excluded.model_selection_json,
        runtime_mode=excluded.runtime_mode,interaction_mode=excluded.interaction_mode,creation_source=excluded.creation_source,
        updated_at=excluded.updated_at,next_run_at=excluded.next_run_at,webhook_token=excluded.webhook_token,
        webhook_secret=excluded.webhook_secret,preset_id=excluded.preset_id,local_event_kind=excluded.local_event_kind,
        silent_on_pass=excluded.silent_on_pass,idle_delay_seconds=excluded.idle_delay_seconds",
        params![id,title,prompt,enabled,schedule.to_string(),project,thread,mode,input["workspaceStrategy"].to_string(),
        input["modelSelection"].to_string(),input["runtimeMode"].as_str(),input["interactionMode"].as_str(),
        input["createdBy"].as_str().unwrap_or("user"),input["creationSource"].as_str().unwrap_or("web"),now,now,
        next,token,secret,preset,event,silent,idle])?;
    Ok(id)
}

pub(super) fn deliveries(db: &Connection, input: &Value, detail: bool) -> Db<Value> {
    let id = required(input, "id")?;
    let delivery = if detail {
        Some(required(input, "deliveryId")?)
    } else {
        None
    };
    let mut stmt=db.prepare("SELECT d.*, EXISTS(SELECT 1 FROM scheduled_task_webhook_pending p
          WHERE p.delivery_id=d.delivery_id AND p.state IN ('pending','dispatching')) AS pending_window
        FROM scheduled_task_webhook_deliveries d WHERE task_id=?1 AND (?2 IS NULL OR delivery_id=?2)
        AND (?3 OR outcome IN ('accepted','dispatch_failed','rejected_signature','disabled','rate_limited','expired'))
        ORDER BY received_at DESC,rowid DESC")?;
    let mut rows=stmt.query_map(params![id,delivery,input["acceptAnyOutcome"]==true],|row|{
        let headers=json_column(row,"headers_json")?;
        let text=|name:&str|row.get::<_,Option<String>>(name);
        let outcome=text("outcome")?;
        let mut entry=json!({"id":text("delivery_id")?,"taskId":id,"receivedAt":text("received_at")?,
            "method":text("method")?,"contentType":headers["content-type"],"bodyBytes":row.get::<_,i64>("body_bytes")?,
            "outcome":outcome,"signatureVerified":row.get::<_,bool>("signature_verified")?,
            "pendingWindow":outcome.as_deref()==Some("accepted") && row.get::<_,bool>("pending_window")?,
            "missingFields":json_column(row,"missing_fields_json")?,"error":text("error")?});
        if detail {
            entry["query"]=json!(text("query")?);
            entry["headers"]=headers;
            entry["body"]=json!(text("body")?);
            entry["bodyTruncated"]=json!(row.get::<_,bool>("body_truncated")?);
            entry["renderedPrompt"]=json!(text("rendered_prompt")?);
        }
        Ok(entry)
    })?;
    if detail {
        let delivery = rows
            .next()
            .transpose()?
            .ok_or_else(|| invalid("Webhook delivery not found."))?;
        Ok(json!({"delivery":delivery}))
    } else {
        Ok(json!({"deliveries":rows.collect::<Result<Vec<_>,_>>()?}))
    }
}
