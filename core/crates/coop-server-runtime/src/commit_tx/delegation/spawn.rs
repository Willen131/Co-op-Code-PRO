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
    preset: &preset::Preset,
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
    if state.thread.archived_at.is_some()
        || mode > state.thread.runtime_mode
        || cmd.max_runtime_mode_ceiling.is_some_and(|c| mode > c)
        || interaction > state.thread.interaction_mode
    {
        return Err(reject("delegation exceeds parent permissions"));
    }
    if let Some(message) = crate::delegation_limit_message(tx, tid)? {
        return Err(reject(message));
    }
    let provider = key(&f["modelSelection"], "instanceId")?;
    let driver = f.get("driver").and_then(Value::as_str).unwrap_or(provider);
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
    let created_by = f
        .get("createdBy")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "user" | "agent" | "system"))
        .unwrap_or("agent");
    let creation_source = f
        .get("creationSource")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "web" | "mobile" | "mcp" | "provider" | "server"))
        .unwrap_or("mcp");
    fields.insert("createdBy".into(), json!(created_by));
    fields.insert("creationSource".into(), json!(creation_source));
    for k in ["modelSelection", "runtimeMode", "interactionMode"] {
        fields.insert(k.into(), f[k].clone());
    }
    preset.apply_tags(fields, true)?;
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
        "createdBy":created_by,"creationSource":creation_source,"dispatchMode":dispatch,"driver":driver
    })).map_err(reject)?};
    let mut launch = OrchestratorDecider::decide(&child_state, &child_cmd).map_err(reject)?;
    let child_run = launch
        .events
        .iter_mut()
        .find(|e| e.event_type == "run.created")
        .ok_or_else(|| reject("missing delegated run"))?;
    child_run.payload["delegatedTaskId"] = json!(id);
    preset.apply_run(&mut child_run.payload);
    let child_run_id = key(&child_run.payload, "id")?.to_owned();
    let review = f.get("approvalDelegation") == Some(&json!("parent"))
        && f.get("completionWake") != Some(&json!("never"))
        && !direct_parent(&run, thread)
        && interaction == InteractionMode::Default
        && !preset.read_only
        && thread["lineage"]["relationshipToParent"] != "subagent"
        && state.thread.runtime_mode == RuntimeMode::FullAccess
        && state.thread.interaction_mode == InteractionMode::Default;
    let mut task = json!({"id":id,"threadId":tid,"runId":rid,"parentNodeId":parent_node,"origin":"app_owned",
        "approvalDelegation":if review{"parent"}else{"user"},"createdBy":created_by,"driver":driver,"providerInstanceId":provider,
        "providerThreadId":null,"childThreadId":child_id,"nativeTaskRef":null,"prompt":f["task"],"title":f.get("title"),
        "model":f["modelSelection"]["model"],"modelSelection":f["modelSelection"],"status":"running","result":null,
        "startedAt":now,"completedAt":null,"updatedAt":now});
    paths::admit(tx, cmd, thread, interaction, &mut task)?;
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
        "startedAt":now,"completedAt":null,"updatedAt":now,"type":"subagent","subagentId":id,"origin":"app_owned","driver":driver,
        "providerInstanceId":provider,"childThreadId":child_id,"prompt":f["task"],"result":null}),
    );
    input.events.extend(launch.events);
    input.effects.extend(launch.effects);
    let source_provider = run["providerInstanceId"]
        .as_str()
        .filter(|s| !s.trim().is_empty());
    let mut source_point = json!({ "threadId": tid, "turnItemId": item });
    if !rid.trim().is_empty() {
        source_point["runId"] = json!(rid);
    }
    emit(
        input,
        cmd,
        "context-transfer.created",
        json!({"id":format!("context-transfer:subagent_spawn:{part}"),
        "sourceThreadId":tid,"targetThreadId":child_id,"type":"subagent_spawn","sourcePoint":source_point,
        "basePoint":null,"sourceProviderInstanceId":source_provider,"targetProviderInstanceId":provider,"targetRunId":child_run_id,
        "status":"consumed","resolution":null,"createdBy":created_by,"error":null,"createdAt":now,"updatedAt":now,"consumedAt":now}),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use coop_contracts::OrchestrationCommand;
    use coop_orchestrator::CommandEnvelope;
    use coop_sqlite::SqliteKernel;
    use serde_json::{Map, Value, json};

    use crate::EventSink;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> TestResult<Self> {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("coop-spawn-{tag}-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn cmd(id: &str, tid: &str, ty: &str, fields: Value, at: &str) -> TestResult<CommandEnvelope> {
        let map: Map<String, Value> = serde_json::from_value(fields)?;
        Ok(CommandEnvelope {
            command_id: id.into(),
            thread_id: tid.into(),
            command: OrchestrationCommand { command_type: ty.into(), fields: map },
            occurred_at: at.into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })
    }

    #[test]
    fn budget_and_capacity_are_decided_with_the_parent_receipt() -> TestResult {
        let dir = TempDir::new("capacity")?;
        let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
        let sink = EventSink::new(kernel);
        let at = "2026-12-01T00:00:00Z";
        sink.decide_and_commit(cmd(
            "init",
            "p",
            "thread.create",
            json!({
                "projectId":"project","title":"parent","providerInstanceId":"codex",
                "runtimeMode":"full-access","interactionMode":"default"
            }),
            at,
        )?)?;
        sink.decide_and_commit(cmd(
            "start",
            "p",
            "message.dispatch",
            json!({
                "messageId":"hello","text":"delegate","attachments":[],
                "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},
                "dispatchMode":{"type":"start_immediately"}
            }),
            at,
        )?)?;
        let budget = json!({"maxToolCalls":5,"maxTurnsFallback":3,"maxContextTokens":null});
        let request = |id: &str| {
            cmd(
                id,
                "p",
                "delegated_task.request",
                json!({
                    "parentRunId":"run:start","parentNodeId":"node:start","task":"check",
                    "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},
                    "runtimeMode":"full-access","interactionMode":"default","presetBudget":budget
                }),
                at,
            )
        };
        let limit = *crate::delegation_limit::MAX_ACTIVE_DELEGATED_TASKS_PER_THREAD;
        for n in 0..limit {
            let result = sink.decide_and_commit(request(&format!("slot{n}"))?)?;
            let run = result
                .events
                .iter()
                .find(|e| e.event.event_type == "run.created")
                .ok_or("missing delegated run")?;
            assert_eq!(run.event.payload["presetBudget"], budget);
        }
        assert!(!sink.decide_and_commit(request("slot0")?)?.committed);
        assert!(sink.decide_and_commit(request("overflow")?).is_err());
        Ok(())
    }

    #[test]
    fn delegated_spawn_defaults_missing_or_null_created_by_to_agent() -> TestResult {
        let dir = TempDir::new("actor")?;
        let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
        let sink = EventSink::new(Arc::clone(&kernel));
        sink.decide_and_commit(cmd("c0", "parent", "thread.create", json!({
            "projectId": "p1", "title": "Parent", "providerInstanceId": "codex",
            "runtimeMode": "full-access", "interactionMode": "default"
        }), "2026-12-01T00:00:00Z")?)?;
        sink.decide_and_commit(cmd("c1", "parent", "message.dispatch", json!({
            "messageId": "m1", "text": "delegate work", "attachments": [],
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "dispatchMode": { "type": "start_immediately" }
        }), "2026-12-01T00:00:01Z")?)?;

        let spawned = sink.decide_and_commit(cmd("d1", "parent", "delegated_task.request", json!({
            "parentRunId": "run:c1",
            "parentNodeId": "node:c1",
            "task": "audit module",
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "modelSelection": { "instanceId": "claudeAgent", "model": "claude-sonnet-4-6" },
            "createdBy": null,
            "creationSource": null
        }), "2026-12-01T00:00:02Z")?)?;

        let tx_ev = spawned.events.iter().find(|e| e.event.event_type == "context-transfer.created").ok_or("missing transfer")?;
        assert_eq!(tx_ev.stream_id, "parent");
        assert_eq!(tx_ev.event.base.thread_id, "parent");
        assert_eq!(tx_ev.event.payload["targetThreadId"], "thread:delegated-task:d1");
        assert_eq!(tx_ev.event.payload["type"], "subagent_spawn");
        assert_eq!(tx_ev.event.payload["createdBy"], "agent");
        assert_eq!(tx_ev.event.payload["sourcePoint"]["threadId"], "parent");
        assert_eq!(tx_ev.event.payload["sourcePoint"]["runId"], "run:c1");
        assert_eq!(tx_ev.event.payload["basePoint"], Value::Null);
        assert_eq!(tx_ev.event.payload["error"], Value::Null);
        assert!(tx_ev.event.payload.get("sourceTokenUsage").is_none());

        let child_thread = spawned.events.iter().find(|e| e.event.event_type == "thread.created").ok_or("missing child thread")?;
        assert_eq!(child_thread.event.payload["createdBy"], "agent");
        assert_eq!(child_thread.event.payload["creationSource"], "mcp");
        Ok(())
    }

    #[tokio::test]
    async fn settlement_drains_parent_and_reads_the_last_final_child_message() -> TestResult {
        use crate::{CommitCommandInput, ProviderCommitBatch, ProviderSnapshotUnit};
        let dir = TempDir::new("settlement")?;
        let sink = EventSink::with_batch(
            Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?),
            ProviderCommitBatch::new(1, 65536, 8, std::time::Duration::from_secs(1)),
        );
        let now = "2026-12-01T00:00:00Z";
        let model = json!({"instanceId":"codex","model":"gpt-5.4"});
        sink.decide_and_commit(cmd(
            "init",
            "root",
            "thread.create",
            json!({
                "projectId":"p","title":"Root","providerInstanceId":"codex",
                "runtimeMode":"full-access","interactionMode":"default"
            }),
            now,
        )?)?;
        sink.decide_and_commit(cmd(
            "start",
            "root",
            "message.dispatch",
            json!({
                "messageId":"m","text":"start","attachments":[],"modelSelection":model,
                "dispatchMode":{"type":"start_immediately"}
            }),
            now,
        )?)?;
        let delegate = |tid: &str, run: &str, id: &str| -> TestResult<_> {
            Ok(sink.decide_and_commit(cmd(
                id,
                tid,
                "delegated_task.request",
                json!({
                    "parentRunId":format!("run:{run}"),"parentNodeId":format!("node:{run}"),
                    "task":"check","runtimeMode":"full-access","interactionMode":"default",
                    "modelSelection":model
                }),
                now,
            )?)?)
        };
        delegate("root", "start", "middle")?;
        let parent = "thread:delegated-task:middle";
        let child = "thread:delegated-task:leaf";
        let spawn = delegate(parent, "middle", "leaf")?;
        let find = |kind: &str, tid: &str| {
            spawn
                .events
                .iter()
                .find(|e| e.event.event_type == kind && e.stream_id == tid)
                .map(|e| e.event.clone())
                .ok_or("missing spawn event")
        };
        let mut terminal = find("run.created", child)?;
        let run = terminal.payload["id"].clone();
        // Delivery order disagrees with transcript order, and the last
        // transcript item is still streaming when the child stops.
        for (index, streaming) in [(1, false), (0, false), (2, true)] {
            let mut msg = find("message.updated", child)?;
            let id = format!("answer-{index}");
            msg.base.id = format!("evt:{id}");
            msg.base.run_id = run.as_str().map(str::to_owned);
            msg.payload = json!({"id":id,"runId":run,"threadId":child,"role":"assistant",
                "streaming":streaming,"text":format!("message {index}"),"createdAt":now});
            let mut item = msg.clone();
            let item_id = format!("assistant:{id}");
            item.event_type = "turn-item.updated".into();
            item.base.id = format!("evt:{item_id}");
            item.payload = json!({"id":item_id,"messageId":id,"runId":run,"threadId":child,
                "type":"assistant_message","ordinal":index+1,
                "status":if streaming {"running"} else {"completed"}});
            sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(child, id, msg))?;
            sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(child, item_id, item))?;
        }
        let mut pending = find("turn-item.updated", parent)?;
        pending.base.id = "evt:queued-parent".into();
        sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(parent, "parent-item", pending))?;
        let mut root_events = sink.subscribe_thread("root");
        let mut parent_events = sink.subscribe_thread(parent);
        terminal.base.id = "evt:done".into();
        terminal.event_type = "run.updated".into();
        terminal.payload["status"] = json!("completed");
        let input = CommitCommandInput {
            command_id: "done".into(),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: child.into(),
            occurred_at: now.into(),
            actor_kind: "provider".into(),
            events: vec![terminal],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        };
        let result = sink.commit_command(input.clone()).await?;
        assert_eq!(sink.provider_batch().pending_len(), 0);
        let prior = parent_events.try_recv()?;
        assert_eq!(prior.event.base.id, "evt:queued-parent");
        assert!(prior.sequence < result.events[0].sequence);
        for kind in ["turn-item.updated", "subagent.updated"] {
            let task = result
                .events
                .iter()
                .find(|e| e.stream_id == parent && e.event.event_type == kind)
                .ok_or("missing task result")?;
            assert_eq!(task.event.payload["status"], "completed");
            assert_eq!(task.event.payload["result"], "message 1");
        }
        assert!(
            root_events
                .try_recv()?
                .event
                .base
                .id
                .ends_with(":lineage-refresh")
        );
        assert!(!sink.commit_command(input).await?.committed);
        assert!(matches!(
            root_events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        Ok(())
    }
}
