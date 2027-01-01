//! Record external Gemini work as a desktop-visible run without starting a provider.
//! Only the owning grant may advance a session or restore its Git snapshots.

use super::*;
use crate::{auth::random_hex, scheduled::worktree, workspace_roots::strip_verbatim};
use coop_mcp::registry::sha256_hex;
use coop_primitives::RuntimeMode;
use coop_vcs::{VcsEngine, checkpoint_ref_for_scope};
use direct::{Session, denied, now};
use rusqlite::OptionalExtension;
use std::path::Path;

#[path = "direct_resume.rs"]
mod resume;
#[path = "direct_checkpoint.rs"]
mod snapshots;

pub(super) use snapshots::checkpoint;
use snapshots::{capture, checkpoint_scope, owned_checkpoint, record, root_scope};

type Events = Vec<(&'static str, Value)>;

pub(super) fn tools() -> Vec<Tool> {
    let string = json!({"type":"string"});
    vec![Tool {
        name: "coop_direct_session",
        description: "Start: projectId or workspacePath, title, prompt. With threadId: resume (prompt), progress (returns stopped + userMessages, optionally posts message/plan), checkpoint, rollback (checkpointId), complete/fail (summary).",
        write: true,
        schema: json!({
            "type":"object","additionalProperties":false,"required":["action"],
            "properties":{
                "action":{"type":"string","enum":["start","resume","progress","checkpoint","rollback","complete","fail"]},
                "projectId":string,"workspacePath":string,"title":string,"prompt":string,
                "isolation":{"type":"string","enum":["root","worktree"]},
                "runtimeMode":{"type":"string","enum":["approval-required","auto-accept-edits","auto","full-access"]},
                "threadId":string,"message":string,"summary":string,"checkpointId":string,
                "requestId":string,"waitMs":{"type":"integer","minimum":0},
                "afterSequence":{"type":"integer","minimum":0},
                "plan":{"type":"array","minItems":1,"items":{"type":"object","additionalProperties":false,"required":["step","status"],
                    "properties":{"step":string,"subtitle":string,
                        "status":{"type":"string","enum":["pending","in_progress","completed"]}}}}
            }
        }),
        call: |ctx, scope, args| Box::pin(call(ctx, scope, args)),
    }]
}

fn required<'a>(args: &'a Value, field: &str) -> Result<&'a str, McpError> {
    args[field]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| error(format!("Missing or invalid {field}")))
}

// Bind the persisted run ID to this grant so a stop can still be acknowledged after eviction.
fn run_id(scope: &McpInvocationScope, thread: &str) -> String {
    let key = sha256_hex(&format!("{}\0{thread}", scope.request_namespace));
    format!("direct-run:{key}")
}

async fn call(ctx: &ExternalMcpContext, scope: &McpInvocationScope, args: Value) -> ResultValue {
    if [
        "presetId",
        "presetReadOnly",
        "presetBudget",
        "presetPrewarmToolGroups",
        "presetRuntimeModeCeiling",
        "presetInteractionModeCeiling",
    ]
    .iter()
    .any(|key| args.get(*key).is_some())
    {
        return Err(error("Direct sessions cannot use agent presets."));
    }
    let action = required(&args, "action")?;
    if matches!(action, "start" | "resume") {
        if ["modelSelection", "oneOffModelSelection", "options"]
            .iter()
            .any(|key| args.get(*key).is_some())
        {
            return Err(error(
                "Direct sessions use the external client's model and do not accept provider options.",
            ));
        }
        if action == "resume" {
            return resume::resume(ctx, scope, &args).await;
        }
        return start(ctx, scope, &args).await;
    }
    let id = required(&args, "threadId")?;
    let result = async {
        let s = direct::active(ctx, scope, id)?;
        if action == "rollback" {
            return rollback(ctx, scope, &s, &args).await;
        }
        let _gate = s.gate.lock().await;
        if !Arc::ptr_eq(&s, &direct::active(ctx, scope, id)?) {
            return Err(denied());
        }
        match action {
            "progress" => progress(ctx, &s, &args).await,
            "checkpoint" => {
                let _edits = ctx.shell.direct.edits.lock().await;
                checkpoint(ctx, &s, &args).await
            }
            "complete" => finish(ctx, &s, required(&args, "summary")?, "completed").await,
            "fail" => finish(ctx, &s, required(&args, "summary")?, "failed").await,
            _ => Err(error("Invalid session action")),
        }
    }
    .await;
    if action == "progress"
        && result.is_err()
        && let Some((run, _, status)) = resume::latest(ctx, id)?
        && matches!(status.as_str(), "interrupted" | "cancelled")
        && resume::owned_run(scope, id, &run)
    {
        thread(ctx, id)?;
        return Ok(
            json!({"threadId":id,"runId":run,"status":"stopped","stopped":true,
                "stopRequested":true,"userMessages":[]}),
        );
    }
    result
}

fn title(mut text: &str) -> Result<String, McpError> {
    const PREFIX: &str = "[Gemini Direct]";
    text = text.trim();
    while let Some((prefix, rest)) = text.split_at_checked(PREFIX.len())
        && prefix.eq_ignore_ascii_case(PREFIX)
    {
        text = rest.trim_start();
    }
    if text.is_empty() {
        return Err(error("Missing session title"));
    }
    Ok(format!("{PREFIX} {text}"))
}

async fn start(ctx: &ExternalMcpContext, scope: &McpInvocationScope, args: &Value) -> ResultValue {
    let client = scope.client.as_ref().ok_or_else(denied)?;
    let ceiling =
        serde_json::from_value(json!(client.narrowed_runtime_mode)).map_err(|_| denied())?;
    let mode = args
        .get("runtimeMode")
        .cloned()
        .map(serde_json::from_value::<RuntimeMode>)
        .transpose()
        .map_err(error)?
        .unwrap_or_default()
        .clamp_ceiling(ceiling);
    let title = title(required(args, "title")?)?;
    required(args, "prompt")?;
    plan_steps(args)?;
    let isolation = match args.get("isolation") {
        None => "root",
        Some(v) if v == "root" => "root",
        Some(v) if v == "worktree" => "worktree",
        _ => return Err(error("Invalid isolation")),
    };
    let lookup = match (args.get("projectId"), args.get("workspacePath")) {
        (Some(_), None) => json!({"projectId":required(args,"projectId")?}),
        (None, Some(_)) => json!({"path":required(args,"workspacePath")?}),
        _ => return Err(error("Provide exactly one of projectId and workspacePath")),
    };
    let project = tools_workspace::project(ctx, &lookup, lookup.get("path").is_some())?;
    let workspace = required(&project, "workspaceRoot")?;
    let home = ctx.shell.home_dir();
    let directory = Path::new(workspace);
    let thread = format!("thread_{}", random_hex(12));
    let checkout = if isolation == "worktree" {
        if crate::workspace_roots::is_scratch_project_root(home, workspace) {
            return Err(error("Scratch projects cannot use worktree isolation"));
        }
        if !VcsEngine::has_git_root_marker(directory) {
            return Err(error("Worktree isolation requires a Git root"));
        }
        let branch = format!("gemini-direct/{}", random_hex(12));
        let (path, sha, _) = worktree::direct_checkout(home, directory, &branch)
            .await
            .map_err(error)?;
        Some((path, branch, sha))
    } else {
        None
    };
    let path = checkout.as_ref().map(|(p, _, _)| p.as_str());
    let branch = checkout.as_ref().map(|(_, b, _)| b.as_str());
    let result = async {
        let root = Path::new(path.unwrap_or(workspace));
        tools_workspace::workspace_access::check_no_symlink_ancestors(root)?;
        let root = root.canonicalize().map_err(error)?;
        let s = Arc::new(Session::new(
            thread.clone(), run_id(scope, &thread), format!("direct-node:{}", random_hex(16)),
            scope.request_namespace.clone(), root, mode,
        ));
        let stamp = now();
        let model = json!({"instanceId":"antigravity","model":"gemini-direct","options":[]});
        let created = json!({
                "id":thread,"createdBy":"agent","creationSource":"mcp","projectId":project["projectId"],
                "title":title,"providerInstanceId":"antigravity","modelSelection":model,
                "runtimeMode":mode,"interactionMode":"default","branch":branch,"worktreePath":path,
                "activeProviderThreadId":null,"forkedFrom":null,"archivedAt":null,"deletedAt":null,
                "lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":thread},
                "createdAt":stamp,"updatedAt":stamp,"settledAt":null,"settledOverride":null,"lastVisitedAt":null
            });
        resume::begin(ctx,scope,s,args,&created,workspace,None).await
    }.await;
    if result.is_err()
        && let Some((dest, branch, sha)) = &checkout
    {
        worktree::rollback(directory, dest, branch, sha).await;
    }
    result
}

fn conversation(events: &mut Events, s: &Session, id: &str, text: &str, phase: Option<&str>) {
    let stamp = now();
    let role = if phase.is_some() { "assistant" } else { "user" };
    events.push((
        "message.updated",
        json!({
            "id":id,"threadId":s.thread,"runId":s.run,"nodeId":s.node,"role":role,"text":text,
            "attachments":[],"streaming":false,"createdBy":"agent","creationSource":"mcp",
            "createdAt":stamp,"updatedAt":stamp
        }),
    ));
    let fields = match phase {
        Some(phase) => json!({"type":"assistant_message","phase":phase,"messageId":id,
            "text":text,"streaming":false,"attachments":[]}),
        None => json!({"type":"user_message","messageId":id,"createdBy":"agent",
            "creationSource":"mcp","inputIntent":"turn_start","text":text,"attachments":[]}),
    };
    events.push(("turn-item.updated", direct::item(s, fields)));
}

async fn progress(ctx: &ExternalMcpContext, s: &Session, args: &Value) -> ResultValue {
    let steps = plan_steps(args)?;
    let after = args["afterSequence"].as_i64().filter(|n| *n >= 0);
    if args.get("afterSequence").is_some() && after.is_none() {
        return Err(error("Invalid afterSequence"));
    }
    let mut events = Vec::new();
    if args.get("message").is_some() {
        let text = required(args, "message")?;
        conversation(&mut events, s, &random_hex(16), text, Some("commentary"));
    } else if steps.is_empty() {
        let sequence = i64::try_from(ctx.shell.current_sequence()).map_err(error)?;
        return tools_thread_inspect::progress_page(ctx, s, after, sequence);
    }
    events.extend(plan_events(ctx, s, steps)?);
    let sequence = direct::commit(ctx, s, events).await?;
    tools_thread_inspect::progress_page(ctx, s, after, sequence)
}

fn plan_steps(args: &Value) -> Result<Vec<Value>, McpError> {
    let Some(plan) = args.get("plan") else {
        return Ok(Vec::new());
    };
    let rows = plan
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| error("Invalid plan"))?;
    let mut steps = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let text = required(row, "step")?.trim();
        let status = match required(row, "status")? {
            "in_progress" => "running",
            v @ ("pending" | "completed") => v,
            _ => return Err(error("Invalid plan status")),
        };
        let mut step = json!({"id":(index+1).to_string(),"text":text,"status":status});
        if let Some(value) = row.get("subtitle") {
            let subtitle = value.as_str().ok_or_else(|| error("Invalid subtitle"))?;
            step["subtitle"] = json!(subtitle.trim());
        }
        steps.push(step);
    }
    Ok(steps)
}

fn plan_events(
    ctx: &ExternalMcpContext,
    s: &Session,
    mut steps: Vec<Value>,
) -> Result<Events, McpError> {
    if steps.is_empty() {
        return Ok(Vec::new());
    }
    // One stable item per run. The direct transaction assigns and preserves its ordinal.
    let node = format!("node:mcp:{}", s.run);
    let plan = format!("plan:mcp:{}", s.run);
    let item = format!("item:mcp:{}", s.run);
    let (stamp, old) = ctx
        .shell
        .sqlite()
        .read(|db| {
            let (stamp, raw): (String, String) = db.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'), coalesce((SELECT payload_json
             FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
               AND run_id=?2 AND turn_item_id=?3 AND type='todo_list'),'null')",
                (&s.thread, &s.run, &item),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let old: Value = serde_json::from_str(&raw).unwrap_or_default();
            Ok((stamp, old))
        })
        .map_err(error)?;
    crate::mcp_tools::plan_durations(&ctx.shell, &old, &mut steps, &stamp)?;
    let done = steps.iter().all(|step| step["status"] == "completed");
    let status = if done { "completed" } else { "running" };
    let native = json!({"driver":"antigravity","nativeId":format!("mcp:task_plan:{}",s.run),"strength":"weak"});
    let started = old["startedAt"].as_str().unwrap_or(&stamp);
    let child = json!({"id":node,"threadId":s.thread,"runId":s.run,"kind":"todo_list",
        "rootNodeId":s.node,"parentNodeId":s.node,"countsForRun":false,"runtimeRequestId":null,
        "checkpointScopeId":null,"providerThreadId":null,"providerTurnId":null,"status":status,
        "nativeItemRef":native,"startedAt":started,"completedAt":done.then_some(&stamp)});
    let card = json!({"id":item,"threadId":s.thread,"runId":s.run,"nodeId":node,"type":"todo_list",
        "planId":plan,"steps":steps,"parentItemId":null,"title":null,"updatedAt":stamp,
        "providerThreadId":null,"providerTurnId":null,"status":status,"nativeItemRef":native,
        "startedAt":started,"completedAt":done.then_some(&stamp)});
    let artifact = json!({"id":plan,"threadId":s.thread,"runId":s.run,"nodeId":node,
        "kind":"todo_list","steps":steps,"status":if done {"completed"} else {"active"}});
    Ok(vec![
        ("node.updated", child),
        ("plan.updated", artifact),
        ("turn-item.updated", card),
    ])
}

async fn rollback(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    s: &Session,
    args: &Value,
) -> ResultValue {
    let id = required(args, "checkpointId")?;
    let reference = owned_checkpoint(ctx, s, id)?;
    let prompt = format!(
        "Restore {} to {id}? This replaces local changes and can remove untracked files.",
        s.root.display()
    );
    if let Some(pending) = direct::approve(ctx, s, args, "file-change", &prompt).await? {
        return Ok(pending);
    }
    let _gate = s.gate.lock().await;
    if direct::active(ctx, scope, &s.thread)?.run != s.run {
        return Err(denied());
    }
    if owned_checkpoint(ctx, s, id)? != reference {
        return Err(denied());
    }
    tools_direct_exec::shutdown(s).await;
    let _edits = ctx.shell.direct.edits.lock().await;
    if direct::active(ctx, scope, &s.thread)?.run != s.run {
        return Err(denied());
    }
    VcsEngine::new()
        .restore_checkpoint_checked(&strip_verbatim(&s.root), &reference, |name| {
            let Ok(path) = tools_workspace::workspace_access::edit_path(&s.root, name) else {
                return false;
            };
            // Never validate a normalized alias and then restore a different Git path.
            if path != s.root.join(name) {
                return false;
            }
            match std::fs::symlink_metadata(&path) {
                Ok(_) => crate::mobile_files_fs::open_regular_nofollow(&path).is_ok(),
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            }
        })
        .await
        .map_err(|err| match err {
            coop_vcs::VcsError::InvalidPath { .. } => McpError::Forbidden {
                reason: "Rollback blocked: protected path or unsafe Git restore plan".into(),
            },
            other => error(other),
        })?;
    let restored = checkpoint(ctx, s, &Value::Null).await?;
    direct::activity(
        ctx,
        s,
        json!({"type":"system_notice","level":"info",
        "message":format!("Restored {id}")}),
    )
    .await?;
    Ok(
        json!({"threadId":s.thread,"checkpointId":id,"status":"restored",
        "restoredCheckpointId":restored["checkpointId"]}),
    )
}

async fn finish(ctx: &ExternalMcpContext, s: &Session, text: &str, status: &str) -> ResultValue {
    tools_direct_exec::shutdown(s).await;
    let (run, node): (String, String) = ctx
        .shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
                "SELECT r.payload_json,n.payload_json FROM orchestration_v2_projection_runs r
                 JOIN orchestration_v2_projection_nodes n ON n.thread_id=r.thread_id AND n.run_id=r.run_id
                 WHERE r.thread_id=?1 AND r.run_id=?2 AND n.node_id=?3 AND r.status='running'",
                (&s.thread, &s.run, &s.node),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .map_err(error)?;
    let mut run: Value = serde_json::from_str(&run)?;
    let mut node: Value = serde_json::from_str(&node)?;
    let mut events = vec![];
    let mut warning = None;
    let _edits = ctx.shell.direct.edits.lock().await;
    if let Some(scope) = node["checkpointScopeId"].as_str() {
        let ordinal = run["ordinal"].as_u64().ok_or_else(denied)?;
        match snapshots::terminal(ctx, s, scope, ordinal).await {
            Ok(cp) => {
                run["checkpointId"] = cp["id"].clone();
                record(&mut events, s, cp);
            }
            Err(_) => {
                warning = Some("Final Git checkpoint unavailable");
                events.push((
                    "turn-item.updated",
                    direct::item(s, json!({"type":"system_notice","message":warning})),
                ));
            }
        }
    }
    conversation(&mut events, s, &random_hex(16), text, Some("final_answer"));
    if status == "failed" {
        let failure = json!({"class":"unknown","code":"direct_worker_failed","retryable":null,
            "message":"Gemini Direct reported a failure. See the final message for details."});
        let fields = json!({"type":"error","status":"failed","failure":failure});
        events.push(("turn-item.updated", direct::item(s, fields)));
    }
    let stamp = now();
    for row in [&mut run, &mut node] {
        row["status"] = json!(status);
        row["completedAt"] = json!(stamp);
    }
    let checkpoint = run["checkpointId"].clone();
    events.extend([("node.updated", node), ("run.updated", run)]);
    let sequence = direct::commit(ctx, s, events).await?;
    ctx.shell.direct.stop_session(s);
    Ok(
        json!({"threadId":s.thread,"runId":s.run,"status":status,"sequence":sequence,
        "checkpointId":checkpoint,"warning":warning}),
    )
}
