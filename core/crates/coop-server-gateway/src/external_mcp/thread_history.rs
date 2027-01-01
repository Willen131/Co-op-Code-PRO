//! Bounded history queries used by coop_read_thread.
use super::*;
pub(super) fn query_messages(
    conn: &Connection,
    thread_id: &str,
    offset: u64,
    limit: u64,
) -> rusqlite::Result<(u64, Vec<Value>)> {
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_projection_messages WHERE thread_id = ?1",
        [thread_id],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT message_id, run_id, role, streaming, created_at, updated_at, payload_json
         FROM orchestration_v2_projection_messages
         WHERE thread_id = ?1 ORDER BY created_at ASC, rowid ASC LIMIT ?2 OFFSET ?3",
    )?;
    let out = stmt.query_map((thread_id, limit as i64, offset as i64), |r| {
        let payload = parse_json(&r.get::<_, String>(6)?);
        let (text, text_truncated) = truncate_utf8(payload["text"].as_str().unwrap_or(""), MAX_MESSAGE_TEXT_BYTES);
        let mut msg = json!({
            "id": r.get::<_, String>(0)?, "runId": r.get::<_, Option<String>>(1)?,
            "role": r.get::<_, String>(2)?, "streaming": r.get::<_, i64>(3)? != 0,
            "createdAt": r.get::<_, String>(4)?, "updatedAt": r.get::<_, String>(5)?, "text": text,
        });
        if text_truncated { msg["textTruncated"] = json!(true); }
        for k in ["createdBy", "creationSource"] {
            if let Some(v) = payload[k].as_str() { msg[k] = json!(v); }
        }
        let att_count = payload["attachments"].as_array().map_or(0, Vec::len);
        if att_count > 0 { msg["attachmentsCount"] = json!(att_count); }
        Ok(msg)
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((u64::try_from(total.max(0)).unwrap_or(0), out))
}

pub(super) fn query_recent_runs(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT run_id, ordinal, provider, provider_instance_id, status, requested_at, completed_at, payload_json
         FROM orchestration_v2_projection_runs
         WHERE thread_id = ?1 ORDER BY ordinal DESC, run_id DESC LIMIT 10",
    )?;
    let out = stmt
        .query_map([thread_id], |r| {
            let payload = parse_json(&r.get::<_, String>(7)?);
            let provider: String = r.get(2)?;
            let provider_id = r
                .get::<_, Option<String>>(3)?
                .or_else(|| payload["providerInstanceId"].as_str().map(str::to_owned))
                .unwrap_or(provider);
            Ok(json!({
                "id": r.get::<_, String>(0)?, "ordinal": r.get::<_, i64>(1)?,
                "status": r.get::<_, String>(4)?, "providerInstanceId": provider_id,
                "model": payload["modelSelection"]["model"], "requestedAt": r.get::<_, String>(5)?,
                "startedAt": payload["startedAt"], "completedAt": r.get::<_, Option<String>>(6)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

pub(super) fn query_recent_errors(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT turn_item_id, run_id, type, status, updated_at, payload_json
         FROM orchestration_v2_projection_turn_items
         WHERE thread_id = ?1
           AND (type = 'error' OR (type = 'system_notice' AND json_extract(payload_json, '$.level') = 'error'))
         ORDER BY ordinal DESC, turn_item_id DESC LIMIT 10",
    )?;
    let out = stmt.query_map([thread_id], |r| {
        let payload = parse_json(&r.get::<_, String>(5)?);
        let raw_msg = payload["failure"]["message"].as_str()
            .or_else(|| payload["message"].as_str())
            .or_else(|| payload["title"].as_str())
            .unwrap_or("");
        let mut row = json!({
            "id": r.get::<_, String>(0)?, "runId": r.get::<_, Option<String>>(1)?,
            "type": r.get::<_, String>(2)?, "status": r.get::<_, String>(3)?,
            "message": truncate_utf8(raw_msg, MAX_CARD_FIELD_BYTES).0, "updatedAt": r.get::<_, String>(4)?,
        });
        for k in ["class", "code"] {
            if let Some(c) = payload["failure"][k].as_str() { row[k] = json!(c); }
        }
        if let Some(b) = payload["failure"]["retryable"].as_bool() { row["retryable"] = json!(b); }
        Ok(row)
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

#[cfg(test)]
#[test]
fn compact_questions_keep_machine_values_and_defaults() {
    let value = "a".repeat(150);
    let questions = json!([
        {"id":"one","allowCustomAnswer":false,"initialAnswer":value,
         "options":[{"label":"A","value":value}]},
        {"id":"two","multiSelect":true,"initialAnswers":["b","c"],
         "allowCustomAnswerWithOptions":false,"minSelections":1,"maxSelections":2,
         "options":[{"label":"Custom","isOther":true}]}
    ]);
    let compact = compact_questions(&questions).unwrap_or_default();
    assert_eq!(compact[0]["options"][0]["value"], value);
    assert_eq!(compact[0]["initialAnswer"], value);
    assert_eq!(compact[0]["allowCustomAnswer"], false);
    assert_eq!(compact[1]["allowCustomAnswerWithOptions"], false);
    assert_eq!(compact[1]["minSelections"], 1);
    assert_eq!(compact[1]["maxSelections"], 2);
    assert_eq!(compact[1]["options"][0]["isOther"], true);
    assert_eq!(compact[1]["initialAnswers"], json!(["b","c"]));
}

fn compact_questions(raw: &Value) -> Option<Value> {
    let items = raw.as_array()?;
    let mut out = Vec::with_capacity(items.len().min(8));
    for q in items.iter().take(8) {
        let mut entry = json!({
            "id": q["id"],
            "header": truncate_utf8(q["header"].as_str().unwrap_or(""), 128).0,
            "question": truncate_utf8(q["question"].as_str().unwrap_or(""), 256).0,
        });
        for k in [
            "required", "multiSelect", "allowCustomAnswer", "allowCustomAnswerWithOptions",
            "pairedOptions", "requireOption", "customValuesByLine",
        ] {
            if let Some(b) = q[k].as_bool() {
                entry[k] = json!(b);
            }
        }
        for k in ["minSelections", "maxSelections", "minCustomLength", "maxCustomLength"] {
            if let Some(n) = q[k].as_u64() {
                entry[k] = json!(n);
            }
        }
        for k in ["customType", "customPattern", "additionalPattern"] {
            if let Some(s) = q[k].as_str().filter(|s| s.len() <= MAX_CARD_FIELD_BYTES) {
                entry[k] = json!(s);
            }
        }
        for k in ["minimum", "maximum"] {
            if q[k].is_number() {
                entry[k] = q[k].clone();
            }
        }
        if let Some(initial) = q["initialAnswer"].as_str()
            && initial.len() <= MAX_CARD_FIELD_BYTES
        {
            entry["initialAnswer"] = json!(initial);
        }
        if let Some(initial) = q["initialAnswers"].as_array()
            && initial.len() <= 8
            && initial.iter().all(Value::is_string)
            && q["initialAnswers"].to_string().len() <= MAX_CARD_FIELD_BYTES
        {
            entry["initialAnswers"] = q["initialAnswers"].clone();
        }
        if let Some(opts) = q["options"].as_array() {
            entry["options"] = Value::Array(opts.iter().take(8).filter_map(|o| {
                let mut opt = json!({"label": truncate_utf8(o["label"].as_str().unwrap_or(""), 128).0});
                // A shortened machine value could select another option.
                if let Some(v) = o["value"].as_str() {
                    if v.len() > MAX_CARD_FIELD_BYTES {
                        return None;
                    }
                    opt["value"] = json!(v);
                }
                if let Some(other) = o["isOther"].as_bool() { opt["isOther"] = json!(other); }
                if let Some(d) = o["description"].as_str() { opt["description"] = json!(truncate_utf8(d, 160).0); }
                Some(opt)
            }).collect());
        }
        out.push(entry);
    }
    Some(Value::Array(out))
}

pub(super) fn query_pending_prompts(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT runtime_request_id, node_id, kind, status, created_at, payload_json,
             (SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
              WHERE i.thread_id=q.thread_id AND i.node_id=q.node_id AND i.status='waiting'
                AND i.type IN ('approval_request','user_input_request')
                AND json_extract(i.payload_json,'$.requestId')=q.runtime_request_id
              ORDER BY i.ordinal DESC LIMIT 1)
         FROM orchestration_v2_projection_runtime_requests q
         WHERE thread_id = ?1 AND status = 'pending'
         ORDER BY created_at ASC, runtime_request_id ASC LIMIT 25",
    )?;
    let out = stmt
        .query_map([thread_id], |r| {
            let (req_id, node_id, kind): (String, String, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?);
            let payload = parse_json(&r.get::<_, String>(5)?);
            let mut card = json!({
                "requestId": req_id, "id": req_id, "nodeId": node_id, "kind": kind,
                "status": r.get::<_, String>(3)?, "isQuestion": kind == "user_input",
                "createdAt": r.get::<_, String>(4)?,
            });
            if let Some(cap) = payload
                .pointer("/responseCapability/type")
                .and_then(Value::as_str)
            {
                card["responseCapability"] = json!(cap);
            }
            if let Some(st) = payload
                .pointer("/parentReview/status")
                .and_then(Value::as_str)
            {
                card["parentReviewStatus"] = json!(st);
            }
            if let Some(raw) = r.get::<_, Option<String>>(6)? {
                let item = parse_json(&raw);
                for key in [
                    "title", "prompt", "reason", "command", "detail", "summary", "appName",
                ] {
                    if let Some(text) = item.get(key).and_then(Value::as_str) {
                        card[key] = json!(truncate_utf8(text, MAX_CARD_FIELD_BYTES).0);
                    }
                }
                if let Some(qs) = item.get("questions").and_then(compact_questions) {
                    card["questions"] = qs;
                }
                if let Some(opts) = item.get("options")
                    && opts.is_array()
                    && opts.to_string().len() <= MAX_CARD_FIELD_BYTES
                {
                    card["options"] = opts.clone();
                }
            }
            Ok(card)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

pub(super) fn query_checkpoints(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT checkpoint_id, scope_id, run_id, ordinal_within_scope, app_run_ordinal, status, captured_at, payload_json
         FROM orchestration_v2_projection_checkpoints
         WHERE thread_id = ?1 AND status = 'ready'
         ORDER BY COALESCE(app_run_ordinal, ordinal_within_scope) DESC, captured_at DESC, checkpoint_id DESC LIMIT 20",
    )?;
    let out = stmt
        .query_map([thread_id], |r| {
            let payload = parse_json(&r.get::<_, String>(7)?);
            let files = payload["files"].as_array();
            let sum_field = |k: &str| -> u64 {
                payload["filesTotal"][k].as_u64().unwrap_or_else(|| {
                    files
                        .into_iter()
                        .flatten()
                        .filter_map(|f| f[k].as_u64())
                        .sum()
                })
            };
            let files_count = payload["filesTotal"]["count"]
                .as_u64()
                .unwrap_or_else(|| files.map_or(0, |a| a.len() as u64));
            Ok(json!({
                "id": r.get::<_, String>(0)?, "scopeId": r.get::<_, String>(1)?,
                "runId": r.get::<_, Option<String>>(2)?, "ordinalWithinScope": r.get::<_, i64>(3)?,
                "appRunOrdinal": r.get::<_, Option<i64>>(4)?, "status": r.get::<_, String>(5)?,
                "capturedAt": r.get::<_, String>(6)?, "filesCount": files_count,
                "additions": sum_field("additions"), "deletions": sum_field("deletions"),
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

pub(super) fn search(ctx: &ExternalMcpContext, query: &str, limit: u64) -> ResultValue {
    let sqlite = ctx.shell.sqlite();
    let snapshot = crate::ws_rpc_shell_codec::build_projects_snapshot_from_sqlite(sqlite)
        .map_err(gateway_err)?;
    let projects: Vec<&str> = snapshot["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["archivedAt"].is_null())
        .filter_map(|p| {
            let id = p["id"].as_str()?;
            if ctx.state.desktop_mobile_token.is_some() || ctx.config.allowed_roots.is_empty() {
                let root = p["workspaceRoot"].as_str()?;
                tools_workspace::check_folder(ctx, root).ok()?.parent()?;
            } else {
                tools_workspace::project(ctx, &json!({"projectId":id}), false).ok()?;
            }
            Some(id)
        })
        .collect();
    // An empty projectIds list means unrestricted search in projection_sql_history.
    if projects.is_empty() {
        return Ok(json!({"threads":[],"truncated":false,"sequence":ctx.shell.current_sequence()}));
    }
    let result = crate::projection_sql_history::search_threads(
        sqlite,
        ctx.shell.current_sequence(),
        &json!({"query":query,"limit":limit,"projectIds":projects,"excludeArchived":true}),
    )
    .map_err(gateway_err)?;
    let mut threads = Vec::new();
    let mut truncated = result["truncated"] == true;
    let mut remaining = MAX_READ_BYTES - 128;
    for row in result["threads"].as_array().into_iter().flatten() {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let project = row["projectId"].as_str().unwrap_or_default();
        if !projects.contains(&project) || validate_thread(ctx, id, &json!({"thread":row})).is_err()
        {
            continue;
        }
        let entry = json!({"threadId":id,"projectId":row["projectId"],"title":row["title"],
            "status":row["status"],"updatedAt":row["updatedAt"]});
        let size = serde_json::to_vec(&entry)?.len() + 1;
        if size > remaining {
            truncated = true;
            break;
        }
        remaining -= size;
        threads.push(entry);
    }
    Ok(json!({"threads":threads,"truncated":truncated,"sequence":result["snapshotSequence"]}))
}
