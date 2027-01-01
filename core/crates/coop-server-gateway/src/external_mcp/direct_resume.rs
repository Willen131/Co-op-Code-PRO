//! The original run id binds the thread to the grant. Resumes keep that prefix
//! so an interrupted worker can still identify its latest run after eviction.
use super::*;

pub(super) fn owned_run(scope: &McpInvocationScope, id: &str, run: &str) -> bool {
    let owner = run_id(scope, id);
    run == owner
        || run
            .strip_prefix(&owner)
            .and_then(|v| v.strip_prefix(':'))
            .is_some_and(|v| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(super) fn latest(
    ctx: &ExternalMcpContext,
    id: &str,
) -> Result<Option<(String, u64, String)>, McpError> {
    ctx.shell
        .sqlite()
        .read(|db| {
            Ok(db
                .query_row(
                    "SELECT run_id,ordinal,status FROM orchestration_v2_projection_runs
                 WHERE thread_id=?1 ORDER BY ordinal DESC LIMIT 1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
        })
        .map_err(error)
}

pub(super) async fn resume(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    args: &Value,
) -> ResultValue {
    let id = required(args, "threadId")?;
    if [
        "runtimeMode",
        "isolation",
        "projectId",
        "workspacePath",
        "title",
        "branch",
        "worktreePath",
        "interactionMode",
    ]
    .iter()
    .any(|k| args.get(*k).is_some())
    {
        return Err(error(
            "Resume uses the existing thread, workspace and permissions.",
        ));
    }
    // Serialize resumes with each other and terminal publication.
    let _edits = ctx.shell.direct.edits.lock().await;
    let projection = tools_dispatch::check_target(ctx, scope, id)?;
    let t = &projection["thread"];
    let (previous, ordinal, status) = latest(ctx, id)?.ok_or_else(denied)?;
    if !can_operate(scope)
        || !grants::active_namespace(ctx, &scope.request_namespace)
        || !owned_run(scope, id, &previous)
        || !matches!(
            status.as_str(),
            "completed" | "failed" | "cancelled" | "interrupted"
        )
        || t["interactionMode"] != "default"
        || t["modelSelection"]["instanceId"] != "antigravity"
        || t["modelSelection"]["model"] != "gemini-direct"
        || t["tags"].as_array().is_some_and(|tags| {
            tags.iter().filter_map(Value::as_str).any(|v| {
                matches!(v, "coop:read-only" | "read-only") || v.starts_with("coop:preset:")
            })
        })
    {
        return Err(denied());
    }
    let busy: bool =
        ctx.shell
            .sqlite()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
                     AND status IN ('pending','starting','running','waiting','preparing','queued'))",
                    [id], |r|r.get(0),
                )?)
            })
            .map_err(error)?;
    if busy {
        return Err(denied());
    }
    // Avoid capturing a baseline while the previous run still owns the workspace.
    // begin checks again atomically when it registers the new session.
    ctx.shell.direct.check_vacant(id)?;
    let project = tools_workspace::project(ctx, &json!({"projectId":t["projectId"]}), false)?;
    let workspace = required(&project, "workspaceRoot")?;
    let root = Path::new(t["worktreePath"].as_str().unwrap_or(workspace));
    tools_workspace::workspace_access::check_no_symlink_ancestors(root)?;
    let root = root.canonicalize().map_err(|_| denied())?;
    let s = Arc::new(Session::new(
        id.to_owned(),
        format!("{}:{}", run_id(scope, id), random_hex(16)),
        format!("direct-node:{}", random_hex(16)),
        scope.request_namespace.clone(),
        root,
        serde_json::from_value(t["runtimeMode"].clone()).map_err(|_| denied())?,
    ));
    begin(ctx, scope, s, args, t, workspace, Some((previous, ordinal))).await
}

pub(super) async fn begin(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    s: Arc<Session>,
    args: &Value,
    t: &Value,
    workspace: &str,
    previous: Option<(String, u64)>,
) -> ResultValue {
    let prompt = required(args, "prompt")?;
    let stamp = now();
    let message = format!("direct-prompt:{}", random_hex(16));
    let ordinal = previous.as_ref().map_or(1, |(_, n)| n + 1);
    let plan = plan_events(ctx, &s, plan_steps(args)?)?;
    // The new session is still private. Never wait on an existing gate under edits.
    let _gate = s.gate.try_lock().map_err(|_| denied())?;
    let baseline = if VcsEngine::has_git_root_marker(&s.root) {
        let _start_edits = if previous.is_none() {
            Some(ctx.shell.direct.edits.lock().await)
        } else {
            None
        };
        Some(capture(&s, &root_scope(&s), 0, None, None).await?)
    } else {
        None
    };
    let scope_id = baseline.as_ref().map(|cp| &cp["scopeId"]);
    let mut events = Vec::new();
    if previous.is_none() {
        events.push(("thread.created", t.clone()));
    }
    events.extend([
        ("run.created",json!({
            "id":s.run,"threadId":s.thread,"ordinal":ordinal,"providerInstanceId":"antigravity",
            "modelSelection":t["modelSelection"],"providerThreadId":null,"userMessageId":message,"rootNodeId":s.node,
            "activeAttemptId":null,"status":"running","requestedAt":stamp,"startedAt":stamp,
            "completedAt":null,"checkpointId":null,"contextHandoffId":null
        })),
        ("node.updated",json!({
            "id":s.node,"threadId":s.thread,"runId":s.run,"parentNodeId":null,"rootNodeId":s.node,
            "kind":"root_turn","status":"running","countsForRun":true,"providerThreadId":null,
            "providerTurnId":null,"nativeItemRef":null,"runtimeRequestId":null,
            "checkpointScopeId":scope_id,"startedAt":stamp,"completedAt":null
        })),
    ]);
    conversation(&mut events, &s, &message, prompt, None);
    events.extend(plan);
    if let Some(cp) = &baseline {
        events.push((
            "checkpoint-scope.created",
            checkpoint_scope(&s, &cp["scopeId"], false, ordinal - 1),
        ));
        events.push(("checkpoint.captured", cp.clone()));
    }
    let result = if let Err(e) = ctx.shell.direct.try_insert(s.clone()) {
        Err(e)
    } else if let Some((previous, _)) = previous {
        let expected = json!({"previousRunId":previous,"projectId":t["projectId"],"workspaceRoot":workspace,
            "worktreePath":t["worktreePath"],"branch":t["branch"],"runtimeMode":t["runtimeMode"],"tags":t["tags"]});
        commit_resume(ctx, scope, &s, events, expected).await
    } else {
        direct::commit(ctx, &s, events).await
    };
    let sequence = match result {
        Ok(seq) => seq,
        Err(e) => {
            ctx.shell.direct.stop_session(&s);
            if baseline.is_some() {
                let _ = VcsEngine::new()
                    .delete_checkpoint_ref(&strip_verbatim(&s.root), &root_scope(&s), 0)
                    .await;
            }
            return Err(e);
        }
    };
    let path = t["worktreePath"].as_str();
    Ok(
        json!({"threadId":s.thread,"runId":s.run,"projectId":t["projectId"],"title":t["title"],
        "runtimeMode":s.mode,"isolation":if path.is_some() {"worktree"} else {"root"},
        "branch":t["branch"],"worktreePath":path,"workspacePath":path.unwrap_or(workspace),
        "status":"running","sequence":sequence,"checkpointId":baseline.as_ref().map(|cp|&cp["id"])}),
    )
}

async fn commit_resume(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    s: &Session,
    events: Events,
    expected: Value,
) -> Result<i64, McpError> {
    let current = tools_dispatch::check_target(ctx, scope, &s.thread)?;
    let directory = current["thread"]["worktreePath"]
        .as_str()
        .or_else(|| expected["workspaceRoot"].as_str())
        .ok_or_else(denied)?;
    let root = Path::new(directory);
    tools_workspace::workspace_access::check_no_symlink_ancestors(root)?;
    if s.cancel.is_cancelled()
        || !grants::active_namespace(ctx, &s.owner)
        || current["thread"]["worktreePath"] != expected["worktreePath"]
        || root.canonicalize().map_err(|_| denied())? != s.root
    {
        return Err(denied());
    }
    let sink = ctx.shell.event_sink().clone();
    let command_id = format!("direct:{}", random_hex(16));
    let occurred_at = now();
    let mut fields = serde_json::from_value::<serde_json::Map<String, Value>>(expected)?;
    let events = events
        .into_iter()
        .enumerate()
        .map(|(i, (ty, payload))| {
            let key = if ty == "node.updated" { "id" } else { "nodeId" };
            json!({"id":format!("{command_id}:{i}"),"threadId":s.thread,
            "runId":s.run,"nodeId":payload[key].as_str().unwrap_or(&s.node),
            "driver":"antigravity","providerInstanceId":"antigravity",
            "occurredAt":occurred_at,"type":ty,"payload":payload})
        })
        .collect();
    fields.insert("events".into(), Value::Array(events));
    let command = coop_orchestrator::CommandEnvelope {
        command_id,
        thread_id: s.thread.clone(),
        occurred_at,
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
        command: coop_contracts::OrchestrationCommand {
            command_type: "direct.resume".into(),
            fields,
        },
    };
    let result = tokio::task::spawn_blocking(move || sink.resume_direct(command))
        .await
        .map_err(error)?
        .map_err(error)?;
    ctx.shell.publish_direct(&result, &s.thread);
    Ok(result.result_sequence.as_i64())
}
