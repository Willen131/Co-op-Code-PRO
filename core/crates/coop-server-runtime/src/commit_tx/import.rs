//! Local transfers re-check source ownership under the same writer lock as their projections.
use super::CommitCommandInput;
use crate::event_sink::command::reject;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{CommandEnvelope, OrchestratorDecider, ThreadProjection};
use coop_sqlite::SqliteError;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};
type Result<T = ()> = std::result::Result<T, SqliteError>;

fn key<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| reject(format!("invalid {k}")))
}

fn emit(input: &mut CommitCommandInput, tid: &str, ty: &str, p: Value, at: &str) {
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:{}", input.command_id, input.events.len()),
            thread_id: tid.into(),
            run_id: None,
            node_id: None,
            raw_event_id: None,
            driver: p["driver"].as_str().map(str::to_owned),
            provider_instance_id: p["providerInstanceId"].as_str().map(str::to_owned),
            occurred_at: at.into(),
        },
        event_type: ty.into(),
        payload: p,
    });
}
fn same_path(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let ka = coop_sandbox::canonical_path_key(std::path::Path::new(a));
    let kb = coop_sandbox::canonical_path_key(std::path::Path::new(b));
    ka.is_some() && ka == kb
}

fn collect_live_family(tx: &Transaction<'_>, root_tid: &str) -> Result<(Vec<String>, Vec<String>)> {
    // BFS over live `app_owned` subagents & sideChats to preserve topological depth ordering.
    let mut subagents = Vec::new();
    let mut side_chats = Vec::new();
    let mut queue = std::collections::VecDeque::from([root_tid.to_owned()]);
    let mut seen = std::collections::HashSet::from([root_tid.to_owned()]);
    while let Some(curr) = queue.pop_front() {
        let mut stmt = tx.prepare(
            "SELECT thread_id, \
                    json_extract(payload_json,'$.lineage.relationshipToParent'), \
                    COALESCE(json_extract(payload_json,'$.lineage.sideChat'), 0) \
             FROM orchestration_v2_projection_threads \
             WHERE deleted_at IS NULL AND json_extract(payload_json,'$.lineage.parentThreadId') = ?1 \
             ORDER BY thread_id",
        )?;
        let rows: Vec<(String, Option<String>, i64)> = stmt
            .query_map([&curr], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (child_id, rel, is_side) in rows {
            if !seen.insert(child_id.clone()) {
                continue;
            }
            if rel.as_deref() == Some("subagent") {
                subagents.push(child_id.clone());
                queue.push_back(child_id);
            } else if is_side != 0 || matches!(rel.as_deref(), Some("sideChat" | "side_chat")) {
                side_chats.push(child_id.clone());
                queue.push_back(child_id);
            }
        }
    }
    Ok((subagents, side_chats))
}

fn stop_and_cancel_thread_runs(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    tid: &str,
) -> Result {
    let mut sub_input = CommitCommandInput {
        command_id: format!("{}:delstop:{tid}", input.command_id),
        command_type: "thread.stop".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: tid.to_owned(),
        occurred_at: input.occurred_at.clone(),
        actor_kind: input.actor_kind.clone(),
        events: Vec::new(),
        effects: Vec::new(),
        cancel_outbox: None,
        barrier_threads: Vec::new(),
    };
    let mut stop_fields = serde_json::Map::new();
    stop_fields.insert("stopDelegatedTasks".into(), json!(false));
    crate::event_sink::recovery::stop(tx, &mut sub_input, &stop_fields)?;
    input.events.extend(sub_input.events);
    let mut q_stmt = tx.prepare(
        "SELECT run_id, payload_json FROM orchestration_v2_projection_runs \
         WHERE thread_id=?1 AND status='queued'",
    )?;
    for row in q_stmt.query_map([tid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (_rid, raw) = row?;
        let mut run: Value = serde_json::from_str(&raw).map_err(reject)?;
        run["status"] = json!("cancelled");
        run["completedAt"] = json!(input.occurred_at);
        emit(input, tid, "run.updated", run, &input.occurred_at.clone());
    }
    let outbox_now = crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(&input.occurred_at);
    tx.execute(
        "UPDATE orchestration_v2_effect_outbox \
         SET status='cancelled', lease_owner=NULL, lease_expires_at=NULL, updated_at=?2, completed_at=?2 \
         WHERE thread_id=?1 AND status IN ('pending','running')",
        (tid, outbox_now.as_str()),
    )?;
    Ok(())
}

fn idle(tx: &Transaction<'_>, tid: &str) -> Result {
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status IN ('queued','pending','preparing','running','starting','waiting'))
        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending')
        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND status IN ('running','pending','waiting'))
        OR EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1 AND status IN ('running','pending'))",
        [tid],|r|r.get::<_,bool>(0))?{return Err(reject("Thread has unfinished work"));}
    Ok(())
}

pub(crate) fn delete_family(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    parent_state: &ThreadProjection,
) -> Result {
    let (live_subagents, mut side_chats) = collect_live_family(tx, &cmd.thread_id)?;
    let requested_subagents: Vec<String> = match cmd.command.fields.get("delegatedThreadIds") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| reject("Expected delegated thread IDs"))?;
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::with_capacity(arr.len());
            for id in arr {
                let child = id.as_str().ok_or_else(|| reject("Invalid child ID"))?;
                if !seen.insert(child) || child == cmd.thread_id {
                    return Err(reject("Duplicate thread deletion"));
                }
                if !live_subagents.iter().any(|live| live == child) {
                    return Err(reject("Delegated descendant set changed; please reconfirm"));
                }
                out.push(child.to_owned());
            }
            if !out.is_empty() && out.len() != live_subagents.len() {
                return Err(reject("Delegated descendant set changed; please reconfirm"));
            }
            out
        }
    };
    let mut delete_order = Vec::new();
    // Reverse BFS topological order: deepest children first, then sideChats, then parent.
    let sub_set: std::collections::HashSet<&str> =
        requested_subagents.iter().map(String::as_str).collect();
    for id in live_subagents.iter().rev() {
        if sub_set.contains(id.as_str()) {
            delete_order.push(id.clone());
        }
    }
    side_chats.reverse();
    for sc in side_chats {
        if !delete_order.contains(&sc) {
            delete_order.push(sc);
        }
    }
    delete_order.push(cmd.thread_id.clone());
    let deleted_set: std::collections::HashSet<String> = delete_order.iter().cloned().collect();
    for tid in &delete_order {
        stop_and_cancel_thread_runs(tx, input, tid)?;
        let mut t_state = if tid == &cmd.thread_id {
            parent_state.clone()
        } else {
            let raw: String = tx
                .query_row(
                    "SELECT payload_json FROM orchestration_v2_projection_threads \
                     WHERE thread_id=?1 AND deleted_at IS NULL",
                    [tid],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| reject("Descendant thread missing"))?;
            let mut st = ThreadProjection::empty(tid);
            st.exists = true;
            st.thread = serde_json::from_str(&raw).map_err(reject)?;
            st
        };
        t_state.runs.clear();
        t_state.messages.clear();
        let mut del_cmd = cmd.clone();
        del_cmd.thread_id = tid.clone();
        del_cmd.command.command_type = "thread.delete".into();
        del_cmd.command.fields.clear();
        if let Some(archived) = &t_state.thread.archived_at {
            del_cmd.command.fields.insert("archivedAt".into(), json!(archived));
        }
        let outcome = OrchestratorDecider::decide(&t_state, &del_cmd).map_err(reject)?;
        for mut event in outcome.events {
            event.base.id = format!("evt:{}:{}", cmd.command_id, input.events.len());
            input.events.push(event);
        }
        for mut effect in outcome.effects {
            effect.effect_id = format!("eff:{}:{}", cmd.command_id, input.effects.len());
            input.effects.push(effect);
        }
    }
    // Preserve fork history for live descendants not included in the delete set.
    let mut orphan_stmt = tx.prepare(
        "SELECT thread_id, payload_json FROM orchestration_v2_projection_threads \
         WHERE deleted_at IS NULL AND json_extract(payload_json,'$.lineage.parentThreadId') IS NOT NULL",
    )?;
    for row in orphan_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (oid, raw) = row?;
        if deleted_set.contains(&oid) {
            continue;
        }
        let mut orphan: Value = serde_json::from_str(&raw).map_err(reject)?;
        if orphan["lineage"]["parentThreadId"]
            .as_str()
            .is_some_and(|p| deleted_set.contains(p))
        {
            orphan["lineage"]["parentThreadId"] = Value::Null;
            orphan["updatedAt"] = json!(cmd.occurred_at);
            emit(input, &oid, "thread.metadata-updated", orphan, &cmd.occurred_at);
        }
    }
    Ok(())
}

pub(crate) fn apply(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
) -> Result {
    let f = &cmd.command.fields;
    let tid = &cmd.thread_id;
    if cmd.command.command_type == "agent-session.import" {
        return transcript(tx, input, cmd);
    }
    let source = f["source"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| reject("Missing source project"))?;
    let folder = f["folder"]
        .as_str()
        .ok_or_else(|| reject("Missing scratch folder"))?;
    let scratch = f["scratch"]
        .as_str()
        .ok_or_else(|| reject("Missing scratch root"))?;
    let raw=tx.query_row("SELECT t.payload_json,p.workspace_root FROM orchestration_v2_projection_threads t
        JOIN projection_projects p ON p.project_id=t.project_id WHERE t.thread_id=?1 AND t.project_id=?2 AND t.deleted_at IS NULL
        AND p.deleted_at IS NULL",
        (tid,source),|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?.ok_or_else(||reject("Scratch folder changed"))?;
    let thread: Value = serde_json::from_str(&raw.0).map_err(reject)?;
    let thread_folder = thread["worktreePath"].as_str().unwrap_or(raw.1.as_str());
    if !same_path(thread_folder, folder) {
        return Err(reject("Scratch folder changed"));
    }
    let now = &cmd.occurred_at;
    if cmd.command.command_type == "scratch.delete" {
        if !same_path(&raw.1, scratch)
            || thread["worktreePath"].as_str().is_none_or(|p| !same_path(p, folder))
            || !thread["branch"].is_null()
            || !thread["lineage"]["parentThreadId"].is_null()
        {
            return Err(reject("Scratch folder still in use"));
        }
        let mut state = ThreadProjection::empty(tid);
        state.exists = true;
        state.thread = serde_json::from_value(thread).map_err(reject)?;
        let (live_subs, _) = collect_live_family(tx, tid)?;
        let mut del_cmd = cmd.clone();
        del_cmd.command.command_type = "thread.delete".into();
        del_cmd.command.fields.clear();
        if let Some(req_ids) = f.get("delegatedThreadIds") {
            del_cmd.command.fields.insert("delegatedThreadIds".into(), req_ids.clone());
        } else if !live_subs.is_empty() {
            del_cmd.command.fields.insert("delegatedThreadIds".into(), json!(live_subs));
        }
        delete_family(tx, input, &del_cmd, &state)?;
        return Ok(());
    }
    if !same_path(&raw.1, scratch) && !same_path(&raw.1, folder) {
        return Err(reject("Thread does not belong to the scratch project"));
    }
    let target = f["target"]
        .as_str()
        .ok_or_else(|| reject("Missing project"))?;
    let mut stmt=tx.prepare("SELECT t.thread_id,t.payload_json,p.workspace_root FROM orchestration_v2_projection_threads t
        JOIN projection_projects p ON p.project_id=t.project_id WHERE p.deleted_at IS NULL
        AND t.deleted_at IS NULL AND json_extract(t.payload_json,'$.worktreePath') IS NOT NULL ORDER BY t.thread_id")?;
    let mut rows = Vec::new();
    for row in stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })? {
        let (id, payload_raw, root) = row?;
        if !same_path(&root, scratch) {
            continue;
        }
        let v: Value = serde_json::from_str(&payload_raw).map_err(reject)?;
        if v["worktreePath"].as_str().is_some_and(|wt| same_path(wt, folder)) {
            rows.push((id, payload_raw));
        }
    }
    if same_path(&raw.1, scratch) && !rows.iter().any(|(id, _)| id == tid) {
        return Err(reject("Scratch thread changed"));
    }
    for (id, _) in &rows {
        idle(tx, id)?;
    }
    let current=tx.query_row("SELECT project_id FROM projection_projects WHERE workspace_root=?1 AND deleted_at IS NULL",
        [folder],|r|r.get::<_,String>(0)).optional()?;
    if let Some(project) = current {
        if project != target {
            return Err(reject("Project ownership changed"));
        }
    } else {
        let title = f["title"].as_str().ok_or_else(|| reject("Missing title"))?;
        tx.execute("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES(?1,?2,?3,'[]',?4,?4)",(target,title,folder,now))?;
        let body = json!({"projectId":target,"title":title,"workspaceRoot":folder,"scripts":[],"createdAt":now,"updatedAt":now});
        let seq: i64 =
            tx.query_row(crate::event_sink_sql::NEXT_EVENT_SEQUENCE, [], |r| r.get(0))?;
        tx.execute("INSERT INTO orchestration_events(sequence,event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,command_id,actor_kind,payload_json,metadata_json,application_event_version)
            VALUES(?1,?2,'project',?3,1,'project.created',?4,?5,'user',?6,'{}',2)",
            (seq,format!("project:{}",cmd.command_id),target,now,&cmd.command_id,body.to_string()))?;
    }
    for (id, raw) in rows {
        let mut thread: Value = serde_json::from_str(&raw).map_err(reject)?;
        thread["projectId"] = json!(target);
        thread["worktreePath"] = Value::Null;
        thread["updatedAt"] = json!(now);
        tx.execute(
            "UPDATE scheduled_tasks SET project_id=?1,updated_at=?2 WHERE thread_id=?3",
            (target, now, &id),
        )?;
        tx.execute("UPDATE orchestration_v2_projection_threads SET project_id=?1,payload_json=?2 WHERE thread_id=?3",
            (target,thread.to_string(),&id))?;
        emit(input, &id, "thread.metadata-updated", thread, now);
    }
    Ok(())
}

fn transcript(
    tx: &Transaction<'_>,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
) -> Result {
    let f = &cmd.command.fields;
    let tid = &cmd.thread_id;
    let thread = &f["thread"];
    let project = key(thread, "projectId")?;
    let root = f["root"].as_str().ok_or_else(|| reject("Missing root"))?;
    let provider = &f["providerThread"];
    let pid = key(provider, "id")?;
    let driver = key(provider, "driver")?;
    let instance = key(provider, "providerInstanceId")?;
    let native = key(&provider["nativeThreadRef"], "nativeId")?;
    if thread["id"]!=*tid || provider["appThreadId"]!=*tid || thread["activeProviderThreadId"]!=pid ||
       !tx.query_row("SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 AND workspace_root=?2 AND deleted_at IS NULL)",(project,root),|r|r.get::<_,bool>(0))?{
        return Err(reject("Import project changed"));
    }
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1)
        OR EXISTS(SELECT 1 FROM orchestration_v2_deleted_thread_ids WHERE thread_id=?1)
        OR EXISTS(SELECT 1 FROM provider_session_runtime WHERE thread_id=?1)
        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?2 OR
           (provider_instance_id=?3 AND json_extract(payload_json,'$.nativeThreadRef.nativeId')=?4))",
        (tid,pid,instance,native),|r|r.get::<_,bool>(0))?{return Ok(());}
    input.actor_kind = "system".into();
    let at = key(thread, "updatedAt")?;
    emit(input, tid, "thread.created", thread.clone(), at);
    let rows = f["messages"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| reject("Missing history"))?;
    let mut exists = tx.prepare(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE message_id=?1)
        OR EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE turn_item_id=?2)",
    )?;
    for (i, m) in rows.iter().enumerate() {
        let role = key(m, "role")?;
        let text = key(m, "text")?;
        let date = key(m, "createdAt")?;
        let mid = format!("{tid}:{i:06}");
        let item = format!("agent-session-import:v2:turn-item:{mid}");
        if exists.query_row((&mid, &item), |r| r.get::<_, bool>(0))? {
            return Err(reject("Imported message id already exists"));
        }
        let user = role == "user";
        emit(
            input,
            tid,
            "message.updated",
            json!({"id":mid,"threadId":tid,"runId":null,"nodeId":null,"role":role,
            "text":text,"createdBy":if user{"user"}else{"agent"},"creationSource":"server","attachments":[],
            "streaming":false,"createdAt":date,"updatedAt":date}),
            date,
        );
        let mut p = json!({"id":item,"type":if user{"user_message"}else{"assistant_message"},"messageId":mid,
            "threadId":tid,"runId":null,"nodeId":null,"providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,
            "parentItemId":null,"ordinal":i+1,"status":"completed","title":null,"startedAt":date,"completedAt":date,"updatedAt":date,"text":text});
        if user {
            p["inputIntent"] = json!("turn_start");
            p["createdBy"] = json!("user");
            p["creationSource"] = json!("server");
            p["attachments"] = json!([]);
        } else {
            p["streaming"] = json!(false);
        }
        emit(input, tid, "turn-item.updated", p, date);
    }
    emit(input, tid, "provider-thread.updated", provider.clone(), at);
    let cursor = if driver == "claudeAgent" {
        json!({"threadId":tid,"resume":native})
    } else {
        json!({"threadId":native})
    };
    tx.execute("INSERT INTO provider_session_runtime(thread_id,provider_name,adapter_key,runtime_mode,status,last_seen_at,resume_cursor_json,runtime_payload_json,provider_instance_id)
        VALUES(?1,?2,?2,?3,'stopped',?4,?5,?6,?7)",(tid,driver,key(thread,"runtimeMode")?,at,cursor.to_string(),json!({"cwd":root}).to_string(),instance))?;
    Ok(())
}
