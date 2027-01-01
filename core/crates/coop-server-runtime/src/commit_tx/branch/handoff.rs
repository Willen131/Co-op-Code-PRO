#[path = "handoff/pt_state.rs"]
mod pt_state;
#[path = "handoff/switch.rs"]
mod switch;
#[cfg(test)]
#[path = "handoff/tests.rs"]
mod tests;

use super::handoff_budget::{
    HANDOFF_BYTE_CAP, SIDE_CHAT_BYTE_CAP, build_handoff_context, context_boundary_ordinal,
    effective_handoff_byte_cap, lookup_target_context_window_tokens,
};
use super::*;
use rusqlite::Connection;

pub(crate) use switch::{ProviderSwitchHint, resolve_dispatch_switch};

pub(crate) fn prepare_handoff(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    target: &Value,
    switch_hint: Option<&ProviderSwitchHint>,
) -> Result<(), SqliteError> {
    let Some(mut idx) = input.events.iter().position(|e| {
        matches!(e.event_type.as_str(), "run.created" | "run.updated")
            && e.base.thread_id == input.aggregate_id
            && e.payload["status"] == "starting"
    }) else {
        return Ok(());
    };
    let tid = input.aggregate_id.clone();
    let run = input.events[idx].payload.clone();
    let instance = required(&run, "providerInstanceId")?;
    if target.is_object()
        && (switch_hint.is_some()
            || target["providerInstanceId"] != instance
            || target["modelSelection"] != run["modelSelection"])
    {
        let provider_changed = switch_hint.is_some() || target["providerInstanceId"] != instance;
        let mut updated = target.clone();
        updated["providerInstanceId"] = json!(instance);
        updated["modelSelection"] = run["modelSelection"].clone();
        updated["activeProviderThreadId"] = run["providerThreadId"].clone();
        updated["updatedAt"] = json!(input.occurred_at);
        let kind = if provider_changed {
            "thread.provider-switched"
        } else {
            "thread.model-selection-updated"
        };
        let insert_at = input
            .events
            .iter()
            .position(|e| e.event_type == "provider-thread.updated" && e.base.thread_id == tid)
            .unwrap_or(idx)
            .min(idx);
        input.events.insert(
            insert_at,
            OrchestrationDomainEvent {
                base: EventBase {
                    id: format!("evt:{}:switch:{}", input.command_id, input.events.len()),
                    thread_id: tid.clone(),
                    run_id: None,
                    node_id: None,
                    driver: None,
                    provider_instance_id: Some(instance.to_owned()),
                    raw_event_id: None,
                    occurred_at: input.occurred_at.clone(),
                },
                event_type: kind.into(),
                payload: updated,
            },
        );
        idx += 1;
        if provider_changed {
            super::detach(tx, input, None, Some(instance), Some("Provider changed"))?;
        }
    }
    let mut stmt = tx.prepare(
        "SELECT context_transfer_id,source_thread_id,type,payload_json
        FROM orchestration_v2_projection_context_transfers WHERE target_thread_id=?1
        AND status='pending' AND type IN ('fork','merge_back') AND target_run_id IS NULL LIMIT 2",
    )?;
    let mut rows = stmt.query([&tid])?;
    let Some(row) = rows.next()? else {
        return same_thread(tx, input, idx, &run, switch_hint);
    };
    let id: String = row.get(0)?;
    let source: String = row.get(1)?;
    let kind: String = row.get(2)?;
    let mut transfer: Value = serde_json::from_str(&row.get::<_, String>(3)?).map_err(reject)?;
    if rows.next()?.is_some()
        || transfer["targetThreadId"] != tid
        || transfer["sourceThreadId"] != source
        || transfer["sourcePoint"]["threadId"] != source
        || transfer["id"] != id
        || transfer["type"] != kind
        || transfer["status"] != "pending"
        || source == tid
    {
        return Err(reject("ambiguous or inconsistent pending context transfer"));
    }
    let source_thread = thread(tx, &source)?;
    let fork = kind == "fork";
    let (parent, child) = if fork {
        (&source_thread, target)
    } else {
        (target, &source_thread)
    };
    if child["lineage"]["relationshipToParent"] != "fork"
        || child["lineage"]["parentThreadId"] != parent["id"]
        || parent["projectId"] != child["projectId"]
    {
        return Err(reject("unrelated context transfer"));
    }
    let run = &input.events[idx].payload;
    let run_id = required(run, "id")?.to_owned();
    let provider = run["providerInstanceId"].clone();
    let to = required(run, "providerThreadId")?.to_owned();
    if run["threadId"] != tid || !run["contextHandoffId"].is_null() {
        return Err(reject("context target mismatch"));
    }
    let side = fork && child["lineage"]["sideChat"] == true;
    if fork && run["freshContext"] == true {
        transfer["status"] = json!("superseded");
        transfer["updatedAt"] = json!(input.occurred_at);
        super::transfer::sanitize_transfer_fields(&mut transfer, "user");
        emit(input, "context-transfer.updated", transfer, &provider);
        return Ok(());
    }
    let upper = if let Some(run) = transfer["sourcePoint"]["runId"].as_str() {
        tx.query_row("SELECT ordinal FROM orchestration_v2_projection_runs WHERE thread_id=?1
                AND run_id=?2 AND status IN ('completed','waiting','cancelled','interrupted','failed')",
            (&source,run),|r|r.get::<_,i64>(0)).optional()?.ok_or_else(||reject("source run unavailable"))?
    } else if side {
        tx.query_row(
            "SELECT coalesce(max(ordinal),1) FROM orchestration_v2_projection_runs
            WHERE thread_id=?1 AND status NOT IN ('rolled_back','queued')",
            [&source],
            |r| r.get::<_, i64>(0),
        )?
    } else {
        return Err(reject("missing context source run"));
    };
    let current_prompt_bytes = input
        .events
        .iter()
        .find(|e| {
            e.event_type == "turn-item.updated"
                && e.payload["runId"] == run["id"]
                && e.payload["type"] == "user_message"
        })
        .and_then(|e| e.payload["text"].as_str())
        .map_or(0, str::len);
    let target_window = lookup_target_context_window_tokens(tx, &tid, &to, run)?;
    let dyn_cap = effective_handoff_byte_cap(target_window, current_prompt_bytes);
    let (strategy, header, cap) = if side {
        (
            "manual_context",
            "Side chat. The parent may still be working in this checkout. Answer the current question without repeating the parent task. Parent history follows.",
            dyn_cap.min(SIDE_CHAT_BYTE_CAP),
        )
    } else if fork {
        (
            "full_thread_summary",
            "Prior conversation from the parent thread. Use this as background for the current request.",
            dyn_cap,
        )
    } else {
        (
            "fork_delta_summary",
            "Conversation from the fork. Use this as background for the current request.",
            dyn_cap,
        )
    };
    let boundary = context_boundary_ordinal(tx, &source)?;
    let built = build_handoff_context(tx, &source, boundary.max(1), upper, strategy, Some(header), cap)?;
    let (summary, first, providers) = match built {
        Some(b) => (b.summary_text, b.from_ordinal, b.sources.provider_threads),
        None => (header[..header.floor_char_boundary(cap.min(header.len()))].to_owned(), upper.max(1), Vec::new()),
    };
    let handoff_id = format!("handoff:{}:{}", id, input.command_id);
    let now = &input.occurred_at;
    let from_ord = first.max(1);
    let to_ord = upper.max(from_ord);
    let handoff = json!({"id":handoff_id,"transferId":id,"threadId":tid,"targetRunId":run_id,
        "fromProviderThreadIds":providers,"toProviderThreadId":to,"coveredRunOrdinals":{"from":from_ord,"to":to_ord},
        "strategy":strategy,"status":"ready","summaryMessageId":null,"summaryText":summary,
        "createdByProviderInstanceId":null,"createdAt":now,"updatedAt":now});
    transfer["targetProviderInstanceId"] = provider.clone();
    transfer["targetRunId"] = json!(run_id);
    transfer["updatedAt"] = json!(now);
    transfer["error"] = Value::Null;
    transfer["resolution"] = json!({"strategy":if fork{"portable_context"}else{"fork_delta_context"},"contextHandoffId":handoff_id});
    super::transfer::sanitize_transfer_fields(&mut transfer, "user");
    input.events[idx].payload["contextHandoffId"] = json!(handoff_id);
    pt_state::record_provider_thread_handoff(tx, input, &tid, &to, &handoff_id, &provider)?;
    let start = input.events.len();
    if fork {
        transfer["status"] = json!("resolved_portable");
        emit(
            input,
            "context-transfer.updated",
            transfer.clone(),
            &provider,
        );
    }
    emit(input, "context-handoff.updated", handoff, &provider);
    transfer["status"] = json!("consumed");
    transfer["consumedAt"] = json!(input.occurred_at);
    emit(input, "context-transfer.updated", transfer, &provider);
    for e in &mut input.events[start..] {
        e.base.run_id = Some(run_id.clone());
    }
    Ok(())
}

fn same_thread(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    idx: usize,
    run: &Value,
    switch_hint: Option<&ProviderSwitchHint>,
) -> Result<(), SqliteError> {
    if run["freshContext"] == true || !run["contextHandoffId"].is_null() {
        return Ok(());
    }
    let Some(hint) = switch_hint else {
        return Ok(());
    };
    let tid = input.aggregate_id.clone();
    let to = required(run, "providerThreadId")?;
    let provider = &run["providerInstanceId"];
    let upper: Option<i64> = tx.query_row(
        "SELECT max(ordinal) FROM orchestration_v2_projection_runs \
         WHERE thread_id=?1 AND status NOT IN ('queued','rolled_back') AND run_id<>?2",
        (&tid, run["id"].as_str()),
        |r| r.get(0),
    )?;
    let Some(upper) = upper else {
        return Ok(());
    };
    let (strategy, transfer_strategy, lower) = match (hint.reused_target_pt.as_deref(), hint.target_last_seen_ordinal) {
        (Some(_), Some(last_seen)) => (
            "delta_since_target_last_seen",
            "delta_context",
            last_seen.saturating_add(1).max(hint.context_boundary.max(1)),
        ),
        _ => (
            "full_thread_summary",
            "portable_context",
            hint.context_boundary.max(1),
        ),
    };
    if lower > upper {
        return Ok(());
    }
    let user_idx = input.events.iter().position(|e| {
        e.event_type == "turn-item.updated" && e.payload["runId"] == run["id"] && e.payload["type"] == "user_message"
    });
    let current_prompt_bytes = user_idx
        .and_then(|ui| input.events[ui].payload["text"].as_str())
        .map_or(0, str::len);
    let target_window = lookup_target_context_window_tokens(tx, &tid, to, run)?;
    let byte_cap = effective_handoff_byte_cap(target_window, current_prompt_bytes);
    let Some(built) = build_handoff_context(tx, &tid, lower, upper, strategy, None, byte_cap)?
    else {
        return Ok(());
    };
    if built.sources.latest_run.is_none() {
        return Ok(());
    }
    let from_pts = built.sources.provider_threads;
    let instances = built.sources.instances;
    let models = built.sources.models;
    let last_src_run = built.sources.latest_run;
    let last_src_pt = built.sources.latest_provider_thread;
    let mut source_point = json!({ "threadId": tid });
    if let Some(ref src_run) = last_src_run {
        source_point["runId"] = json!(src_run);
    }
    if let Some(ref src_pt) = last_src_pt
        && let Some(raw_ref) = tx
            .query_row(
                "SELECT json_extract(payload_json,'$.nativeThreadRef') \
                 FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 AND provider_thread_id=?2",
                (&tid, src_pt),
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
        && let Ok(parsed) = serde_json::from_str::<Value>(&raw_ref)
        && parsed["driver"].as_str().is_some_and(|s| !s.trim().is_empty())
        && matches!(parsed["strength"].as_str(), Some("strong" | "weak" | "none"))
    {
        source_point["providerThreadRef"] = parsed;
    }
    super::transfer::sanitize_source_point(&mut source_point, &tid);
    let created_by = super::transfer::normalize_actor(
        user_idx.and_then(|ui| input.events[ui].payload.get("createdBy")),
        &super::transfer::normalize_actor(Some(&json!(input.actor_kind)), "user"),
    );
    let id = format!("handoff:thread:{}", input.command_id);
    let transfer_id = format!("transfer:handoff:{}", input.command_id);
    let now = input.occurred_at.clone();
    let run_id = required(run, "id")?.to_owned();
    let from_ord = built.from_ordinal.max(1);
    let to_ord = built.to_ordinal.max(from_ord);
    input.events[idx].payload["contextHandoffId"] = json!(id);
    pt_state::record_provider_thread_handoff(tx, input, &tid, to, &id, provider)?;
    let history_messages: Vec<Value> = built.selected_items.into_iter().map(|mut item| {
        if let Some(obj) = item.as_object_mut() {
            obj.entry(String::from("threadId")).or_insert_with(|| json!(tid));
            obj.entry(String::from("providerThreadId")).or_insert(Value::Null);
            obj.entry(String::from("status")).or_insert_with(|| json!("completed"));
        }
        item
    }).collect();
    let transfer = json!({
        "id": transfer_id, "type": "provider_handoff", "status": "consumed",
        "sourceThreadId": tid, "targetThreadId": tid, "targetRunId": run_id,
        "sourcePoint": source_point, "basePoint": null,
        "sourceProviderInstanceId": built.sources.latest_instance,
        "targetProviderInstanceId": provider,
        "resolution": { "strategy": transfer_strategy, "contextHandoffId": id },
        "createdBy": created_by, "error": null,
        "createdAt": now, "updatedAt": now, "consumedAt": now
    });
    let handoff = json!({
        "id": id, "transferId": transfer_id, "threadId": tid, "targetRunId": run_id,
        "fromProviderThreadIds": from_pts, "toProviderThreadId": to,
        "coveredRunOrdinals": { "from": from_ord, "to": to_ord },
        "strategy": strategy, "status": "ready", "summaryMessageId": null,
        "summaryText": built.summary_text,
        "history": { "messages": history_messages, "coverage": built.coverage,
            "omittedItems": built.omitted_count, "omittedItemIds": built.omitted_item_ids },
        "createdByProviderInstanceId": null, "createdAt": now, "updatedAt": now
    });
    emit(input, "context-transfer.created", transfer, provider);
    if let Some(ev) = input.events.last_mut() { ev.base.run_id = Some(run_id.clone()); }
    emit(input, "context-handoff.updated", handoff, provider);
    if let Some(ev) = input.events.last_mut() { ev.base.run_id = Some(run_id.clone()); }
    // Insert `handoff` TurnItem strictly BEFORE `user_message` and clear duplicate `modelSwitch`.
    let handoff_ordinal = if let Some(ui) = user_idx {
        let orig = input.events[ui].payload["ordinal"].as_i64().unwrap_or(0);
        input.events[ui].payload["ordinal"] = json!(orig.saturating_add(1));
        if let Some(obj) = input.events[ui].payload.as_object_mut() { obj.remove("modelSwitch"); }
        orig
    } else {
        0
    };
    let mut handoff_payload = json!({
        "id": format!("item:{id}"), "threadId": tid, "runId": run["id"],
        "nodeId": run["rootNodeId"], "providerThreadId": to, "providerTurnId": null,
        "nativeItemRef": null, "parentItemId": null, "ordinal": handoff_ordinal,
        "status": "completed", "title": "Provider handoff",
        "startedAt": now, "completedAt": now, "updatedAt": now,
        "type": "handoff", "contextHandoffId": id, "fromProviderThreadIds": from_pts,
        "fromProviderInstanceIds": instances, "fromModelSelections": models,
        "toProviderThreadId": to, "toProviderInstanceId": provider,
        "strategy": strategy, "summary": built.summary_text
    });
    if let Some(to_model) = run["modelSelection"]["model"].as_str().filter(|s| !s.trim().is_empty()) {
        handoff_payload["toModel"] = json!(to_model);
    }
    let handoff_item = OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:handoff-item", input.command_id),
            thread_id: tid.clone(), run_id: Some(run_id),
            node_id: run["rootNodeId"].as_str().map(str::to_owned),
            driver: None, provider_instance_id: provider.as_str().map(str::to_owned),
            raw_event_id: None, occurred_at: now.clone(),
        },
        event_type: "turn-item.updated".into(),
        payload: handoff_payload,
    };
    if let Some(ui) = user_idx {
        input.events.insert(ui, handoff_item);
    } else {
        input.events.push(handoff_item);
    }
    Ok(())
}

pub(crate) fn source_plan_active(
    db: &Connection,
    tid: &str,
    reference: &Value,
) -> Result<(String, Option<String>, String, Value), SqliteError> {
    let row = db
        .query_row(
            "SELECT p.thread_id, p.run_id, p.node_id, p.payload_json \
             FROM orchestration_v2_projection_plans p \
             JOIN orchestration_v2_projection_threads src ON src.thread_id=p.thread_id \
             JOIN orchestration_v2_projection_threads dest ON dest.project_id=src.project_id AND dest.thread_id=?1 \
             WHERE src.deleted_at IS NULL AND dest.deleted_at IS NULL AND p.thread_id=?2 AND p.plan_id=?3 \
               AND p.kind='proposed_plan' AND p.status='active' \
               AND json_extract(p.payload_json,'$.id')=p.plan_id \
               AND json_type(p.payload_json,'$.markdown')='text'",
            (tid, required(reference, "threadId")?, required(reference, "planId")?),
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
        )
        .optional()?
        .ok_or_else(|| reject("active proposed plan not found in this project"))?;
    let payload: Value = serde_json::from_str(&row.3).map_err(reject)?;
    Ok((row.0, row.1, row.2, payload))
}

pub(crate) fn source_plan(db: &Connection, tid: &str, reference: &Value) -> Result<String, SqliteError> {
    db.query_row(
        "SELECT json_extract(p.payload_json,'$.markdown') \
         FROM orchestration_v2_projection_plans p \
         JOIN orchestration_v2_projection_threads src ON src.thread_id=p.thread_id \
         JOIN orchestration_v2_projection_threads dest ON dest.project_id=src.project_id AND dest.thread_id=?1 \
         WHERE src.deleted_at IS NULL AND dest.deleted_at IS NULL AND p.thread_id=?2 AND p.plan_id=?3 \
           AND p.kind='proposed_plan' AND p.status IN ('active','completed') \
           AND json_extract(p.payload_json,'$.id')=p.plan_id \
           AND json_type(p.payload_json,'$.markdown')='text'",
        (tid, required(reference, "threadId")?, required(reference, "planId")?),
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| reject("proposed plan not found in this project"))
}

pub(crate) fn provider_prompt(
    db: &Connection,
    tid: &str,
    run: &Value,
    text: &str,
) -> Result<String, SqliteError> {
    let text = if let Some(reference) = run.get("sourcePlanRef").filter(|r| !r.is_null()) {
        let plan = source_plan(db, tid, reference)?;
        format!("Proposed plan:\n{plan}\n\nUser message:\n{text}")
    } else {
        text.to_owned()
    };
    let Some(id) = run["contextHandoffId"].as_str() else {
        return Ok(text);
    };
    let summary = db
        .query_row(
            "SELECT json_extract(h.payload_json,'$.summaryText') \
             FROM orchestration_v2_projection_context_handoffs h \
             LEFT JOIN orchestration_v2_projection_context_transfers t \
               ON t.context_transfer_id=json_extract(h.payload_json,'$.transferId') \
               AND t.target_thread_id=h.thread_id AND t.target_run_id=h.target_run_id \
             WHERE h.thread_id=?1 AND h.target_run_id=?2 AND h.context_handoff_id=?3 AND h.to_provider_thread_id=?4 \
               AND h.status='ready' \
               AND ((json_type(h.payload_json,'$.transferId') IS NULL AND (h.context_handoff_id LIKE 'handoff:thread:%' OR h.context_handoff_id LIKE 'handoff:recovery:%')) \
                    OR (t.status='consumed' AND json_extract(t.payload_json,'$.resolution.contextHandoffId')=?3)) \
               AND length(CAST(json_extract(h.payload_json,'$.summaryText') AS BLOB))<=?5",
            (tid, required(run, "id")?, id, required(run, "providerThreadId")?, HANDOFF_BYTE_CAP + 4096),
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| reject("missing or mismatched handoff"))?;
    if summary.is_empty() { return Ok(text); }
    Ok(format!("{summary}\n\nUser message:\n{text}"))
}
