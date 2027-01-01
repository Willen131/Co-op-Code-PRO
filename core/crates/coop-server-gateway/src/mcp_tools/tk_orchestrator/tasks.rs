use super::*;

#[path = "cancel.rs"]
pub(super) mod cancel;
#[path = "progress.rs"]
mod progress;
#[path = "task_snapshot.rs"]
mod task_snapshot;

pub(super) const MAX_DELEGATE_WAIT_MS: u64 = 45_000;
pub(super) const MAX_TASK_WAIT_MS: u64 = 3_600_000;
const DEFAULT_WAIT_MS: u64 = 30_000;

#[cfg(test)]
#[test]
fn four_next_states_and_visible_summary_history() -> Result<(), McpError> {
    let mut task =
        json!({"id":"task","threadId":"p","childThreadId":"c","approvalDelegation":"parent"});
    let mut child = json!({
        "thread":{"id":"c","lineage":{"relationshipToParent":"subagent","parentThreadId":"p"}},
        "runs":[
            {"threadId":"c","id":"old","delegatedTaskId":"task","status":"completed"},
            {"threadId":"c","id":"hidden","delegatedTaskId":"task","status":"rolled_back"},
            {"threadId":"c","id":"new","delegatedTaskId":"task","status":"running","providerInstanceId":"codex"}
        ],
        "nodes":[{"threadId":"c","id":"root","runId":"new"}],
        "messages":[
            {"threadId":"c","runId":"old","role":"assistant","text":"答".repeat(4000)},
            {"threadId":"c","runId":"hidden","role":"assistant","text":"do not leak"}
        ]
    });
    let active = status(&task, &child, true)?;
    assert_eq!(active["latestTerminalRunId"], "old");
    assert!(active["summary"].is_null());
    let latest = required(&active, "latestTerminalSummary")?;
    assert!(latest.starts_with('答') && latest.len() <= 8192 && latest.contains("truncated"));
    assert!(required(&active, "next")?.contains("Do not poll"));
    child["runtimeRequests"] = json!([{
        "id":"req","status":"pending","nodeId":"root","kind":"permission",
        "responseCapability":{"type":"local_approval"},
        "parentReview":{"status":"reviewing","parentThreadId":"p"}
    }]);
    let approval = status(&task, &child, true)?;
    assert_eq!(approval["pendingApproval"]["kind"], "permission");
    assert!(required(&approval, "next")?.contains("coop_child_approval"));
    assert!(required(&status(&task, &child, false)?, "next")?.contains("user"));
    let mut taken = child["runtimeRequests"][0].clone();
    taken["id"] = json!("taken");
    taken["parentReview"]["status"] = json!("escalated");
    child["runtimeRequests"] = json!([taken, child["runtimeRequests"][0]]);
    assert_eq!(
        status(&task, &child, true)?["pendingApproval"]["requestId"],
        "req"
    );
    assert_eq!(
        status(&task, &child, false)?["pendingApproval"]["requestId"],
        "taken"
    );
    child["runtimeRequests"] = json!([child["runtimeRequests"][0], {
        "id":"question","nodeId":"root","status":"pending",
        "kind":"user_input","responseCapability":{"type":"live"}}]);
    let question = status(&task, &child, true)?;
    assert!(required(&question, "next")?.contains("coop_pending_request"));
    child["runs"][2]["status"] = json!("rolled_back");
    task["status"] = json!("cancelled");
    task["result"] = json!("do not leak");
    let rolled = status(&task, &child, true)?;
    assert!(rolled["summary"].is_null());
    assert_eq!(rolled["latestTerminalRunId"], "old");
    assert!(required(&rolled, "next")?.contains("coop_thread_read"));
    child["runs"][2]["status"] = json!("completed");
    child["messages"][1] =
        json!({"threadId":"c","runId":"new","role":"assistant","text":"新".repeat(4000)});
    let done = status(&task, &child, true)?;
    assert!(done["latestTerminalSummary"].is_null());
    let summary = required(&done, "summary")?;
    assert!(summary.starts_with('新') && summary.len() <= 8192 && summary.contains("truncated"));
    assert!(required(&done, "next")?.contains("Integrate summary"));
    Ok(())
}

#[cfg(test)]
#[test]
fn terminal_task_without_output_suggests_inspection_or_retry() -> Result<(), McpError> {
    for state in ["completed", "failed", "interrupted", "cancelled"] {
        let mut task = json!({"id":"task","threadId":"p","childThreadId":"c",
            "status":state,"result":" \t\n"});
        let mut child = json!({
            "thread":{"id":"c","lineage":{"relationshipToParent":"subagent","parentThreadId":"p"}},
            "runs":[{"threadId":"c","id":"run","delegatedTaskId":"task",
                     "status":state,"providerInstanceId":"codex"}],
            "messages":[]
        });
        let cached = status(&task, &child, false)?;
        assert_eq!(cached["status"], state);
        assert!(cached["summary"].is_null());
        let next = required(&cached, "next")?;
        assert!(next.contains("ended without assistant output"));
        assert!(next.contains("coop_thread_read") && next.contains("delegate the task again"));
        assert!(!next.contains("Integrate summary"));

        task["result"] = json!("cached output");
        assert_eq!(status(&task, &child, false)?["summary"], "cached output");
        for text in [Value::Null, json!(""), json!(" \n\u{3000}")] {
            child["messages"] =
                json!([{"threadId":"c","runId":"run","role":"assistant","text":text}]);
            assert_eq!(status(&task, &child, false)?, cached);
        }
    }
    Ok(())
}

pub(super) fn terminal(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("completed" | "failed" | "cancelled" | "interrupted")
    )
}

fn owned(shell: &ShellStore, parent: &str, id: &str) -> ResultValue {
    let raw = shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
                "SELECT s.payload_json FROM orchestration_v2_projection_subagents s
         JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id
         JOIN orchestration_v2_projection_threads p ON p.thread_id=s.thread_id AND p.project_id=c.project_id
         WHERE s.thread_id=?1 AND s.subagent_id=?2 AND s.origin='app_owned'
           AND p.deleted_at IS NULL AND c.deleted_at IS NULL AND c.thread_id<>s.thread_id
           AND json_extract(s.payload_json,'$.childThreadId')=c.thread_id
           AND json_extract(c.payload_json,'$.lineage.parentThreadId')=s.thread_id
           AND json_extract(c.payload_json,'$.lineage.relationshipToParent')='subagent'",
                [parent, id],
                |row| row.get::<_, String>(0),
            )?)
        })
        .map_err(|_| denied())?;
    let task: Value = serde_json::from_str(&raw).map_err(|_| denied())?;
    if task["origin"] != "app_owned"
        || task["id"] != id
        || task["threadId"] != parent
        || task.get("remoteChild").is_some()
    {
        return Err(denied());
    }
    Ok(task)
}

fn summary(task: &Value, child: &Value, run: &Value, cacheable: bool) -> Value {
    if !terminal(&run["status"]) || !run["id"].is_string() {
        return Value::Null;
    }
    let text = child["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|m| {
            m["threadId"] == task["childThreadId"]
                && m["runId"] == run["id"]
                && m["role"] == "assistant"
                && m["streaming"] != true
        })
        .map(|m| &m["text"])
        .or_else(|| (cacheable && task["status"] == run["status"]).then(|| &task["result"]))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    match (text, task["childThreadId"].as_str()) {
        (Some(text), Some(tid)) => {
            Value::String(coop_server_runtime::EventSink::task_summary(text, tid))
        }
        _ => Value::Null,
    }
}

fn status(task: &Value, child: &Value, parent_review: bool) -> ResultValue {
    let id = required(task, "id")?;
    let tid = required(task, "childThreadId")?;
    let thread = &child["thread"];
    if thread["id"] != tid
        || thread["lineage"]["parentThreadId"] != task["threadId"]
        || thread["lineage"]["relationshipToParent"] != "subagent"
    {
        return Err(denied());
    }
    let runs = child["runs"].as_array().ok_or_else(denied)?;
    let mut matching = runs
        .iter()
        .rev()
        .filter(|r| r["threadId"] == tid && r["delegatedTaskId"] == id);
    let run = matching.next().ok_or_else(denied)?;
    let run_id = required(run, "id")?;
    let status = match run["status"].as_str() {
        Some("preparing") => "running",
        Some("rolled_back") => "cancelled",
        Some(
            s @ ("queued" | "starting" | "running" | "waiting" | "completed" | "failed"
            | "cancelled" | "interrupted"),
        ) => s,
        _ => return Err(invalid("Invalid task state.")),
    };
    let done = terminal(&json!(status));
    let unique = matching.clone().next().is_none();
    let previous = if terminal(&run["status"]) {
        Some(run)
    } else {
        matching.find(|r| terminal(&r["status"]))
    };
    let pending = runs.iter().any(|r| {
        r["threadId"] == tid
            && r["ordinal"].as_u64() > run["ordinal"].as_u64()
            && !terminal(&r["status"])
            && r["status"] != "rolled_back"
            && !(r["status"] == "queued" && r["queueHeld"] == true)
    });
    let nested = child["subagents"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|s| s["threadId"] == tid && s["origin"] == "app_owned" && !terminal(&s["status"]))
    });
    let run_nodes = child["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["runId"] == run_id && n["threadId"] == tid)
        .filter_map(|n| n["id"].as_str())
        .collect::<std::collections::HashSet<_>>();
    let requests = child["runtimeRequests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            !done
                && r.get("threadId").is_none_or(|v| v == tid)
                && r["nodeId"]
                    .as_str()
                    .is_some_and(|node| run_nodes.contains(node))
                && r["status"] == "pending"
                && matches!(
                    r["responseCapability"]["type"].as_str(),
                    Some("live" | "local_approval")
                )
        });
    let question = requests
        .clone()
        .any(|r| r["kind"] == "user_input" && r["responseCapability"]["type"] == "live");
    let reviewable = |req: &Value| {
        parent_review
            && task["approvalDelegation"] == "parent"
            && req["parentReview"]["status"] == "reviewing"
            && req["parentReview"]["parentThreadId"] == task["threadId"]
    };
    // A user takeover of one request must not hide other pending parent reviews.
    let approval = requests
        .filter(|r| {
            r["id"].is_string()
                && matches!(
                    r["kind"].as_str(),
                    Some("command" | "file-change" | "permission")
                )
        })
        .min_by_key(|r| !reviewable(r));
    let latest = previous
        .filter(|r| r["id"] != run_id)
        .map(|r| summary(task, child, r, false));
    let summary = summary(task, child, run, unique);
    let next = if run["status"] == "rolled_back" {
        "This run was rolled back. Call coop_thread_read on childThreadId to inspect the visible history."
    } else if done && summary.is_null() {
        "The task ended without assistant output. Call coop_thread_read on childThreadId to investigate or delegate the task again."
    } else if done {
        "Integrate summary now or call coop_thread_read on childThreadId for full output."
    } else if question {
        "Call coop_pending_request now to read the child's question or ask the user."
    } else if let Some(req) = approval {
        if reviewable(req) {
            "Call coop_child_approval with action=list to review the pending request."
        } else {
            "Wait for the user's approval. Do not poll task_status or sleep."
        }
    } else if task["completionDelivery"]["state"] == "disposed" {
        "Continue other work or end this turn. Do not poll task_status or sleep."
    } else {
        "Continue other work or end this turn for automatic wake-up. Do not poll task_status or sleep."
    };
    let approval = approval.map(|r| json!({"requestId":r["id"],"kind":r["kind"],"runId":run_id}));
    let provider = required(run, "providerInstanceId")?;
    let mut result = json!({
        "taskId":id,"childThreadId":tid,"childRunId":run_id,"childNodeId":id,"status":status,
        "workState":if !done {"working"} else if nested || pending {"waiting_for_children"} else {"result_available"},
        "hasPendingChildRuns":pending,
        "latestTerminalRunId":previous.map(|r|&r["id"]),"latestTerminalStatus":previous.map(|r|&r["status"]).filter(|s|terminal(s)),
        "latestTerminalSummary":latest,"latestTerminalResultContextTransferId":null,"next":next,
        "providerInstanceId":provider,"model":run["modelSelection"]["model"].as_str().or_else(||task["model"].as_str()),
        "summary":summary,"resultContextTransferId":null,"hasPendingQuestion":question,"pendingApproval":approval,"waitTimedOut":false
    });
    if let Some(warnings) = task.get("pathOverlapWarnings") {
        result["pathOverlapWarnings"] = warnings.clone();
    }
    if let Some(info) = task.get("worktree") {
        result["worktree"] = info.clone();
        result["worktree"]["bound"] = json!(
            thread["worktreePath"] == info["worktreePath"] && thread["branch"] == info["branch"]
        );
    }
    Ok(result)
}

pub(super) async fn handle(
    services: &Services,
    scope: &McpInvocationScope,
    id: &str,
) -> ResultValue {
    let shell = services.shell.as_deref().ok_or_else(denied)?;
    let caller = scope.thread.as_ref().ok_or_else(denied)?;
    let task = owned(shell, &caller.thread_id, id)?;
    let tid = required(&task, "childThreadId")?;
    if tid != tid.trim() {
        return Err(denied());
    }
    let parent_review = !caller.subagent
        && !caller.read_only
        && task["approvalDelegation"] == "parent"
        && services
            .require_live_caller_thread(scope)
            .await
            .is_ok_and(|p| p["runtimeMode"] == "full-access" && p["interactionMode"] == "default");
    let store = services.shell.clone().ok_or_else(denied)?;
    let result =
        tokio::task::spawn_blocking(move || task_snapshot::read(&store, &task, parent_review))
            .await
            .map_err(|_| denied())??;
    // The child can finish between the ownership check and the projection read.
    if terminal(&result["status"])
        && matches!(
            owned(shell, &caller.thread_id, id)?["completionDelivery"]["state"].as_str(),
            Some("pending" | "claimed")
        )
    {
        let observer = live_run(shell, caller)?;
        shell.dispatch_command(&json!({"type":"delegated_task.completion-delivery.acknowledge","parentThreadId":caller.thread_id,
            "commandId":random_hex(16),"taskId":id,"observedByRunId":observer["id"]})).map_err(|_|invalid("Task acknowledgment failed."))?;
    }
    Ok(result)
}

pub(super) async fn wait(
    services: &Services,
    scope: &McpInvocationScope,
    id: &str,
    timeout: Option<&Value>,
    max_wait_ms: u64,
) -> ResultValue {
    let shell = services.shell.as_deref().ok_or_else(denied)?;
    let caller = scope.thread.as_ref().ok_or_else(denied)?;
    let task = owned(shell, &caller.thread_id, id)?;
    let millis = match timeout {
        Some(v) => v
            .as_u64()
            .filter(|ms| (1..=max_wait_ms).contains(ms))
            .ok_or_else(|| invalid("Invalid task wait timeout."))?,
        None => DEFAULT_WAIT_MS,
    };
    // Subscribe before inspecting either projection, so a fast terminal write cannot be missed.
    let mut rx = shell.subscribe_thread(required(&task, "childThreadId")?);
    let mut parent = shell.subscribe_thread(&caller.thread_id);
    let original = live_run(shell, caller)?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(millis);
    let mut expired = false;
    loop {
        if live_run(shell, caller)?["id"] != original["id"] {
            return Err(denied());
        }
        let mut state = handle(services, scope, id).await?;
        if terminal(&state["status"])
            || state["hasPendingQuestion"] == true
            || state["pendingApproval"].is_object()
        {
            return Ok(state);
        }
        if expired {
            state["waitTimedOut"] = Value::Bool(true);
            return Ok(state);
        }
        loop {
            let received = tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => {
                    expired = true;
                    break;
                }
                event = rx.recv() => event,
                event = parent.recv() => event,
            };
            use tokio::sync::broadcast::error::RecvError;
            match received {
                Ok(row)
                    if matches!(
                        row.event.event_type.as_str(),
                        "run.updated"
                            | "runtime-request.updated"
                            | "thread.deleted"
                            | "thread.archived"
                    ) =>
                {
                    break;
                }
                Ok(_) => continue,
                Err(RecvError::Lagged(_)) => break,
                Err(RecvError::Closed) => return Err(invalid("Task event stream unavailable.")),
            }
        }
    }
}
