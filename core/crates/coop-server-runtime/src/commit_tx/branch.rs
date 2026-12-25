use crate::event_sink::{CommitCommandInput, command::reject};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{CommandEnvelope, OutboxDecision, OutboxEffectType};
use coop_sqlite::SqliteError;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};

#[path = "branch/handoff.rs"]
mod handoff;
#[path = "branch/handoff_budget.rs"]
pub(crate) mod handoff_budget;
#[path = "branch/transfer.rs"]
mod transfer;
pub(crate) use handoff::{
    prepare_handoff, provider_prompt, resolve_dispatch_switch, source_plan_active,
};

fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str, SqliteError> {
    v[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| reject(format!("missing {key}")))
}

fn thread(tx: &Transaction<'_>, tid: &str) -> Result<Value, SqliteError> {
    let raw = tx
        .query_row(
            "SELECT json_set(payload_json,'$.id',thread_id,'$.projectId',project_id,
        '$.providerInstanceId',COALESCE(provider_instance_id,default_provider),'$.title',title,
        '$.activeProviderThreadId',active_provider_thread_id,'$.runtimeMode',runtime_mode,
        '$.interactionMode',interaction_mode,'$.archivedAt',archived_at)
        FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL",
            [tid],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| reject("thread not found"))?;
    serde_json::from_str(&raw).map_err(reject)
}

fn emit(input: &mut CommitCommandInput, kind: &str, payload: Value, provider: &Value) {
    let item = kind == "turn-item.updated";
    let base = EventBase {
        id: format!("evt:{}:{}", input.command_id, input.events.len()),
        thread_id: input.aggregate_id.clone(),
        run_id: if item {
            payload["runId"].as_str().map(str::to_owned)
        } else {
            None
        },
        node_id: if item {
            payload["nodeId"].as_str().map(str::to_owned)
        } else {
            None
        },
        driver: None,
        provider_instance_id: provider.as_str().map(str::to_owned),
        raw_event_id: None,
        occurred_at: input.occurred_at.clone(),
    };
    input.events.push(OrchestrationDomainEvent {
        base,
        event_type: kind.into(),
        payload,
    });
}

fn effect(input: &mut CommitCommandInput, kind: OutboxEffectType, key: &str, mut payload: Value) {
    payload["type"] = json!(kind.as_str());
    input.effects.push(OutboxDecision {
        effect_id: format!("effect:{}:{}{key}", input.command_id, kind.as_str()),
        thread_id: input.aggregate_id.clone(),
        effect_type: kind,
        payload,
    });
}

pub(in crate::event_sink) fn apply(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
) -> Result<(), SqliteError> {
    let tid = cmd.thread_id.as_str();
    let f = Value::Object(cmd.command.fields.clone());
    let ty = cmd.command.command_type.as_str();
    if matches!(ty, "thread.fork" | "thread.merge_back") {
        return transfer::apply(tx, input, cmd, &f);
    }
    let mut t = thread(tx, tid)?;
    let provider = t["providerInstanceId"].clone();
    match ty {
        "thread.created.record" => record(tx, input, &f, &t)?,
        "thread.title.regeneration.complete" => {
            if t["titleRegeneration"]["requestId"] != required(&f, "requestId")? {
                emit(input, "thread.metadata-updated", t, &provider);
                return Ok(());
            }
            if let Some(title) = f["title"].as_str() {
                if t["title"] != title {
                    effect(
                        input,
                        OutboxEffectType::ProviderSessionApplyThreadTitle,
                        "",
                        json!({"title":title}),
                    );
                }
                t["title"] = json!(title);
                t["titleRenamed"] = json!(false);
            }
            if let Some(mut outcome) = f.get("outcome").cloned() {
                outcome["requestId"] = f["requestId"].clone();
                outcome["completedAt"] = json!(cmd.occurred_at);
                t["lastTitleRegeneration"] = outcome;
            }
            t["titleRegeneration"] = Value::Null;
            t["updatedAt"] = json!(cmd.occurred_at);
            emit(input, "thread.metadata-updated", t, &provider);
        }
        "provider.switch" | "thread.model-selection.set" => {
            if cmd.parent_read_only
                || t["tags"].as_array().is_some_and(|tags| {
                    tags.iter()
                        .any(|v| v == "coop:read-only" || v == "read-only")
                })
            {
                return Err(reject("read-only thread"));
            }
            let instance = required(&f["modelSelection"], "instanceId")?;
            required(&f["modelSelection"], "model")?;
            let changed = provider != instance;
            if changed && tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
                AND status IN ('pending','preparing','starting','running','waiting'))",[tid],|r|r.get::<_,bool>(0))? {
                return Err(reject("provider selection busy"));
            }
            t["providerInstanceId"] = json!(instance);
            t["modelSelection"] = f["modelSelection"].clone();
            t["updatedAt"] = json!(cmd.occurred_at);
            // Preserve `activeProviderThreadId` so the next `message.dispatch` detects
            // whether the source native session belongs to another provider and builds a handoff.
            let event_kind = if changed || ty == "provider.switch" {
                "thread.provider-switched"
            } else {
                "thread.model-selection-updated"
            };
            emit(input, event_kind, t, &json!(instance));
            if changed {
                detach(
                    tx,
                    input,
                    None,
                    Some(instance),
                    Some("Provider or model selection changed."),
                )?;
            }
        }
        "provider-session.detach" => detach(
            tx,
            input,
            Some(required(&f, "providerSessionId")?),
            None,
            f["reason"].as_str(),
        )?,
        _ => return Err(reject("invalid branch command")),
    }
    Ok(())
}

pub(in crate::event_sink) fn detach(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    id: Option<&str>,
    keep: Option<&str>,
    reason: Option<&str>,
) -> Result<(), SqliteError> {
    let mut stmt=tx.prepare("SELECT s.provider_session_id,COALESCE(s.driver,json_extract(s.payload_json,'$.driver')),
        COALESCE(s.provider_instance_id,json_extract(s.payload_json,'$.providerInstanceId'),s.provider)
        FROM orchestration_v2_projection_provider_sessions s
        WHERE (s.thread_id=?1 OR EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_session_bindings b
            WHERE b.provider_session_id=s.provider_session_id AND b.thread_id=?1))
        AND (?2 IS NULL OR s.provider_session_id=?2)
        AND (?2 IS NOT NULL OR s.status NOT IN ('stopped','error'))
        AND (?3 IS NULL OR COALESCE(s.provider_instance_id,json_extract(s.payload_json,'$.providerInstanceId'),s.provider)<>?3)
        ORDER BY s.provider_session_id")?;
    let mut rows = stmt.query((&input.aggregate_id, id, keep))?;
    let mut found = false;
    while let Some(row) = rows.next()? {
        let session: String = row.get(0)?;
        let driver: Option<String> = row.get(1)?;
        let provider: String = row.get(2)?;
        found = true;
        let mut event = json!({"providerSessionId":session,"detachedAt":input.occurred_at});
        let mut request = json!({"providerSessionId":session});
        if let Some(reason) = reason {
            event["reason"] = json!(reason);
            request["detail"] = json!(reason);
        }
        emit(input, "provider-session.detached", event, &json!(provider));
        if let Some(event) = input.events.last_mut() {
            event.base.driver = driver;
        }
        effect(
            input,
            OutboxEffectType::ProviderSessionDetach,
            &format!(":{session}"),
            request,
        );
    }
    if id.is_some() && !found {
        return Err(reject("session does not belong to thread"));
    }
    Ok(())
}

fn record(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    f: &Value,
    parent: &Value,
) -> Result<(), SqliteError> {
    let target = thread(tx, required(f, "targetThreadId")?)?;
    if parent["projectId"] != target["projectId"] {
        return Err(reject("target belongs to another project"));
    }
    if let Some(id)=f["targetRunId"].as_str() && !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2)",
        (target["id"].as_str(),id),|r|r.get::<_,bool>(0))? {return Err(reject("target run does not belong to target thread"));}
    let (run,turn,ordinal)=tx.query_row("SELECT r.payload_json,COALESCE(
        (SELECT provider_turn_id FROM orchestration_v2_projection_provider_turns
         WHERE thread_id=?1 AND run_attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
         ORDER BY ordinal DESC LIMIT 1),a.provider_turn_id),
        (SELECT COALESCE(MAX(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1)
        FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_nodes n
        ON n.thread_id=r.thread_id AND n.run_id=r.run_id AND n.node_id=json_extract(r.payload_json,'$.rootNodeId')
        LEFT JOIN orchestration_v2_projection_run_attempts a ON a.thread_id=r.thread_id AND a.run_id=r.run_id
        AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
        WHERE r.thread_id=?1 AND r.run_id=?2 AND n.node_id=?3",
        (&input.aggregate_id,required(f,"parentRunId")?,required(f,"parentNodeId")?),
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,i64>(2)?))).optional()?
        .ok_or_else(||reject("parent node is not the root of the specified run"))?;
    let run: Value = serde_json::from_str(&run).map_err(reject)?;
    let item_id = format!(
        "turn-item:created-thread:{}",
        super::delegation::encode(&input.command_id)
    );
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE turn_item_id=?1)",
        [&item_id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(reject("duplicate created-thread item"));
    }
    let item = json!({"id":item_id,"threadId":input.aggregate_id,
        "runId":f["parentRunId"],"nodeId":f["parentNodeId"],"providerThreadId":run["providerThreadId"],
        "providerTurnId":turn,"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"status":"completed",
        "title":target["title"],"startedAt":input.occurred_at,"completedAt":input.occurred_at,"updatedAt":input.occurred_at,
        "type":"thread_created","targetThreadId":target["id"],"targetRunId":f["targetRunId"],
        "targetProviderInstanceId":target["modelSelection"]["instanceId"],"targetModel":target["modelSelection"]["model"]});
    emit(input, "turn-item.updated", item, &run["providerInstanceId"]);
    Ok(())
}

pub(crate) fn project_branch(
    tx: &Transaction<'_>,
    ev: &OrchestrationDomainEvent,
) -> Result<(), SqliteError> {
    let p = &ev.payload;
    let tid = &ev.base.thread_id;
    match ev.event_type.as_str() {
        "thread.provider-switched" => {
            tx.execute("UPDATE orchestration_v2_projection_threads SET default_provider=?2, provider_instance_id=?2,
                active_provider_thread_id=?3, updated_at=?4,payload_json=?5 WHERE thread_id=?1",
                (tid,required(p,"providerInstanceId")?,p["activeProviderThreadId"].as_str(),&ev.base.occurred_at,p.to_string()))?;
        }
        "provider-session.detached" => {
            let session = required(p, "providerSessionId")?;
            tx.execute("DELETE FROM orchestration_v2_projection_provider_session_bindings WHERE thread_id=?1 AND provider_session_id=?2",(tid,session))?;
            tx.execute("UPDATE orchestration_v2_projection_provider_sessions SET thread_id=NULL WHERE thread_id=?1 AND provider_session_id=?2",(tid,session))?;
        }
        "context-handoff.updated" => {
            if required(p, "threadId")? != tid || !p["summaryText"].is_string() {
                return Err(reject("invalid handoff scope"));
            }
            tx.execute("INSERT INTO orchestration_v2_projection_context_handoffs
                (context_handoff_id,thread_id,target_run_id,to_provider_thread_id,strategy,status,updated_at,payload_json)
                VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
                ON CONFLICT(context_handoff_id) DO UPDATE SET
                status=excluded.status,updated_at=excluded.updated_at,payload_json=excluded.payload_json",
                (required(p,"id")?,tid,required(p,"targetRunId")?,required(p,"toProviderThreadId")?,
                required(p,"strategy")?, required(p,"status")?,required(p,"updatedAt")?,p.to_string()))?;
        }
        "context-transfer.created" => {
            tx.execute("INSERT INTO orchestration_v2_projection_context_transfers(context_transfer_id,
                source_thread_id,target_thread_id,target_run_id,type,status,source_provider,target_provider,
                updated_at,payload_json,source_provider_instance_id,target_provider_instance_id)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?7,?8)",
                (required(p,"id")?,required(p,"sourceThreadId")?,required(p,"targetThreadId")?,p["targetRunId"].as_str(),
                required(p,"type")?,required(p,"status")?,p["sourceProviderInstanceId"].as_str(),p["targetProviderInstanceId"].as_str(),
                required(p,"updatedAt")?,p.to_string()))?;
        }
        "context-transfer.updated" => {
            if tx.execute("UPDATE orchestration_v2_projection_context_transfers SET status=?3, target_run_id=?4,
                updated_at=?5,payload_json=?6,target_provider=?7,target_provider_instance_id=?7
                WHERE context_transfer_id=?1 AND target_thread_id=?2 AND source_thread_id=?8",
                (required(p,"id")?,tid,required(p,"status")?,p["targetRunId"].as_str(),required(p,"updatedAt")?,
                p.to_string(),p["targetProviderInstanceId"].as_str(),required(p,"sourceThreadId")?))?!=1{
                return Err(reject("missing target transfer"));
            }
        }
        _ => return Err(reject("invalid branch projection")),
    }
    Ok(())
}
