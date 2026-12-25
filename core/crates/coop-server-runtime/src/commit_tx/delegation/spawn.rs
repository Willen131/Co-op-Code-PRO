use super::*;
use coop_primitives::{InteractionMode, RuntimeMode};
use std::fmt::Write;

pub(in crate::event_sink::commit_tx) fn encode(id: &str) -> String {
    let mut escaped = String::new();
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            escaped.push(b as char);
        } else {
            let _ = write!(escaped, "%{b:02X}");
        }
    }
    escaped
}

fn checkout_info(
    tx: &Connection,
    thread: &Value,
    strategy: &Value,
    binding: Value,
) -> Result<Value> {
    let info = &binding["checkout"];
    let base = key(info, "baseRef")?;
    let branch = key(info, "branch")?
        .strip_prefix("coop/delegate-")
        .unwrap_or_default();
    let is_hex = |s: &str| s.bytes().all(|b| b.is_ascii_hexdigit());
    if strategy["type"] != "existing_worktree"
        || binding["projectId"] != thread["projectId"]
        || binding["parentWorktreePath"] != thread["worktreePath"]
        || strategy["worktreePath"] != key(info, "worktreePath")?
        || strategy["branch"] != info["branch"]
        || !matches!(base.len(), 40 | 64)
        || !is_hex(base)
        || branch.len() != 24
        || !is_hex(branch)
        || !info["syncDirtyWorktree"].is_boolean()
        || !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1
             AND workspace_root=?2 AND deleted_at IS NULL AND archived_at IS NULL)",
            (key(thread, "projectId")?, key(&binding, "workspaceRoot")?),
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(reject("invalid or stale delegated checkout"));
    }
    let mut workspace = json!({"baseRef":base,"worktreePath":info["worktreePath"],
        "branch":info["branch"],"syncDirtyWorktree":info["syncDirtyWorktree"]});
    if info["syncDirtyWorktree"] == true {
        for field in ["copied", "deleted", "skippedLarge", "skippedUnsafe"] {
            workspace["dirtySync"][field] = json!(
                info["dirtySync"][field]
                    .as_u64()
                    .ok_or_else(|| reject("invalid sync statistics"))?
            );
        }
    }
    Ok(workspace)
}

pub(super) fn request(
    tx: &Connection,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    state: &ThreadProjection,
    thread: &Value,
) -> Result {
    let f = &cmd.command.fields;
    let tid = &cmd.thread_id;
    let rid = f["parentRunId"]
        .as_str()
        .ok_or_else(|| reject("missing parent run"))?;
    let parent_node = f["parentNodeId"]
        .as_str()
        .ok_or_else(|| reject("missing parent node"))?;
    let mode: RuntimeMode = serde_json::from_value(f["runtimeMode"].clone()).map_err(reject)?;
    let interaction: InteractionMode =
        serde_json::from_value(f["interactionMode"].clone()).map_err(reject)?;
    if state.thread.is_read_only()
        || cmd.parent_read_only
        || state.thread.archived_at.is_some()
        || mode > state.thread.runtime_mode
        || cmd.max_runtime_mode_ceiling.is_some_and(|c| mode > c)
        || interaction > state.thread.interaction_mode
    {
        return Err(reject("delegation exceeds parent permissions"));
    }
    let provider = key(&f["modelSelection"], "instanceId")?;
    let mut ancestor = thread.clone();
    let mut depth = 0;
    let mut seen = std::collections::HashSet::from([tid.clone()]);
    while let Some(parent) = ancestor["lineage"]["parentThreadId"].as_str() {
        if ancestor["lineage"]["relationshipToParent"] == "subagent" {
            depth += 1;
        }
        if depth >= 4 || seen.len() >= 32 || !seen.insert(parent.to_owned()) {
            return Err(reject("delegation depth exceeded or lineage cycle"));
        }
        let raw:String=tx.query_row("SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL",
            [parent],|r|r.get(0)).optional()?.ok_or_else(||reject("missing parent thread"))?;
        ancestor = serde_json::from_str(&raw).map_err(reject)?;
    }
    if provider.is_empty() {
        return Err(reject("delegation requires a configured provider worker"));
    }
    let raw:String=tx.query_row("SELECT r.payload_json FROM orchestration_v2_projection_runs r
        JOIN orchestration_v2_projection_nodes n ON n.thread_id=r.thread_id AND n.run_id=r.run_id
        WHERE r.thread_id=?1 AND r.run_id=?2 AND n.node_id=?3
        AND r.status IN ('starting','running','waiting') AND n.status IN ('pending','running','waiting')
        AND n.root_node_id=json_extract(r.payload_json,'$.rootNodeId')",
        (tid,rid,parent_node),|r|r.get(0)).optional()?.ok_or_else(||reject("parent run or node not active"))?;
    let run: Value = serde_json::from_str(&raw).map_err(reject)?;
    let part = encode(&cmd.command_id);
    let child_id = format!("thread:delegated-task:{part}");
    let id = format!("node:delegated-task:{part}");
    let item = format!("turn-item:delegated-task:{part}");
    let message = format!("message:delegated-task:{part}");
    let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1)
        OR EXISTS(SELECT 1 FROM orchestration_v2_deleted_thread_ids WHERE thread_id=?1)
        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_nodes WHERE node_id=?2)
        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE turn_item_id IN (?3,'user:'||?4))
        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE message_id=?4)",
        (&child_id,&id,&item,&message),|r|r.get(0))?;
    if exists {
        return Err(reject("delegated identifiers already used"));
    }
    let now = f
        .get("createdAt")
        .and_then(Value::as_str)
        .unwrap_or(&cmd.occurred_at);
    if !tx.query_row("SELECT julianday(?1) IS NOT NULL", [now], |r| {
        r.get::<_, bool>(0)
    })? {
        return Err(reject("invalid creation date"));
    }
    let ordinal:i64=tx.query_row("SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",[tid],|r|r.get(0))?;
    let title = f.get("title").cloned().unwrap_or_else(|| {
        json!(
            f["task"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(80)
                .collect::<String>()
        )
    });
    let mut child = thread.clone();
    let fields = child
        .as_object_mut()
        .ok_or_else(|| reject("invalid parent projection"))?;
    for k in ["historyOrigin", "delegatedFrom", "lastSnoozeWakeAt"] {
        fields.remove(k);
    }
    for k in [
        "titleRegeneration",
        "linkedPullRequest",
        "activeProviderThreadId",
        "archivedAt",
        "settledOverride",
        "settledAt",
        "snoozedUntil",
        "snoozedAt",
        "pinnedAt",
        "pinOrderKey",
        "autoSettleDisabledAt",
        "guestShare",
        "lastVisitedAt",
        "deletedAt",
    ] {
        fields.insert(k.into(), Value::Null);
    }
    for k in [
        "createdBy",
        "creationSource",
        "modelSelection",
        "runtimeMode",
        "interactionMode",
    ] {
        fields.insert(k.into(), f[k].clone());
    }
    child["id"] = json!(child_id);
    child["title"] = title.clone();
    child["titleRenamed"] = json!(false);
    child["pullRequests"] = json!([]);
    child["defaultProvider"] = json!(provider);
    child["providerInstanceId"] = json!(provider);
    child["lineage"] = json!({"parentThreadId":tid,"relationshipToParent":"subagent","rootThreadId":thread["lineage"]["rootThreadId"].as_str().unwrap_or(tid)});
    child["forkedFrom"] = json!({"type":"node","nodeId":id});
    child["createdAt"] = json!(now);
    child["updatedAt"] = json!(now);
    let mut checkout = None;
    let dispatch = if let Some(mut strategy) = f.get("workspaceStrategy").cloned() {
        if let Some(binding) = strategy
            .as_object_mut()
            .and_then(|m| m.remove("delegation"))
        {
            checkout = Some(checkout_info(tx, thread, &strategy, binding)?);
        }
        child["branch"] = Value::Null;
        child["worktreePath"] = Value::Null;
        json!({"type":"defer_start","workspaceStrategy":strategy})
    } else {
        json!({"type":"start_immediately"})
    };
    let mut child_state = ThreadProjection::empty(&child_id);
    child_state.exists = true;
    child_state.thread = serde_json::from_value(child.clone()).map_err(reject)?;
    let mut child_cmd = cmd.clone();
    child_cmd.thread_id = child_id.clone();
    child_cmd.occurred_at = now.into();
    child_cmd.command=OrchestrationCommand{command_type:"message.dispatch".into(),fields:serde_json::from_value(json!({
        "messageId":message,"senderThreadId":tid,"text":f["task"],"attachments":[],"modelSelection":f["modelSelection"],
        "createdBy":f["createdBy"],"creationSource":f["creationSource"],"dispatchMode":dispatch
    })).map_err(reject)?};
    let mut launch = OrchestratorDecider::decide(&child_state, &child_cmd).map_err(reject)?;
    let child_run = launch
        .events
        .iter_mut()
        .find(|e| e.event_type == "run.created")
        .ok_or_else(|| reject("missing delegated run"))?;
    child_run.payload["delegatedTaskId"] = json!(id);
    let child_run_id = key(&child_run.payload, "id")?.to_owned();
    let review = f.get("approvalDelegation") == Some(&json!("parent"))
        && thread["lineage"]["relationshipToParent"] != "subagent"
        && state.thread.runtime_mode == RuntimeMode::FullAccess
        && state.thread.interaction_mode == InteractionMode::Default;
    let mut task = json!({"id":id,"threadId":tid,"runId":rid,"parentNodeId":parent_node,"origin":"app_owned",
        "approvalDelegation":if review{"parent"}else{"user"},"createdBy":f["createdBy"],"driver":provider,"providerInstanceId":provider,
        "providerThreadId":null,"childThreadId":child_id,"nativeTaskRef":null,"prompt":f["task"],"title":f.get("title"),
        "model":f["modelSelection"]["model"],"modelSelection":f["modelSelection"],"status":"running","result":null,
        "startedAt":now,"completedAt":null,"updatedAt":now});
    if let Some(wake) = f.get("completionWake") {
        task["completionWake"] = wake.clone();
    }
    if let Some(info) = checkout {
        task["worktree"] = info;
    }
    emit(input, &child_cmd, "thread.created", child);
    emit(
        input,
        cmd,
        "node.updated",
        json!({"id":id,"threadId":tid,"runId":rid,"parentNodeId":parent_node,
        "rootNodeId":run["rootNodeId"],"kind":"subagent","status":"running","countsForRun":false,"providerThreadId":null,
        "providerTurnId":null,"nativeItemRef":null,"runtimeRequestId":null,"checkpointScopeId":null,"startedAt":now,"completedAt":null}),
    );
    emit(input, cmd, "subagent.updated", task);
    emit(
        input,
        cmd,
        "turn-item.updated",
        json!({"id":item,"threadId":tid,"runId":rid,"nodeId":id,"providerThreadId":run["providerThreadId"],
        "providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"status":"running","title":title,
        "startedAt":now,"completedAt":null,"updatedAt":now,"type":"subagent","subagentId":id,"origin":"app_owned","driver":provider,
        "providerInstanceId":provider,"childThreadId":child_id,"prompt":f["task"],"result":null}),
    );
    input.events.extend(launch.events);
    input.effects.extend(launch.effects);
    emit(
        input,
        &child_cmd,
        "context-transfer.created",
        json!({"id":format!("context-transfer:subagent_spawn:{part}"),
        "sourceThreadId":tid,"targetThreadId":child_id,"type":"subagent_spawn","sourcePoint":{"threadId":tid,"runId":rid,"turnItemId":item},
        "basePoint":null,"sourceProviderInstanceId":run["providerInstanceId"],"targetProviderInstanceId":provider,"targetRunId":child_run_id,
        "status":"consumed","resolution":null,"createdBy":f["createdBy"],"error":null,"createdAt":now,"updatedAt":now,"consumedAt":now}),
    );
    Ok(())
}
