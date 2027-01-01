//! A Direct parent owns the run and node. The external client never supplies either.
use super::*;
use crate::delegation_worktree;
use tokio_util::sync::CancellationToken;

pub(super) fn take_parent(
    obj: &mut serde_json::Map<String, Value>,
) -> Result<Option<String>, McpError> {
    match obj.remove("parentThreadId") {
        None => Ok(None),
        Some(Value::String(id)) if tools_watch::valid_id_str(&id) => Ok(Some(id)),
        Some(_) => Err(error("Invalid parentThreadId")),
    }
}

pub(super) struct Child {
    session: Arc<direct::Session>,
    _reservation: direct::CommandGuard,
    parent: Value,
    cmd: Value,
    sync: Option<bool>,
    response: Value,
}

pub(super) fn prepare(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    id: &str,
    mut args: Value,
    settings: &Value,
) -> Result<Child, McpError> {
    let session = direct::active(ctx, scope, id)?;
    let reservation = direct::CommandGuard::acquire(&ctx.shell, &session)?;
    let parent = thread(ctx, id)?["thread"].take();
    let (client, interaction) = ceilings(scope)?;
    let ceiling = client.min(session.mode);
    let project_id = parent["projectId"].as_str().ok_or_else(denied)?;
    let obj = args.as_object_mut().ok_or_else(denied)?;
    let sync = obj.remove("syncDirtyWorktree");
    let sync = match (obj.get("isolation").and_then(Value::as_str), sync) {
        (Some("worktree"), None) => Some(true),
        (Some("worktree"), Some(Value::Bool(value))) => Some(value),
        (Some("shared") | None, None) => None,
        _ => {
            return Err(error(
                "Use shared or worktree isolation and only sync delegated worktrees",
            ));
        }
    };
    for key in ["projectId", "workspacePath", "isolation"] {
        if obj.get(key).is_some_and(|v| !v.is_string()) {
            return Err(error(format!("Invalid {key}")));
        }
    }
    let (input, preset) = parse_launch(args, settings)?;
    if input.runtime_mode > ceiling || input.interaction_mode > interaction {
        return Err(denied());
    }
    if parent["tags"].as_array().is_some_and(|tags| {
        tags.iter()
            .any(|tag| tag == "read-only" || tag == "coop:read-only")
    }) {
        return Err(denied());
    }
    let lookup = match (&input.project_id, &input.workspace_path) {
        (None, None) => json!({"projectId":project_id}),
        (Some(pid), None) => json!({"projectId":nonempty(pid,"projectId")?}),
        (None, Some(path)) => json!({"path":nonempty(path,"workspacePath")?}),
        _ => return Err(error("Provide at most one of projectId and workspacePath")),
    };
    let project = tools_workspace::project(ctx, &lookup, false)?;
    if project["projectId"] != project_id {
        return Err(denied());
    }
    if sync.is_some()
        && project["workspaceRoot"].as_str().is_some_and(|root| {
            crate::workspace_roots::is_scratch_project_root(ctx.shell.home_dir(), root)
        })
    {
        return Err(error("Scratch projects cannot use worktree isolation"));
    }
    let model = resolve_model(
        ctx,
        settings,
        &project,
        project_id,
        explicit_model(ctx, settings, &input)?,
        preset.as_ref(),
    )?;
    ctx.shell.check_delegation(&model).map_err(error)?;
    let key = format!("delegation-{}", crate::auth::random_hex(16));
    let child = format!("thread:delegated-task:{key}");
    let task = format!("node:delegated-task:{key}");
    let mut cmd = json!({
        "type":"delegated_task.request","commandId":key,"createdBy":"agent","creationSource":"mcp",
        "parentThreadId":id,"parentRunId":session.run,"parentNodeId":session.node,
        "task":input.prompt,"title":input.title,"modelSelection":model,
        "runtimeMode":input.runtime_mode,"interactionMode":input.interaction_mode,
        "maxRuntimeModeCeiling":ceiling,"approvalDelegation":"user","completionWake":"never"
    });
    let mut response = json!({
        "threadId":child,"childThreadId":child,"projectId":project_id,"taskId":task,"subagentId":task,
        "parentThreadId":id,"parentRunId":session.run,"parentNodeId":session.node,
        "runId":format!("run:{key}"),"title":input.title,
        "lineage":{"parentThreadId":id,"relationshipToParent":"subagent",
            "rootThreadId":parent["lineage"]["rootThreadId"].as_str().unwrap_or(id)},
        "runtimeMode":input.runtime_mode,"interactionMode":input.interaction_mode,
        "isolation":if sync.is_some() {"worktree"} else {"shared"},
        "worktreePath":parent["worktreePath"],"branch":parent["branch"],
        "approvalDelegation":"user","completionWake":"never"
    });
    if let Some(preset) = preset {
        preset.attach(&mut cmd);
        response["presetId"] = json!(preset.id);
        response["presetReadOnly"] = json!(preset.read_only);
    }
    Ok(Child {
        session,
        _reservation: reservation,
        parent,
        cmd,
        sync,
        response,
    })
}

impl Child {
    pub(super) async fn dispatch(
        self,
        ctx: &ExternalMcpContext,
        cancelled: &CancellationToken,
    ) -> ResultValue {
        let Self {
            session,
            _reservation,
            parent,
            cmd,
            sync,
            mut response,
        } = self;
        let authorize = || {
            if cancelled.is_cancelled()
                || session.cancel.is_cancelled()
                || !grants::active_namespace(ctx, &session.owner)
            {
                return Err(direct::denied());
            }
            Ok(())
        };
        authorize()?;
        let receipt = if let Some(sync) = sync {
            let receipt =
                delegation_worktree::dispatch(&ctx.shell, &parent, cmd, sync, Some(&authorize))
                    .await?;
            for key in ["branch", "worktreePath", "syncDirtyWorktree"] {
                response[key] = receipt["worktree"][key].clone();
            }
            response["worktree"] = receipt["worktree"].clone();
            receipt
        } else {
            ctx.shell
                .dispatch_delegation_checked(&cmd, &|| authorize().is_ok())
                .map_err(|_| delegation_worktree::dispatch_error(&ctx.shell, &session.thread))?
        };
        // Admission can synchronously settle a run if the executor went offline.
        let status: String = ctx
            .shell
            .sqlite()
            .read(|db| {
                let sql = "SELECT status FROM orchestration_v2_projection_runs
                       WHERE thread_id=?1 AND run_id=?2";
                let ids = (response["threadId"].as_str(), response["runId"].as_str());
                Ok(db.query_row(sql, ids, |row| row.get(0))?)
            })
            .map_err(error)?;
        response["status"] = json!(status);
        response["sequence"] = receipt["sequence"].clone();
        Ok(response)
    }
}
