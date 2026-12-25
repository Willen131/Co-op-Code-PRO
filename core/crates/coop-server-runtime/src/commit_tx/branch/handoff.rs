use super::*;
use super::handoff_budget::{
    HANDOFF_BYTE_CAP, SIDE_CHAT_BYTE_CAP, build_handoff_context, context_boundary_ordinal,
};
use coop_orchestrator::ThreadProjection;
use rusqlite::Connection;

#[derive(Debug, Clone)]
pub(crate) struct ProviderSwitchHint {
    pub context_boundary: i64,
    pub reused_target_pt: Option<String>,
    pub target_last_seen_ordinal: Option<i64>,
}

pub(crate) fn resolve_dispatch_switch(
    tx: &Transaction<'_>,
    cmd: &mut CommandEnvelope,
    state: &mut ThreadProjection,
    thread: &Value,
) -> Result<Option<ProviderSwitchHint>, SqliteError> {
    if !matches!(
        cmd.command.command_type.as_str(),
        "message.dispatch" | "queue.resume" | "queued-run.start"
    ) || !state.exists
    {
        return Ok(None);
    }
    let tid = cmd.thread_id.as_str();
    let fresh = cmd.command.fields.get("freshContext") == Some(&Value::Bool(true));
    let boundary = context_boundary_ordinal(tx, tid)?;
    let target_sel = cmd
        .command
        .fields
        .get("modelSelection")
        .or_else(|| thread.get("modelSelection"))
        .cloned()
        .unwrap_or(Value::Null);
    let target_instance = target_sel["instanceId"]
        .as_str()
        .or(state.thread.provider_instance_id.as_deref())
        .unwrap_or("codex")
        .to_owned();
    let active_pt_instance: Option<String> = if let Some(pt_id) =
        state.thread.active_provider_thread_id.as_deref()
    {
        tx.query_row(
            "SELECT provider_instance_id FROM orchestration_v2_projection_provider_threads \
             WHERE thread_id=?1 AND provider_thread_id=?2",
            (tid, pt_id),
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT provider_instance_id FROM orchestration_v2_projection_runs \
             WHERE thread_id=?1 AND ordinal>=?2 AND status NOT IN ('queued','rolled_back') \
             ORDER BY ordinal DESC LIMIT 1",
            (tid, boundary),
            |r| r.get(0),
        )
        .optional()?
    };
    if !fresh && let Some(prev_inst) = active_pt_instance.as_deref() {
        if prev_inst != target_instance {
            let existing: Option<(String, Option<i64>)> = tx
                .query_row(
                    "SELECT p.provider_thread_id, \
                            (SELECT MAX(r.ordinal) FROM orchestration_v2_projection_runs r \
                             WHERE r.thread_id=p.thread_id AND r.provider_thread_id=p.provider_thread_id \
                               AND r.ordinal>=?3 AND r.status IN ('completed','interrupted','failed')) \
                     FROM orchestration_v2_projection_provider_threads p \
                     WHERE p.thread_id=?1 AND p.provider_instance_id=?2 \
                       AND COALESCE(p.last_run_ordinal, 0) >= ?3 \
                       AND json_extract(p.payload_json,'$.nativeThreadRef.strength') = 'strong' \
                     ORDER BY p.last_run_ordinal DESC, p.updated_at DESC LIMIT 1",
                    (tid, &target_instance, boundary),
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            state.thread.provider_instance_id = Some(target_instance);
            if let Some((reused_pt, last_ord)) = existing {
                state.thread.active_provider_thread_id = Some(reused_pt.clone());
                return Ok(Some(ProviderSwitchHint {
                    context_boundary: boundary,
                    reused_target_pt: Some(reused_pt),
                    target_last_seen_ordinal: last_ord,
                }));
            }
            state.thread.active_provider_thread_id = None;
            return Ok(Some(ProviderSwitchHint {
                context_boundary: boundary,
                reused_target_pt: None,
                target_last_seen_ordinal: None,
            }));
        }
        if cmd.command.command_type == "message.dispatch"
            && !cmd.command.fields.contains_key("modelSwitch")
            && target_sel.is_object()
        {
            let prev_sel_raw: Option<String> = tx
                .query_row(
                    "SELECT json_extract(payload_json,'$.modelSelection') \
                     FROM orchestration_v2_projection_runs \
                     WHERE thread_id=?1 AND ordinal>=?2 AND status NOT IN ('queued','rolled_back') \
                     ORDER BY ordinal DESC LIMIT 1",
                    (tid, boundary),
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(raw) = prev_sel_raw
                && let Ok(prev_sel) = serde_json::from_str::<Value>(&raw)
                && prev_sel != target_sel
            {
                cmd.command
                    .fields
                    .insert("modelSwitch".into(), json!({ "from": prev_sel, "to": target_sel }));
            }
        }
    }
    Ok(None)
}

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
    let (strategy, header, cap) = if side {
        (
            "manual_context",
            "Side chat. The parent may still be working in this checkout. Answer the current question without repeating the parent task. Parent history follows.",
            SIDE_CHAT_BYTE_CAP,
        )
    } else if fork {
        (
            "full_thread_summary",
            "Prior conversation from the parent thread. Use this as background for the current request.",
            HANDOFF_BYTE_CAP,
        )
    } else {
        (
            "fork_delta_summary",
            "Conversation from the fork. Use this as background for the current request.",
            HANDOFF_BYTE_CAP,
        )
    };
    let boundary = context_boundary_ordinal(tx, &source)?;
    let built = build_handoff_context(tx, &source, boundary.max(1), upper, strategy, Some(header), cap)?;
    let (summary, first, providers) = match built {
        Some(b) => (b.summary_text, b.from_ordinal, b.from_provider_thread_ids),
        None => (header.to_owned(), upper.max(1), Vec::new()),
    };
    let handoff_id = format!("handoff:{}:{}", id, input.command_id);
    let now = &input.occurred_at;
    let handoff = json!({"id":handoff_id,"transferId":id,"threadId":tid,"targetRunId":run_id,
        "fromProviderThreadIds":providers,"toProviderThreadId":to,"coveredRunOrdinals":{"from":first.max(1),"to":upper.max(1)},
        "strategy":strategy,"status":"ready","summaryMessageId":null,"summaryText":summary,
        "createdByProviderInstanceId":null,"createdAt":now,"updatedAt":now});
    transfer["targetProviderInstanceId"] = provider.clone();
    transfer["targetRunId"] = json!(run_id);
    transfer["updatedAt"] = json!(now);
    transfer["error"] = Value::Null;
    transfer["resolution"] = json!({"strategy":if fork{"portable_context"}else{"fork_delta_context"},"contextHandoffId":handoff_id});
    input.events[idx].payload["contextHandoffId"] = json!(handoff_id);
    for e in &mut input.events {
        if e.event_type == "provider-thread.updated"
            && e.base.thread_id == tid
            && e.payload["id"] == to
        {
            e.payload["handoffIds"] = json!([handoff_id]);
        }
    }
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
    let Some(built) = build_handoff_context(tx, &tid, lower, upper, strategy, None, HANDOFF_BYTE_CAP)?
    else {
        return Ok(());
    };
    let mut models = Vec::new();
    let mut instances = Vec::new();
    let mut stmt = tx.prepare(
        "SELECT provider_instance_id, json_extract(payload_json,'$.modelSelection') \
         FROM orchestration_v2_projection_runs \
         WHERE thread_id=?1 AND ordinal BETWEEN ?2 AND ?3 AND status NOT IN ('queued','rolled_back') \
         ORDER BY ordinal DESC LIMIT 128",
    )?;
    for row in stmt.query_map((&tid, built.from_ordinal, upper), |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))
    })? {
        let (instance, model) = row?;
        if let Some(i) = instance && !instances.contains(&i) {
            instances.push(i);
        }
        if let Some(m) = model {
            let value: Value = serde_json::from_str(&m).map_err(reject)?;
            if !models.contains(&value) {
                models.push(value);
            }
        }
    }
    let id = format!("handoff:thread:{}", input.command_id);
    let transfer_id = format!("transfer:handoff:{}", input.command_id);
    let now = input.occurred_at.clone();
    let run_id = required(run, "id")?.to_owned();
    input.events[idx].payload["contextHandoffId"] = json!(id);
    for e in &mut input.events {
        if e.event_type == "provider-thread.updated" && e.payload["id"] == to {
            e.payload["handoffIds"] = json!([id]);
        }
    }
    let transfer = json!({
        "id": transfer_id, "type": "provider_handoff", "status": "consumed",
        "sourceThreadId": tid, "targetThreadId": tid, "targetRunId": run_id,
        "sourceProviderInstanceId": instances.first().cloned(),
        "targetProviderInstanceId": provider,
        "resolution": { "strategy": transfer_strategy, "contextHandoffId": id },
        "createdAt": now, "updatedAt": now, "consumedAt": now
    });
    let handoff = json!({
        "id": id, "transferId": transfer_id, "threadId": tid, "targetRunId": run_id,
        "fromProviderThreadIds": built.from_provider_thread_ids, "toProviderThreadId": to,
        "coveredRunOrdinals": { "from": built.from_ordinal.max(1), "to": built.to_ordinal.max(1) },
        "strategy": strategy, "status": "ready", "summaryMessageId": null,
        "summaryText": built.summary_text,
        "history": {
            "messages": built.selected_items,
            "coverage": built.coverage,
            "omittedItems": built.omitted_count,
            "omittedItemIds": built.omitted_item_ids
        },
        "delivery": null,
        "createdByProviderInstanceId": null, "createdAt": now, "updatedAt": now
    });
    emit(input, "context-transfer.created", transfer, provider);
    if let Some(ev) = input.events.last_mut() {
        ev.base.run_id = Some(run_id.clone());
    }
    emit(input, "context-handoff.updated", handoff, provider);
    if let Some(ev) = input.events.last_mut() {
        ev.base.run_id = Some(run_id.clone());
    }
    // Insert `handoff` TurnItem strictly BEFORE `user_message` so `<HandoffRow>` renders above it.
    let user_idx = input.events.iter().position(|e| {
        e.event_type == "turn-item.updated"
            && e.payload["runId"] == run["id"]
            && e.payload["type"] == "user_message"
    });
    let handoff_ordinal = if let Some(ui) = user_idx {
        let orig = input.events[ui].payload["ordinal"].as_i64().unwrap_or(0);
        input.events[ui].payload["ordinal"] = json!(orig.saturating_add(1));
        orig
    } else {
        0
    };
    let handoff_item = OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:handoff-item", input.command_id),
            thread_id: tid.clone(),
            run_id: Some(run_id),
            node_id: run["rootNodeId"].as_str().map(str::to_owned),
            driver: None,
            provider_instance_id: provider.as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: now.clone(),
        },
        event_type: "turn-item.updated".into(),
        payload: json!({
            "id": format!("item:{id}"), "threadId": tid, "runId": run["id"],
            "nodeId": run["rootNodeId"], "providerThreadId": to, "providerTurnId": null,
            "nativeItemRef": null, "parentItemId": null, "ordinal": handoff_ordinal,
            "status": "completed", "title": "Provider handoff",
            "startedAt": now, "completedAt": now, "updatedAt": now,
            "type": "handoff", "contextHandoffId": id,
            "fromProviderThreadIds": built.from_provider_thread_ids,
            "fromProviderInstanceIds": instances, "fromModelSelections": models,
            "toProviderThreadId": to, "toProviderInstanceId": provider,
            "toModel": run["modelSelection"]["model"], "strategy": strategy,
            "summary": built.summary_text
        }),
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
    let text = if let Some(reference) = run.get("sourcePlanRef") {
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
    Ok(format!("{summary}\n\nUser message:\n{text}"))
}
