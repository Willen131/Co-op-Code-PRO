//! Resolve guest messages and delegated completion notifications against the current projection.
use super::CommitCommandInput;
use crate::event_sink::command::reject;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{CommandEnvelope,OutboxDecision,OutboxEffectType};
use coop_sqlite::SqliteError;
use rusqlite::{Connection,OptionalExtension};
use serde_json::{Value,json};
use std::collections::HashSet;

fn emit(input:&mut CommitCommandInput, kind:&str, payload:Value) {
    let run = if kind=="run.updated" { &payload["id"] } else { &payload["runId"] };
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id:format!("evt:{}:{}", input.command_id, input.events.len()),
            thread_id:input.aggregate_id.clone(),
            run_id:run.as_str().map(str::to_owned),
            node_id:if kind=="subagent.updated" { payload["id"].as_str().map(str::to_owned) } else {None},
            occurred_at:input.occurred_at.clone(),
            driver:payload["driver"].as_str().map(str::to_owned),
            provider_instance_id:payload["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id:None,
        },
        event_type:kind.into(),payload,
    });
}

fn attachments(share:&Value,pending:bool)->impl Iterator<Item=&str> {
    share["messages"].as_array().into_iter().flatten()
        .filter(move |m|if pending {m["status"]=="pending"} else {m["status"]!="dismissed"})
        .flat_map(|m|m["attachments"].as_array().into_iter().flatten())
        .filter_map(|a|a["id"].as_str())
}

pub(crate) fn guest(input:&mut CommitCommandInput,cmd:&CommandEnvelope,thread:&Value)->Result<(),SqliteError>{
    let mut next=thread.clone();
    let share=&thread["guestShare"];
    if cmd.command.command_type=="thread.guest-share.close" {
        if share.is_null() {return Ok(());}
        next["guestShare"]=Value::Null;
    } else {
        let messages=next["guestShare"]["messages"].as_array_mut().ok_or_else(||reject("no guest share"))?;
        let id=&cmd.command.fields["guestMessageId"];
        let message=messages.iter_mut().find(|m|m["id"]==*id && m["status"]=="pending")
            .ok_or_else(||reject("guest message is not pending"))?;
        message["status"]=json!("dismissed");
        let mut drop_count=messages.iter().filter(|m|m["status"]!="pending").count().saturating_sub(20);
        messages.retain(|m|{
            if m["status"]=="pending" || drop_count==0 {return true;}
            drop_count-=1;
            false
        });
    }
    let kept:HashSet<_>=attachments(&next["guestShare"],false).collect();
    let released:Vec<_>=attachments(share,true).filter(|id|!kept.contains(id)).collect();
    if !released.is_empty(){
        input.effects.push(OutboxDecision{
            effect_id:format!("effect:{}:guest-attachment.cleanup",cmd.command_id),
            thread_id:cmd.thread_id.clone(),effect_type:OutboxEffectType::AttachmentCleanup,
            payload:json!({"type":"attachment.cleanup","attachmentIds":released}),
        });
    }
    next["updatedAt"]=json!(cmd.occurred_at);
    emit(input,"thread.guest-share-updated",next);
    Ok(())
}

pub(crate) fn accept(db:&Connection,input:&mut CommitCommandInput,cmd:&CommandEnvelope,thread:&Value)->Result<(),SqliteError>{
    let message=cmd.command.fields["messageId"].as_str().ok_or_else(||reject("missing messageId"))?;
    let raw:Option<String>=db.query_row(
        "SELECT r.payload_json FROM orchestration_v2_projection_messages m
         JOIN orchestration_v2_projection_runs r ON r.thread_id=m.thread_id AND r.run_id=json_extract(m.payload_json,'$.delegatedCompletion.parentRunId')
         WHERE m.thread_id=?1 AND m.message_id=?2
           AND json_extract(r.payload_json,'$.delegatedCompletion.disposition')='open'
           AND json_extract(r.payload_json,'$.delegatedCompletion.delivery.messageId')=?2
           AND json_extract(r.payload_json,'$.delegatedCompletion.delivery.generation')=json_extract(m.payload_json,'$.delegatedCompletion.generation')",
        (&cmd.thread_id,message),|row|row.get(0)).optional()?;
    let Some(raw)=raw else {
        emit(input,"thread.metadata-updated",thread.clone());
        return Ok(());
    };
    let mut run:Value=serde_json::from_str(&raw).map_err(reject)?;
    let parent=run["id"].as_str().ok_or_else(||reject("missing parent run"))?;
    let live=matches!(run["status"].as_str(),Some("pending"|"preparing"|"starting"|"running"|"waiting"));
    let direct=super::delegation::direct_parent(&run,thread);
    let cohort=&run["delegatedCompletion"];
    let claimed:HashSet<_>=cohort["delivery"]["taskIds"].as_array().ok_or_else(||reject("missing delivery tasks"))?
        .iter().filter_map(Value::as_str).collect();
    let mut query=db.prepare("SELECT payload_json FROM orchestration_v2_projection_subagents
        WHERE thread_id=?1 AND run_id=?2 AND origin='app_owned' ORDER BY started_at,subagent_id")?;
    let mut pending=Vec::new();
    for row in query.query_map((&cmd.thread_id,parent),|r|r.get::<_,String>(0))? {
        let mut task:Value=serde_json::from_str(&row?).map_err(reject)?;
        let id=task["id"].as_str().ok_or_else(||reject("missing task id"))?;
        let state=match task["completionDelivery"]["state"].as_str(){
            Some("claimed"|"pending") if direct || task["completionWake"]=="never"=>"disposed",
            Some("claimed") if claimed.contains(id)=>"delivered",
            Some("pending") if thread["archivedAt"].is_null() && (!live || task["completionWake"]=="always")
                && matches!(task["status"].as_str(),Some("completed"|"failed"|"cancelled"|"interrupted"))=>{
                    pending.push(id.to_owned());
                    "claimed"
                }
            _=>continue,
        };
        task["completionDelivery"]=json!({"state":state,"observedByRunId":null});
        task["updatedAt"]=json!(cmd.occurred_at);
        emit(input,"subagent.updated",task);
    }
    if pending.is_empty(){
        run["delegatedCompletion"]["delivery"]=Value::Null;
    } else {
        let generation=cohort["nextGeneration"].as_u64().ok_or_else(||reject("invalid delivery generation"))?;
        let next=generation.checked_add(1).ok_or_else(||reject("delivery generation overflow"))?;
        let id:String=db.query_row("SELECT 'msg:' || lower(hex(randomblob(16)))",[],|r|r.get(0))?;
        run["delegatedCompletion"]["delivery"]=json!({"generation":generation,"messageId":id,"taskIds":pending});
        run["delegatedCompletion"]["nextGeneration"]=json!(next);
    }
    emit(input,"run.updated",run);
    Ok(())
}

pub(crate) fn inline_message(db:&Connection,input:&mut CommitCommandInput,cmd:&CommandEnvelope,thread:&Value)->Result<(),SqliteError>{
    let provider=&cmd.command.fields["providerInstanceId"];
    if !thread["archivedAt"].is_null() || thread["providerInstanceId"]!=*provider {
        return Err(reject("caller no longer owns this thread"));
    }
    let (raw,ordinal):(String,i64)=db.query_row(
        "SELECT payload_json,(SELECT coalesce(max(ordinal),0)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1)
         FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND provider_instance_id=?2
         AND status IN ('starting','running','waiting','preparing') AND completed_at IS NULL ORDER BY ordinal DESC LIMIT 1",
        (&cmd.thread_id,provider.as_str()),|r|Ok((r.get(0)?,r.get(1)?))).optional()?.ok_or_else(||reject("no active caller run"))?;
    let run:Value=serde_json::from_str(&raw).map_err(reject)?;
    let output=&cmd.command.fields["output"];
    let now=&cmd.occurred_at;
    let item=json!({"type":"dynamic_tool","id":format!("item:{}",cmd.command_id),
        "threadId":cmd.thread_id,"runId":run["id"],"nodeId":run["rootNodeId"],
        "providerThreadId":run["providerThreadId"],"providerTurnId":null,"parentItemId":null,
        "nativeItemRef":null,"ordinal":ordinal,"title":null,"status":"completed",
        "startedAt":now,"completedAt":now,"updatedAt":now,"toolName":"send_to_user",
        "input":{"message":output["sentMessage"]},"output":{"structuredContent":output}});
    emit(input,"turn-item.updated",item);
    if let Some(ev)=input.events.last_mut() {
        ev.base.provider_instance_id=provider.as_str().map(str::to_owned);
        ev.base.node_id=run["rootNodeId"].as_str().map(str::to_owned);
        ev.base.driver=run["driver"].as_str().map(str::to_owned);
    }
    input.actor_kind="provider".into();
    Ok(())
}
