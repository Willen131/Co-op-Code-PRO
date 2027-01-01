//! The active Codex process owns its reverse request and the matching response outbox row.
use super::*;
use crate::CommitCommandInput;
use crate::provider_execution::native::{elicitation, questions};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_provider_codex::{
    ApprovalPolicyContext, JsonRpcError, JsonRpcId, ReverseApprovalOutcome,
    describe_mcp_elicitation, handle_reverse_request,
};
use rusqlite::OptionalExtension;

pub(super) fn policy(job: &Job, trusted_mcp_servers: Vec<String>) -> ApprovalPolicyContext {
    ApprovalPolicyContext {
        runtime_mode: job.access.mode,
        interaction_mode: job.access.interaction,
        read_only: job.access.read_only,
        trusted_mcp_servers,
        ..Default::default()
    }
}

fn codex_questions(raw: &Value) -> Result<Value> {
    // Codex correlates answers by its own question IDs. Synthetic IDs cannot be routed.
    if !raw
        .as_array()
        .is_some_and(|qs| qs.iter().all(|q| q["id"].is_string()))
    {
        return Err("missing Codex question id".into());
    }
    questions::normalize_questions(raw).map(Value::Array)
}

pub(super) async fn respond(
    state: &mut Turn<'_>,
    job: &Job,
    rpc: &JsonRpcRouter,
    writer: &mut (impl AsyncWrite + Unpin),
    policy: &ApprovalPolicyContext,
    id: &JsonRpcId,
    (method, params): (&str, &Value),
) -> Result<()> {
    if !state.has_started() || *job.cancel.borrow() {
        return Err(ProviderExecError::Interrupted);
    }
    let kind = match method {
        "item/tool/requestUserInput" => "user_input",
        "item/commandExecution/requestApproval" | "execCommandApproval" => "command",
        "item/fileChange/requestApproval" | "applyPatchApproval" => "file-change",
        "item/permissions/requestApproval" => "permission",
        "mcpServer/elicitation/request" => "mcp-elicitation",
        _ => return Err("unsupported Codex reverse request".into()),
    };
    if kind == "mcp-elicitation"
        && elicitation::is_form(params)
        && coop_provider_codex::approvals::permits_elicitation_input(params, policy)
    {
        let content = elicitation::ask(job, state, params).await?;
        let reply = match content {
            Some(fields) => json!({"action":"accept","content":fields}),
            None => json!({"action":"cancel"}),
        };
        return send(
            writer,
            rpc.encode_response(id, reply)
                .map_err(|_| "invalid form reply")?,
        )
        .await;
    }
    if let ReverseApprovalOutcome::Responded { response, .. } =
        handle_reverse_request(method, params, policy, None, None)
            .map_err(|_| "request not supported")?
    {
        return send(
            writer,
            rpc.encode_response(id, response)
                .map_err(|_| "invalid approval response")?,
        )
        .await;
    }
    let sink = state.sink;
    let tid = &job.thread;
    let rid = job.run["id"].as_str().ok_or("missing run")?;
    let nonce = format!("{:032x}", rand::random::<u128>());
    let req_id = format!("codex-request:{nonce}");
    let session = if job.run["providerInstanceId"] == "codex" {
        format!(
            "codex-run:{}",
            job.attempt["id"].as_str().ok_or("missing attempt")?
        )
    } else {
        format!("live:{req_id}")
    };
    let node_id = format!("node:{nonce}");
    let rx = sink.subscribe_thread(tid);
    let provider_turn_id = params["turnId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (now, ordinal): (String, i64) = sink
        .kernel()
        .read(|db| {
            Ok(db.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),
            (SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1)
            FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2 AND status='running'
            AND json_extract(payload_json,'$.activeAttemptId')=?3",
                (tid,rid,job.attempt["id"].as_str()),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .map_err(|_| "cannot read approval context")?;
    let question = kind == "user_input";
    let ty = if question {
        "user_input_request"
    } else {
        "approval_request"
    };
    let mut req = json!({"id":req_id,"nodeId":node_id,"providerTurnId":provider_turn_id,"nativeRequestRef":{"driver":"codex","nativeId":id.key(),"strength":"strong"},
        "kind":kind,"status":"pending","responseCapability":{"type":"live","providerSessionId":session},"createdAt":now,"resolvedAt":null});
    let node = json!({"id":node_id,"threadId":tid,"runId":rid,"parentNodeId":job.node["id"],"rootNodeId":job.node["id"],"kind":ty,
        "status":"waiting","countsForRun":true,"providerThreadId":job.run["providerThreadId"],"providerTurnId":provider_turn_id,
        "nativeItemRef":null,"runtimeRequestId":req_id,"checkpointScopeId":null,"startedAt":now,"completedAt":null});
    let mut item = json!({"id":format!("item:{nonce}"),"nodeId":node_id,"threadId":tid,"runId":rid,"type":ty,"requestId":req_id,"status":"waiting",
        "providerThreadId":job.run["providerThreadId"],"providerTurnId":provider_turn_id,"nativeItemRef":null,"parentItemId":null,
        "ordinal":ordinal,"title":null,"startedAt":now,"updatedAt":now,"completedAt":null});
    if question {
        let Ok(questions) = codex_questions(&params["questions"]) else {
            let error = JsonRpcError {
                code: -32602,
                message: "Invalid or unsupported Codex user input questions".into(),
                data: None,
            };
            return send(
                writer,
                rpc.encode_error_response(id, &error)
                    .map_err(|_| "invalid question rejection")?,
            )
            .await;
        };
        item["questions"] = questions;
    } else if kind == "mcp-elicitation" {
        let desc = describe_mcp_elicitation(params);
        item["requestKind"] = json!(kind);
        let prompt = params["message"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(desc.app_name.as_deref())
            .unwrap_or("App access request");
        item["prompt"] = json!(prompt);
        if let Some(app) = desc.app_name {
            item["appName"] = json!(app);
        }
        if !desc.options.is_empty() {
            item["options"] =
                serde_json::to_value(&desc.options).map_err(|_| "invalid MCP options")?;
        }
        if job.access.mode == coop_primitives::RuntimeMode::FullAccess {
            item["fullAccessOverride"] = json!("provider_check");
        }
    } else {
        item["requestKind"] = json!(kind);
        item["prompt"] = match kind {
            "command" if method == "execCommandApproval" && params["command"].is_array() => {
                let argv: Vec<String> = serde_json::from_value(params["command"].clone())
                    .map_err(|_| "invalid approval command")?;
                json!(argv.join(" "))
            }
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
        if let Some(parent) = super::super::parent_wake::reviewer(sink, job)?
            && ((kind == "command" && params["cwd"] == job.cwd)
                || (kind == "file-change"
                    && (params["grantRoot"] == job.cwd || params["cwd"] == job.cwd)
                    && (params["grantRoot"].is_null() || params["grantRoot"] == job.cwd)
                    && (params["cwd"].is_null() || params["cwd"] == job.cwd)))
            && params["additionalPermissions"].is_null()
            && params["networkApprovalContext"].is_null()
            && params["proposedExecpolicyAmendment"].is_null()
            && params["proposedNetworkPolicyAmendments"].is_null()
        {
            req["parentReview"] =
                json!({"parentThreadId":parent,"status":"reviewing","updatedAt":now});
        }
    }
    let (wait_events, barrier_threads) =
        super::super::parent_wake::waiting_events(sink, job, &nonce, &now)?;
    state.pending_approval = Some(req_id.clone());
    let mut events: Vec<OrchestrationDomainEvent> = [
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
    events.extend(wait_events);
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
        barrier_threads,
    })
    .await
    .map_err(|_| "approval record failed")?;
    let resolved = super::super::parent_wake::wait(sink, job, &req_id, rx).await?;
    if resolved["nodeId"] != node_id
        || resolved["kind"] != kind
        || resolved["responseCapability"]["providerSessionId"] != session
        || *job.cancel.borrow()
    {
        return Err(ProviderExecError::Interrupted);
    }
    state.pending_approval = None;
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
        let answers = if question {
            payload["answers"].as_object()
        } else {
            None
        };
        let outcome = handle_reverse_request(method, params, policy, decision, answers)
            .map_err(|_| "invalid approval response")?;
        let ReverseApprovalOutcome::Responded { response, .. } = outcome else {
            return Err("approval requires more input".into());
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
                (
                    effect,
                    owner,
                    if complete { "succeeded" } else { "failed" },
                    now_ms,
                ),
            )?)
        })
        .map_err(|_| "approval settlement failed")?;
    sink.wake_outbox();
    if count != 1 {
        return Err("approval lease lost".into());
    }
    result
}

#[cfg(test)]
#[path = "approval/input_tests.rs"]
mod input_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_execution::{
        ProviderExecution,
        tests::{TestResult, fixture},
    };
    use coop_contracts::OrchestrationCommand;
    use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope};
    use std::path::PathBuf;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    pub(super) fn cmd(id: &str, tid: &str, ty: &str, fields: Value) -> TestResult<CommandEnvelope> {
        Ok(CommandEnvelope {
            command_id: id.into(),
            thread_id: tid.into(),
            command: OrchestrationCommand {
                command_type: ty.into(),
                fields: serde_json::from_value(fields)?,
            },
            occurred_at: "2026-12-01T01:02:04.000Z".into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })
    }

    #[tokio::test]
    async fn live_codex_dismissal_and_typed_form_settle_their_own_responses() -> TestResult {
        let (dir, sink) = fixture()?;
        let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
        let commit = crate::provider_execution::tests::dispatch(&sink, "codex-input", "codex")?;
        exec.submit(&commit, &dir.0)?;
        let store = exec.pool.store();
        let row = store
            .claim_next(
                "worker",
                ClaimPlanOptions {
                    now_ms: 1_900_000_000_000,
                    ..Default::default()
                },
            )?
            .ok_or("no claim")?;
        let job = exec
            .jobs
            .lock()
            .remove(&row.effect_id)
            .ok_or("missing job")?;
        let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
        let mut state = Turn::new(&sink, &ctx, &job);
        let policy = policy(&job, Vec::new());
        let rpc = JsonRpcRouter::default();
        let mut sent = Vec::new();
        let params =
            json!({"threadId":"t","turnId":"a","questions":[{"id":"q","question":"Pick?"}]});
        let input = ("item/tool/requestUserInput", &params);
        let id = JsonRpcId::Number(17);
        let early = respond(&mut state, &job, &rpc, &mut sent, &policy, &id, input).await;
        assert_eq!(early, Err(ProviderExecError::Interrupted));
        assert!(sent.is_empty() && state.pending_approval.is_none());
        state.thread_id = Some("t".into());
        state.turn_id = Some("a".into());
        state.publish("running", None).await?;
        let mut events = sink.subscribe_thread(&job.thread);
        let drive = async {
            respond(&mut state, &job, &rpc, &mut sent, &policy, &id, input).await?;
            assert_eq!(
                serde_json::from_slice::<Value>(&sent)?,
                json!({"id":17,"result":{"answers":{}}})
            );
            sent.clear();
            let params = json!({"threadId":"t","turnId":"a","mode":"form","message":"Details",
                "requestedSchema":{"type":"object","properties":{
                    "count":{"type":"integer"},"enabled":{"type":"boolean"}
                },"required":["count","enabled"]}});
            let form = ("mcpServer/elicitation/request", &params);
            let form_id = JsonRpcId::String("form".into());
            respond(&mut state, &job, &rpc, &mut sent, &policy, &form_id, form).await?;
            assert_eq!(
                serde_json::from_slice::<Value>(&sent)?,
                json!({"id":"form","result":{
                    "action":"accept","content":{"count":3,"enabled":false}
                }})
            );
            TestResult::Ok(())
        };
        let answer = async {
            for index in 0..2 {
                let request = loop {
                    let ev = events.recv().await?;
                    if ev.event.event_type == "runtime-request.updated"
                        && ev.event.payload["status"] == "pending"
                    {
                        break ev.event.payload.clone();
                    }
                };
                assert_eq!(request["kind"], "user_input");
                let id = &request["id"];
                let (kind, fields) = if index == 0 {
                    ("thread.user-input.dismiss", json!({"requestId":id}))
                } else {
                    (
                        "runtime-request.respond",
                        json!({"requestId":id,"answers":{"count":"3","enabled":"false"}}),
                    )
                };
                sink.decide_and_commit(cmd(&format!("input-{index}"), &job.thread, kind, fields)?)?;
            }
            TestResult::Ok(())
        };
        timeout(Duration::from_secs(10), async {
            tokio::try_join!(drive, answer)
        })
        .await??;
        assert!(state.pending_approval.is_none());
        let count: i64 = sink.kernel().read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM orchestration_v2_effect_outbox WHERE thread_id=?1
             AND effect_type='runtime-request.respond' AND status='succeeded' AND attempt_count=1",
                [&job.thread],
                |r| r.get(0),
            )?)
        })?;
        assert_eq!(count, 2);
        Ok(())
    }

    #[tokio::test]
    async fn codex_subagent_approval_atomically_projects_waiting_and_wakes_parent() -> TestResult {
        let (dir, sink) = crate::provider_execution::tests::review_fixture()?;
        let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
        let root = dir.0.to_string_lossy().into_owned();
        sink.kernel().submit_write(move |tx| {
            tx.execute(
                "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES('project','p',?1,'[]','now','now')",
                [root],
            )?;
            Ok(())
        })?;
        let model = json!({"instanceId":"codex","model":"gpt-5.4","options":[]});
        sink.decide_and_commit(cmd(
            "init",
            "p",
            "thread.create",
            json!({
            "projectId":"project","title":"parent","providerInstanceId":"codex",
            "runtimeMode":"full-access","interactionMode":"default","modelSelection":model}),
        )?)?;
        sink.decide_and_commit(cmd(
            "parent",
            "p",
            "message.dispatch",
            json!({
            "messageId":"hello","text":"delegate","attachments":[],"modelSelection":model,
            "dispatchMode":{"type":"start_immediately"}}),
        )?)?;
        let launch = sink.decide_and_commit(cmd("child", "p", "delegated_task.request", json!({
            "parentRunId":"run:parent","parentNodeId":"node:parent","task":"check","modelSelection":model,
            "runtimeMode":"approval-required","interactionMode":"default","approvalDelegation":"parent"}))?)?;
        exec.submit(&launch, &dir.0)?;
        let store = exec.pool.store();
        let row = store
            .claim_next(
                "worker",
                ClaimPlanOptions {
                    now_ms: 1_900_000_000_000,
                    ..Default::default()
                },
            )?
            .ok_or("no claim")?;
        let job = exec
            .jobs
            .lock()
            .get(&row.effect_id)
            .cloned()
            .ok_or("missing job")?;
        let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
        let mut state = Turn::new(&sink, &ctx, &job);
        let mut child_rx = sink.subscribe_thread(&job.thread);
        let mut parent_rx = sink.subscribe_thread("p");
        let (local, remote) = tokio::io::duplex(65536);
        let (read_half, mut write_half) = tokio::io::split(local);
        let rpc = JsonRpcRouter::default();
        let drive = async {
            super::super::session(&rpc, &job, &mut state, &mut write_half, read_half).await?;
            TestResult::Ok(())
        };
        let mock = async {
            let (r, mut w) = tokio::io::split(remote);
            let mut lines = BufReader::new(r).lines();
            for method in ["initialize", "initialized", "thread/start", "turn/start"] {
                let frame: Value = serde_json::from_str(&lines.next_line().await?.ok_or("eof")?)?;
                assert_eq!(frame["method"], method);
                if method == "initialized" {
                    continue;
                }
                let result = match method {
                    "thread/start" => json!({"thread":{"id":"t"}}),
                    "turn/start" => json!({"turn":{"id":"a"}}),
                    _ => json!({}),
                };
                w.write_all(format!("{}\n", json!({"id":frame["id"],"result":result})).as_bytes())
                    .await?;
            }
            let req_frame = json!({
                "id": 91,
                "method": "item/commandExecution/requestApproval",
                "params": {"threadId":"t","turnId":"a","command":"cat SECRET_CMD_42","cwd":job.cwd}
            });
            w.write_all(format!("{req_frame}\n").as_bytes()).await?;
            let req_id = loop {
                let ev = child_rx.recv().await?;
                if ev.event.event_type == "runtime-request.updated"
                    && ev.event.payload["status"] == "pending"
                {
                    break ev.event.payload["id"]
                        .as_str()
                        .ok_or("missing req id")?
                        .to_owned();
                }
            };
            let (run_st, sub_st): (String, String) = sink.kernel().read(|db| Ok((
                db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1", [&job.thread], |r| r.get(0))?,
                db.query_row("SELECT status FROM orchestration_v2_projection_subagents WHERE child_thread_id=?1", [&job.thread], |r| r.get(0))?,
            )))?;
            assert_eq!((run_st.as_str(), sub_st.as_str()), ("waiting", "waiting"));
            let wake_text = loop {
                let ev = parent_rx.recv().await?;
                if ev.event.event_type == "message.updated"
                    && ev.event.payload["id"] == format!("request-wake:{req_id}")
                {
                    break ev.event.payload["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                }
            };
            assert!(
                wake_text.contains("coop_child_approval") && !wake_text.contains("SECRET_CMD_42")
            );
            crate::provider_execution::parent_wake::notify(&sink, &job, &req_id)?;
            let wake_count: i64 = sink.kernel().read(|db| Ok(db.query_row(
                "SELECT count(*) FROM orchestration_v2_projection_messages WHERE thread_id='p' AND message_id='request-wake:'||?1",
                [&req_id], |r| r.get(0))?))?;
            assert_eq!(wake_count, 1);
            sink.decide_and_commit(cmd(
                "approve",
                &job.thread,
                "runtime-request.parent-respond",
                json!({
                "requestId":req_id,"parentThreadId":"p","action":"approve"}),
            )?)?;
            let reply: Value =
                serde_json::from_str(&lines.next_line().await?.ok_or("missing reply")?)?;
            assert_eq!(reply["id"], 91);
            assert_eq!(reply["result"]["decision"], "accept");
            let (run_resumed, sub_resumed): (String, String) = sink.kernel().read(|db| Ok((
                db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1", [&job.thread], |r| r.get(0))?,
                db.query_row("SELECT status FROM orchestration_v2_projection_subagents WHERE child_thread_id=?1", [&job.thread], |r| r.get(0))?,
            )))?;
            assert_eq!(
                (run_resumed.as_str(), sub_resumed.as_str()),
                ("running", "running")
            );
            let done = json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}});
            w.write_all(format!("{done}\n").as_bytes()).await?;
            TestResult::Ok(())
        };
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            tokio::try_join!(drive, mock)
        })
        .await??;
        assert!(state.pending_approval.is_none());
        Ok(())
    }
}
