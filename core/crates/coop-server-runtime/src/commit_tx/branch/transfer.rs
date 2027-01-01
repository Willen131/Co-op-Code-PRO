use super::*;

pub(super) fn normalize_actor(value: Option<&Value>, fallback: &str) -> String {
    value
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "user" | "agent" | "system"))
        .unwrap_or(fallback)
        .to_owned()
}

pub(super) fn sanitize_source_point(point: &mut Value, fallback_thread: &str) {
    let Some(obj) = point.as_object_mut() else {
        *point = json!({ "threadId": fallback_thread });
        return;
    };
    if obj.get("threadId").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) {
        obj.insert("threadId".into(), json!(fallback_thread));
    }
    for key in ["runId", "checkpointId", "turnItemId"] {
        if obj.get(key).is_some_and(|v| v.as_str().is_none_or(|s| s.trim().is_empty())) {
            obj.remove(key);
        }
    }
    for key in ["providerThreadRef", "providerTurnRef"] {
        if let Some(ref_obj) = obj.get_mut(key).and_then(Value::as_object_mut) {
            for opt in ["fingerprint", "ordinal"] {
                if ref_obj.get(opt).is_some_and(Value::is_null) {
                    ref_obj.remove(opt);
                }
            }
        } else {
            obj.remove(key);
        }
    }
}

pub(super) fn sanitize_transfer_fields(transfer: &mut Value, fallback_actor: &str) {
    let Some(obj) = transfer.as_object_mut() else {
        return;
    };
    let fallback_tid = obj
        .get("sourceThreadId")
        .and_then(Value::as_str)
        .or_else(|| obj.get("targetThreadId").and_then(Value::as_str))
        .unwrap_or("thread-recovered")
        .to_owned();
    let mut point = obj.remove("sourcePoint").unwrap_or(Value::Null);
    sanitize_source_point(&mut point, &fallback_tid);
    obj.insert("sourcePoint".into(), point);
    match obj.get_mut("basePoint") {
        Some(v) if v.is_object() => sanitize_source_point(v, &fallback_tid),
        _ => {
            obj.insert("basePoint".into(), Value::Null);
        }
    }
    let actor = normalize_actor(obj.get("createdBy"), fallback_actor);
    obj.insert("createdBy".into(), json!(actor));
    if !obj.get("error").is_some_and(Value::is_string) {
        obj.insert("error".into(), Value::Null);
    }
    if obj.get("sourceTokenUsage").is_some_and(|v| !v.is_object()) {
        obj.remove("sourceTokenUsage");
    }
}

fn source_run(
    tx: &Transaction<'_>,
    source: &str,
    point: &Value,
) -> Result<Option<Value>, SqliteError> {
    let kind = required(point, "type")?;
    let run_id = match kind {
        "latest_stable" => None,
        "run" => Some(required(point, "runId")?.to_owned()),
        "checkpoint" => Some(
            tx.query_row(
                "SELECT run_id FROM orchestration_v2_projection_checkpoints
            WHERE thread_id=?1 AND checkpoint_id=?2",
                (source, required(point, "checkpointId")?),
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .ok_or_else(|| reject("unknown source checkpoint"))?,
        ),
        _ => return Err(reject("invalid source point")),
    };
    let raw=tx.query_row("SELECT json_set(payload_json,'$.id',run_id,'$.status',status,
        '$.providerInstanceId',COALESCE(provider_instance_id,json_extract(payload_json,'$.providerInstanceId'),provider))
        FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND
        ((?2 IS NULL AND status='completed' AND json_extract(payload_json,'$.checkpointId') IS NOT NULL)
        OR run_id=?2) ORDER BY ordinal DESC LIMIT 1",
        (source,run_id),|r|r.get::<_,String>(0)).optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(reject))
        .transpose()
}

fn source_point(
    tx: &Transaction<'_>,
    source: &str,
    run: &Value,
) -> Result<(Value, bool, Value), SqliteError> {
    let mut point = json!({"threadId":source});
    if run.is_null() {
        return Ok((point, false, Value::Null));
    }
    if let Some(rid) = run["id"].as_str().filter(|s| !s.trim().is_empty()) {
        point["runId"] = json!(rid);
    }
    if let Some(cid) = run["checkpointId"].as_str().filter(|s| !s.trim().is_empty()) {
        point["checkpointId"] = json!(cid);
    }
    let native=tx.query_row("SELECT json_extract(payload_json,'$.nativeThreadRef') FROM orchestration_v2_projection_provider_threads
        WHERE thread_id=?1 AND provider_thread_id=?2",(source,run["providerThreadId"].as_str()),|r|r.get::<_,Option<String>>(0)).optional()?;
    let has_thread = native.is_some();
    if let Some(reference) = native.flatten() {
        let parsed: Value = serde_json::from_str(&reference).map_err(reject)?;
        if parsed.is_object() {
            point["providerThreadRef"] = parsed;
        }
    }
    let turn = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_turns
        WHERE thread_id=?1 AND (run_attempt_id=?2 OR provider_turn_id=(SELECT provider_turn_id FROM
        orchestration_v2_projection_run_attempts WHERE thread_id=?1 AND attempt_id=?2))
        ORDER BY (run_attempt_id=?2) DESC,ordinal DESC LIMIT 1",
            (source, run["activeAttemptId"].as_str()),
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let mut usage = Value::Null;
    if let Some(raw) = turn {
        let turn: Value = serde_json::from_str(&raw).map_err(reject)?;
        if turn["nativeTurnRef"].is_object() {
            point["providerTurnRef"] = turn["nativeTurnRef"].clone();
        }
        if matches!(run["status"].as_str(), Some("completed" | "waiting"))
            && point["providerThreadRef"]["strength"] == "strong"
            && turn["tokenUsage"].is_object()
        {
            usage = turn["tokenUsage"].clone();
        }
    }
    sanitize_source_point(&mut point, source);
    Ok((point, has_thread, usage))
}

fn make_fork(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    mut t: Value,
    f: &Value,
    run: &Value,
) -> Result<(), SqliteError> {
    let source = required(f, "sourceThreadId")?;
    let target = required(f, "targetThreadId")?;
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1)
        OR EXISTS(SELECT 1 FROM orchestration_v2_deleted_thread_ids WHERE thread_id=?1)",
        [target],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(reject("target thread already exists or was deleted"));
    }
    let side = f["sideChat"] == true;
    if side {
        if t["lineage"]["sideChat"] == true
            || t["lineage"]["relationshipToParent"] == "subagent"
            || !t["delegatedFrom"].is_null()
        {
            return Err(reject("side chats and subagents cannot start side chats"));
        }
        if t["worktreePath"].is_null() && tx.query_row("SELECT coalesce((SELECT
            status IN ('preparing','failed','interrupted') AND json_extract(payload_json,'$.workspacePreparation.type')='worktree'
            FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status<>'queued'
            AND NOT (status='cancelled' AND json_extract(payload_json,'$.startedAt') IS NULL)
            ORDER BY completed_at IS NULL DESC,completed_at DESC,ordinal DESC LIMIT 1),0)",[source],|r|r.get::<_,bool>(0))?{
            return Err(reject("side chat cannot start before the worktree exists"));
        }
    }
    if !(matches!(
        run["status"].as_str(),
        Some("completed" | "waiting" | "interrupted" | "failed" | "cancelled")
    ) || (run.is_null() && side && f["sourcePoint"]["type"] == "latest_stable"))
    {
        return Err(reject("no forkable source run"));
    }
    if let Some(obj) = t.as_object_mut() {
        obj.remove("delegatedFrom");
    }
    if let Some(links) = t.get_mut("pullRequests").and_then(Value::as_array_mut) {
        for link in links {
            if let Some(obj) = link.as_object_mut() {
                obj.remove("watch");
            }
        }
    }
    for key in [
        "titleRegeneration",
        "activeProviderThreadId",
        "archivedAt",
        "settledOverride",
        "settledAt",
        "snoozedUntil",
        "snoozedAt",
        "lastSnoozeWakeAt",
        "pinnedAt",
        "pinOrderKey",
        "activeOrderKey",
        "autoSettleDisabledAt",
        "guestShare",
        "lastVisitedAt",
        "opens",
        "deletedAt",
    ] {
        t[key] = Value::Null;
    }
    t["id"] = json!(target);
    t["createdBy"] = json!(normalize_actor(f.get("createdBy"), "user"));
    t["creationSource"] = f["creationSource"].clone();
    t["title"] = f
        .get("title")
        .cloned()
        .unwrap_or_else(|| json!(format!("{} fork", t["title"].as_str().unwrap_or_default())));
    t["titleRenamed"] = json!(false);
    t["lineage"] = json!({"parentThreadId":source,"relationshipToParent":"fork","rootThreadId":t["lineage"]["rootThreadId"].as_str().unwrap_or(source)});
    if side {
        t["lineage"]["sideChat"] = json!(true);
    }
    t["forkedFrom"] = if run.is_null() {
        Value::Null
    } else {
        json!({"type":"run","threadId":source,"runId":run["id"]})
    };
    t["createdAt"] = json!(input.occurred_at);
    t["updatedAt"] = json!(input.occurred_at);
    let provider = t["providerInstanceId"].clone();
    emit(input, "thread.created", t, &provider);
    Ok(())
}

fn merge(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    t: &Value,
    run: &Value,
    transfer: &mut Value,
) -> Result<(), SqliteError> {
    let target = required(transfer, "targetThreadId")?.to_owned();
    let source = required(transfer, "sourceThreadId")?.to_owned();
    let parent = thread(tx, &target)?;
    if t["lineage"]["parentThreadId"] != target || t["lineage"]["relationshipToParent"] != "fork" {
        return Err(reject("source is not a direct fork of target"));
    }
    if !matches!(run["status"].as_str(), Some("completed" | "waiting")) {
        return Err(reject("merge requires a provider-finished source run"));
    }
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
        AND status IN ('pending','preparing','starting','running','waiting','queued'))",
        [&target],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(reject("merge target has active or queued work"));
    }
    let base=tx.query_row("SELECT json_extract(payload_json,'$.sourcePoint') FROM orchestration_v2_projection_context_transfers
        WHERE target_thread_id=?1 AND source_thread_id=?2 AND type='fork' ORDER BY rowid DESC LIMIT 1",
        (&source,&target),|r|r.get::<_,String>(0)).optional()?.ok_or_else(||reject("missing fork transfer"))?;
    let mut base_point: Value = serde_json::from_str(&base).map_err(reject)?;
    sanitize_source_point(&mut base_point, &target);
    transfer["basePoint"] = base_point;
    transfer["targetProviderInstanceId"] = parent["modelSelection"]["instanceId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| parent["providerInstanceId"].as_str().filter(|s| !s.trim().is_empty()))
        .map_or(Value::Null, |s| json!(s));
    let mut stmt = tx.prepare(
        "SELECT source_thread_id,payload_json FROM orchestration_v2_projection_context_transfers
        WHERE target_thread_id=?1 AND status='pending' AND type='merge_back' ORDER BY rowid",
    )?;
    let mut rows = stmt.query([&target])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(0)? != source {
            return Err(reject("another fork already has a pending merge"));
        }
        let mut previous: Value =
            serde_json::from_str(&row.get::<_, String>(1)?).map_err(reject)?;
        previous["status"] = json!("superseded");
        previous["updatedAt"] = json!(input.occurred_at);
        previous["error"] = json!(format!(
            "Superseded by merge-back transfer {}.",
            required(transfer, "id")?
        ));
        sanitize_transfer_fields(&mut previous, "user");
        emit(
            input,
            "context-transfer.updated",
            previous,
            &run["providerInstanceId"],
        );
    }
    Ok(())
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    f: &Value,
) -> Result<(), SqliteError> {
    let source = required(f, "sourceThreadId")?;
    let target = required(f, "targetThreadId")?;
    if source == target || target != cmd.thread_id {
        return Err(reject("invalid source or target thread"));
    }
    if let Some(created) = f.get("createdAt").and_then(Value::as_str) {
        if !created.contains('T')
            || !tx.query_row("SELECT julianday(?1) IS NOT NULL", [created], |r| {
                r.get::<_, bool>(0)
            })?
        {
            return Err(reject("invalid createdAt"));
        }
        input.occurred_at = created.to_owned();
    }
    let t = thread(tx, source)?;
    if let Some(ceiling) = cmd.max_runtime_mode_ceiling {
        let mode: coop_primitives::RuntimeMode =
            serde_json::from_value(t["runtimeMode"].clone()).map_err(reject)?;
        if mode.clamp_ceiling(ceiling) != mode {
            return Err(reject("source exceeds caller mode"));
        }
    }
    let run = source_run(tx, source, &f["sourcePoint"])?.unwrap_or(Value::Null);
    let (point, has_thread, usage) = source_point(tx, source, &run)?;
    let fork = cmd.command.command_type == "thread.fork";
    let provider = run
        .get("providerInstanceId")
        .unwrap_or(&t["providerInstanceId"])
        .clone();
    let error = if fork && point["providerThreadRef"]["strength"] != "strong" {
        Some("Source provider thread does not expose a strong native thread ref.")
    } else if !fork && !has_thread {
        Some("Source merge-back run has no provider thread.")
    } else {
        None
    };
    let created_by = normalize_actor(f.get("createdBy"), "user");
    let mut transfer = json!({"id":format!("transfer:{}",cmd.command_id),"type":if fork{"fork"}else{"merge_back"},
        "sourceThreadId":source,"targetThreadId":target,"sourcePoint":point,"basePoint":null,
        "sourceProviderInstanceId":provider,"targetProviderInstanceId":null,"targetRunId":null,"status":"pending",
        "resolution":null,"createdBy":created_by,"error":error,"createdAt":input.occurred_at,
        "updatedAt":input.occurred_at,"consumedAt":null});
    if fork {
        make_fork(tx, input, t, f, &run)?;
        if usage.is_object() {
            transfer["sourceTokenUsage"] = usage;
        }
    } else {
        merge(tx, input, &t, &run, &mut transfer)?;
    }
    sanitize_transfer_fields(&mut transfer, "user");
    emit(input, "context-transfer.created", transfer, &provider);
    Ok(())
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
