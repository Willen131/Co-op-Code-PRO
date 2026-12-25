//! The active Codex process owns its reverse request and the matching response outbox row.
use super::*;
use crate::{CommitCommandInput, EventSink};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_provider_codex::{
    ApprovalPolicyContext, JsonRpcId, ReverseApprovalOutcome, handle_reverse_request,
};
use rusqlite::OptionalExtension;

pub(super) async fn respond(
    sink: &EventSink,
    job: &Job,
    rpc: &JsonRpcRouter,
    writer: &mut (impl AsyncWrite + Unpin),
    id: &JsonRpcId,
    method: &str,
    params: &Value,
) -> Result<()> {
    let policy = ApprovalPolicyContext {
        runtime_mode: job.access.mode,
        interaction_mode: job.access.interaction,
        read_only: job.access.read_only,
        approval_policy: None,
        sandbox_type: None,
    };
    let kind = match method {
        "item/tool/requestUserInput" => "user_input",
        "item/commandExecution/requestApproval" => "command",
        "item/fileChange/requestApproval" => "file-change",
        "item/permissions/requestApproval" => "permission",
        _ => return Err("unsupported Codex reverse request"),
    };
    if kind != "user_input" && job.access.read_only {
        let outcome = handle_reverse_request(method, params, &policy, None, None)
            .map_err(|_| "request not supported")?;
        let ReverseApprovalOutcome::Responded { response, .. } = outcome else {
            return Err("cannot answer read-only request");
        };
        return send(
            writer,
            rpc.encode_response(id, response)
                .map_err(|_| "invalid denial")?,
        )
        .await;
    }
    let tid = &job.thread;
    let rid = job.run["id"].as_str().ok_or("missing run")?;
    let session = format!(
        "codex-run:{}",
        job.attempt["id"].as_str().ok_or("missing attempt")?
    );
    let nonce = format!("{:032x}", rand::random::<u128>());
    let req_id = format!("codex-request:{nonce}");
    let node_id = format!("node:{nonce}");
    let mut rx = sink.subscribe_thread(tid);
    let (now,ordinal,parent):(String,i64,Option<String>)=sink.kernel().read(|db|{
        Ok(db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),coalesce(max(ordinal),-1)+1,
            (SELECT thread_id FROM orchestration_v2_projection_subagents s WHERE s.child_thread_id=?1
            AND s.subagent_id=?2 AND s.origin='app_owned' AND s.status='running' AND json_extract(s.payload_json,'$.approvalDelegation')='parent')
            FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",(tid,job.run["delegatedTaskId"].as_str()),
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?)
    }).map_err(|_|"cannot read approval context")?;
    let question = kind == "user_input";
    let ty = if question {
        "user_input_request"
    } else {
        "approval_request"
    };
    let mut req = json!({"id":req_id,"nodeId":node_id,"providerTurnId":params["turnId"],"nativeRequestRef":{"driver":"codex","nativeId":id.key(),"strength":"strong"},
        "kind":kind,"status":"pending","responseCapability":{"type":"live","providerSessionId":session},"createdAt":now,"resolvedAt":null});
    let node = json!({"id":node_id,"threadId":tid,"runId":rid,"parentNodeId":job.node["id"],"rootNodeId":job.node["id"],"kind":ty,
        "status":"waiting","countsForRun":true,"providerThreadId":job.run["providerThreadId"],"providerTurnId":params["turnId"],
        "nativeItemRef":null,"runtimeRequestId":req_id,"checkpointScopeId":null,"startedAt":now,"completedAt":null});
    let mut item = json!({"id":format!("item:{nonce}"),"nodeId":node_id,"threadId":tid,"runId":rid,"type":ty,"requestId":req_id,"status":"waiting",
        "providerThreadId":job.run["providerThreadId"],"providerTurnId":params["turnId"],"nativeItemRef":null,"parentItemId":null,
        "ordinal":ordinal,"title":null,"startedAt":now,"updatedAt":now,"completedAt":null});
    if question {
        let mut questions = params["questions"]
            .as_array()
            .filter(|q| !q.is_empty())
            .ok_or("missing questions")?
            .clone();
        for q in &mut questions {
            if !q["id"].is_string() || !q["question"].is_string() || q["isSecret"] == true {
                return Err("unsupported question");
            }
            if !q["header"].is_string() {
                q["header"] = q["question"].clone();
            }
            if !q["options"].is_array() {
                q["options"] = json!([]);
            }
        }
        item["questions"] = json!(questions);
    } else {
        item["requestKind"] = json!(kind);
        item["prompt"] = match kind {
            "command" => json!(
                params["command"]
                    .as_str()
                    .ok_or("missing approval command")?
            ),
            "permission" => json!(params["permissions"].to_string()),
            _ => json!(params["grantRoot"].as_str().unwrap_or("File change")),
        };
        if let Some(reason) = params["reason"].as_str() {
            item["reason"] = json!(reason);
        }
        if let Some(parent) = parent
            && kind == "command"
            && params["cwd"] == job.cwd
            && params["additionalPermissions"].is_null()
            && params["networkApprovalContext"].is_null()
            && params["proposedExecpolicyAmendment"].is_null()
            && params["proposedNetworkPolicyAmendments"].is_null()
        {
            req["parentReview"] =
                json!({"parentThreadId":parent,"status":"reviewing","updatedAt":now});
        }
    }
    let events = [
        ("node.updated", node),
        ("runtime-request.updated", req),
        ("turn-item.updated", item),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (kind, payload))| OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{nonce}:{i}"),
            thread_id: tid.clone(),
            run_id: Some(rid.into()),
            node_id: Some(node_id.clone()),
            driver: Some("codex".into()),
            provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: now.clone(),
        },
        event_type: kind.into(),
        payload,
    })
    .collect();
    sink.commit_command(CommitCommandInput {
        command_id: nonce,
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: tid.clone(),
        occurred_at: now,
        actor_kind: "provider".into(),
        events,
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    })
    .await
    .map_err(|_| "approval record failed")?;
    loop {
        let event = rx.recv().await.map_err(|_| "approval event unavailable")?;
        if event.event.event_type == "runtime-request.updated"
            && event.event.payload["id"] == req_id
            && event.event.payload["status"] == "resolved"
        {
            break;
        }
    }
    let owner = rid.to_owned();
    let thread = tid.clone();
    let (effect,raw)=sink.kernel().submit_write(move|tx|{
        Ok(tx.query_row("UPDATE orchestration_v2_effect_outbox SET status='running',lease_owner=?1,attempt_count=1
            WHERE thread_id=?2 AND status='pending' AND effect_type='runtime-request.respond'
            AND json_extract(payload_json,'$.requestId')=?3 AND json_extract(payload_json,'$.providerSessionId')=?4
            RETURNING effect_id,payload_json",(owner,thread,req_id,session),|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?)
    }).map_err(|_|"approval claim failed")?.ok_or("approval already claimed")?;
    let result = async {
        let payload: Value = serde_json::from_str(&raw).map_err(|_| "invalid approval payload")?;
        let decision = payload
            .get("decision")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| "invalid approval decision")?;
        let empty = serde_json::Map::new();
        let answers = question.then(|| payload["answers"].as_object().unwrap_or(&empty));
        let outcome = handle_reverse_request(method, params, &policy, decision, answers)
            .map_err(|_| "invalid approval response")?;
        let ReverseApprovalOutcome::Responded { response, .. } = outcome else {
            return Err("approval requires more input");
        };
        send(
            writer,
            rpc.encode_response(id, response)
                .map_err(|_| "invalid approval response")?,
        )
        .await
    }
    .await;
    let complete = result.is_ok();
    let owner = rid.to_owned();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
        .to_string();
    let count = sink
        .kernel()
        .submit_write(move |tx| {
            Ok(tx.execute(
                "UPDATE orchestration_v2_effect_outbox
        SET status=?3,lease_owner=NULL,updated_at=?4,completed_at=?4
        WHERE effect_id=?1 AND lease_owner=?2 AND status='running'",
                (effect, owner, if complete { "succeeded" } else { "failed" }, now_ms),
            )?)
        })
        .map_err(|_| "approval settlement failed")?;
    if count != 1 {
        return Err("approval lease lost");
    }
    result
}
