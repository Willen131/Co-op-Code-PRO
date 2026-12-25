//! The same preparation attempt is retained across retries.
use super::*;

const INPUT: &str = "Preparing workspace";
const FAILURE: &str = "workspace_preparation_failed";

pub(super) fn decide(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<DecisionOutcome, OrchestratorError> {
    let ty = cmd.command.command_type.as_str();
    let retry = ty == "prepared-run.retry";
    let fields = &cmd.command.fields;
    let run = state
        .runs
        .iter()
        .find(|r| {
            fields.get("runId") == Some(&r["id"])
                && r["threadId"] == cmd.thread_id
                && r["status"] == if retry { "failed" } else { "preparing" }
        })
        .ok_or_else(|| invalid("run not awaiting preparation"))?;
    let (mut attempt, mut node) = start::execution(state, run)?;
    let provider = state
        .provider_threads
        .iter()
        .find(|p| p["id"] == run["providerThreadId"])
        .ok_or_else(|| invalid("missing provider thread"))?;
    let mut setup = state
        .turn_items
        .iter()
        .find(|i| {
            i["runId"] == run["id"] && i["type"] == "command_execution" && i["input"] == INPUT
        })
        .ok_or_else(|| invalid("missing preparation item"))?
        .clone();
    let now = json!(cmd.occurred_at);
    let mut updated = run.clone();
    let mut events = Vec::new();
    let mut emit = |ty, payload| events.push(event(cmd, events.len(), run, ty, payload));
    setup["updatedAt"] = now.clone();
    match ty {
        "prepared-run.progress" => {
            setup["title"] = match fields.get("phase").and_then(Value::as_str) {
                Some("worktree") => json!("Preparing worktree"),
                Some("setup") => json!("Starting setup script"),
                _ => return Err(invalid("invalid phase")),
            };
            emit("turn-item.updated", setup);
        }
        "prepared-run.fail" => {
            let mut failure = fields
                .get("failure")
                .filter(|v| v["message"].is_string())
                .ok_or_else(|| invalid("invalid failure"))?
                .clone();
            failure["code"] = json!(FAILURE);
            let ordinal = state
                .turn_items
                .iter()
                .filter_map(|i| i["ordinal"].as_i64())
                .max()
                .unwrap_or(-1)
                .checked_add(1)
                .ok_or_else(|| invalid("invalid turn ordinal"))?;
            for record in [&mut attempt, &mut node, &mut setup, &mut updated] {
                record["status"] = json!("failed");
                record["completedAt"] = now.clone();
            }
            setup["title"] = json!("Workspace preparation failed");
            setup["output"] = failure["message"].clone();
            setup["exitCode"] = json!(1);
            emit("run-attempt.updated", attempt);
            emit("node.updated", node);
            emit("turn-item.updated", setup);
            emit(
                "turn-item.updated",
                json!({
                    "id":format!("workspace-preparation-failure:{}",run["id"].as_str().ok_or_else(||invalid("invalid run id"))?),
                    "threadId":cmd.thread_id,"runId":run["id"],"nodeId":run["rootNodeId"],"providerThreadId":provider["id"],
                    "providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"status":"failed",
                    "title":"Workspace preparation failed","startedAt":now,"completedAt":now,"updatedAt":now,
                    "type":"error","failure":failure
                }),
            );
            emit("run.updated", updated);
            for queued in state
                .runs
                .iter()
                .filter(|r| r["status"] == "queued" && r["queueHeld"] != true)
            {
                let mut held = queued.clone();
                held["queueHeld"] = json!(true);
                events.push(event(cmd, events.len(), queued, "run.updated", held));
            }
        }
        "prepared-run.retry" => {
            if run["workspacePreparation"].is_null() || state.active_run().is_some() {
                return Err(invalid("cannot retry workspace setup"));
            }
            let mut failure = state
                .turn_items
                .iter()
                .find(|i| {
                    i["runId"] == run["id"]
                        && i["type"] == "error"
                        && i["status"] == "failed"
                        && i["failure"]["code"] == FAILURE
                })
                .ok_or_else(|| invalid("no failed preparation to retry"))?
                .clone();
            failure["updatedAt"] = now;
            failure["status"] = json!("cancelled");
            emit("turn-item.updated", failure);
            if let Some(map) = setup.as_object_mut() {
                for key in ["exitCode", "output", "outputIndicatesFailure"] {
                    map.remove(key);
                }
            }
            setup["title"] = json!(INPUT);
            for (ty, mut record, status) in [
                ("turn-item.updated", setup, "running"),
                ("run-attempt.updated", attempt, "pending"),
                ("node.updated", node, "pending"),
                ("run.updated", updated, "preparing"),
            ] {
                record["completedAt"] = Value::Null;
                record["status"] = json!(status);
                emit(ty, record);
            }
            if state
                .runs
                .iter()
                .rev()
                .find(|r| r["status"] != "queued" && r["status"] != "cancelled")
                .is_some_and(|r| r["id"] == run["id"])
            {
                for queued in state
                    .runs
                    .iter()
                    .filter(|r| r["status"] == "queued" && r["queueHeld"] == true)
                {
                    let mut released = queued.clone();
                    released["queueHeld"] = json!(false);
                    events.push(event(cmd, events.len(), queued, "run.updated", released));
                }
            }
        }
        "prepared-run.release" => {
            let cwd = state
                .thread
                .extra
                .get("preparationCwd")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| invalid("missing workspace root"))?;
            let worktree = state
                .thread
                .extra
                .get("worktreePath")
                .and_then(Value::as_str);
            match run["workspacePreparation"]["type"].as_str() {
                Some("worktree") if worktree.is_none() => {
                    return Err(invalid("worktree is not ready"));
                }
                Some("existing_worktree") if run["workspacePreparation"]["worktreePath"] != cwd => {
                    return Err(invalid("workspace mismatch"));
                }
                Some("root") if worktree.is_some() => {
                    return Err(invalid("workspace is not project root"));
                }
                _ => {}
            }
            let scope_id = format!("scope:{}", cmd.command_id);
            emit(
                "checkpoint-scope.created",
                json!({
                    "id":scope_id,"threadId":cmd.thread_id,"runId":run["id"],"nodeId":node["id"],
                    "parentScopeId":null,"providerThreadId":provider["id"],"kind":"root_run",
                    "ordinalWithinParent":0,"advancesAppRunCount":true,"cwd":cwd,"createdAt":now
                }),
            );
            node["checkpointScopeId"] = json!(scope_id);
            let message = state
                .messages
                .iter()
                .find(|m| {
                    m["runId"] == run["id"]
                        && m["id"] == run["userMessageId"]
                        && m["role"] == "user"
                })
                .ok_or_else(|| invalid("missing prepared input"))?;
            setup["title"] = json!("Workspace ready");
            setup["status"] = json!("completed");
            setup["completedAt"] = now;
            setup["output"] = json!("Workspace preparation completed.");
            setup["exitCode"] = json!(0);
            updated["status"] = json!("starting");
            emit("run-attempt.updated", attempt);
            emit("node.updated", node);
            emit("turn-item.updated", setup);
            emit("run.updated", updated);
            start::publish_input(state, cmd, run, message, &mut events, "turn_start")?;
            return Ok(start::start(state, cmd, run, events));
        }
        _ => return Err(invalid("invalid preparation command")),
    }
    Ok(build_outcome(state, cmd, events, vec![], vec![], vec![]))
}
