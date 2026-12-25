use super::*;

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
         WHERE s.thread_id=?1 AND s.subagent_id=?2 AND s.origin='app_owned'
           AND c.deleted_at IS NULL AND c.thread_id<>s.thread_id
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

fn status(task: &Value, child: &Value) -> ResultValue {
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
    let previous = if done {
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
    let requests = child["runtimeRequests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            !done
                && r.get("threadId").is_none_or(|v| v == tid)
                && child["nodes"].as_array().is_some_and(|nodes| {
                    nodes.iter().any(|n| {
                        n["id"] == r["nodeId"] && n["runId"] == run_id && n["threadId"] == tid
                    })
                })
                && r["status"] == "pending"
                && r["responseCapability"]["type"] == "live"
        });
    let question = requests.clone().any(|r| r["kind"] == "user_input");
    let approval = requests
        .filter(|r| r["kind"] != "user_input")
        .find_map(|r| {
            Some(json!({
                "requestId":r["id"].as_str()?,"kind":r["kind"].as_str()?,"runId":run_id
            }))
        });
    let summary = if done && task["status"] == status && task["result"].is_string() {
        task["result"].clone()
    } else if done && run["status"] != "rolled_back" {
        child["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|m| {
                m["threadId"] == tid
                    && m["runId"] == run_id
                    && m["role"] == "assistant"
                    && m["streaming"] != true
            })
            .map_or(Value::Null, |m| m["text"].clone())
    } else {
        Value::Null
    };
    let provider = required(run, "providerInstanceId")?;
    let mut result = json!({
        "taskId":id,"childThreadId":tid,"childRunId":run_id,"childNodeId":id,"status":status,
        "workState":if !done {"working"} else if nested || pending {"waiting_for_children"} else {"result_available"},
        "hasPendingChildRuns":pending,
        "latestTerminalRunId":previous.map(|r|&r["id"]),"latestTerminalStatus":previous.map(|r|&r["status"]).filter(|s|terminal(s)),
        "latestTerminalSummary":null,"latestTerminalResultContextTransferId":null,
        "providerInstanceId":provider,"model":run["modelSelection"]["model"].as_str().or_else(||task["model"].as_str()),
        "summary":summary,"resultContextTransferId":null,"hasPendingQuestion":question,"pendingApproval":approval,"waitTimedOut":false
    });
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
    shell: &ShellStore,
    scope: &McpInvocationScope,
    caller: &McpThreadScope,
    id: &str,
    cancel: bool,
) -> ResultValue {
    let task = owned(shell, &caller.thread_id, id)?;
    let tid = required(&task, "childThreadId")?;
    if tid != tid.trim() {
        return Err(denied());
    }
    let child = {
        let store = services.shell.clone().ok_or_else(denied)?;
        let thread = tid.to_owned();
        tokio::task::spawn_blocking(move || store.thread_projection(&thread))
            .await
            .map_err(|_| denied())?
            .map_err(|_| denied())?
    };
    let result = status(&task, &child)?;
    if !cancel {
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
        return Ok(result);
    }
    if terminal(&result["status"]) {
        return Ok(json!({"taskId":id,"status":result["status"]}));
    }
    services.require_writes_thread(scope, tid).await?;
    // Stopping a subtree also requires authorizing and stopping every descendant.
    if child["subagents"]
        .as_array()
        .is_none_or(|rows| rows.iter().any(|s| !terminal(&s["status"])))
        || child["runs"].as_array().is_none_or(|rows| {
            rows.iter().any(|r| {
                r["id"] != result["childRunId"]
                    && !terminal(&r["status"])
                    && r["status"] != "rolled_back"
            })
        })
    {
        return Err(invalid("Cannot cancel a task with other pending work."));
    }
    let run_id = required(&result, "childRunId")?;
    if result["status"] == "queued" {
        queue::write(shell, tid, &json!({"action":"cancel","queuedRunId":run_id}))?;
    } else {
        shell
            .force_stop(&json!({"threadId":tid,"runId":run_id}))
            .map_err(|_| invalid("Cannot cancel this task."))?;
    }
    Ok(json!({"taskId":id,"status":"cancel_requested"}))
}
