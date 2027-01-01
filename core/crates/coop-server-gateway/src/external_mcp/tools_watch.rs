//! External MCP thread watch (single/batch zero-polling), plan/subagent enrich, and unified diff tools
//! Zero polling via subscribe_thread + timeout_at; thread scope validated via super::validate_thread

use std::collections::HashMap;
use std::time::Duration;

use coop_mcp::registry::BoxFuture;
use coop_server_runtime::event_sink::SequencedEvent;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, timeout_at};

use super::*;
use crate::GatewayError;
#[path = "tools_watch_batch.rs"]
mod batch;
#[path = "tools_diff.rs"]
mod diff;
use crate::projection_sql_history::{BoundedQuery, load_bounded_thread_snapshot};
use diff::thread_diff;

const DEFAULT_WAIT_MS: u64 = 15_000;
const MAX_WAIT_MS: u64 = 25_000;
const MAX_ASSISTANT_SUMMARY_BYTES: usize = 2_000;
const MAX_SUBAGENTS_SUMMARY: usize = 50;
const DESKTOP_CONFIRM_HINT: &str =
    "Pending approval or question requires confirmation in the Co-op Code desktop app.";

pub(super) fn enrich(ctx: &ExternalMcpContext, id: &str, out: &mut Value) -> Result<(), McpError> {
    batch::enrich(ctx, id, out)
}

pub(super) fn tools() -> Vec<Tool> {
    let id = json!({"type":"string","minLength":1});
    vec![
        Tool {
            name: "coop_watch_thread",
            description: "Wait on threadId or threadIds (1-8) until done, approval/question, plan or subagent update, or timeout; returns status, plan, subagents, prompts, and summary.",
            schema: json!({
                "type": "object", "additionalProperties": false,
                "properties": {
                    "threadId": &id,
                    "threadIds": {"type": "array", "minItems": 1, "maxItems": 8, "items": &id},
                    "waitMs": {"type": "integer", "minimum": 0},
                    "afterSequence": {"type": "integer", "minimum": 0}
                }
            }),
            write: false,
            call: call_watch,
        },
        Tool {
            name: "coop_thread_diff",
            description: "Return changed files and a UTF-8 byte-paginated unified diff across completed turns, optionally filtered by file path.",
            schema: json!({
                "type": "object", "additionalProperties": false, "required": ["threadId"],
                "properties": {
                    "threadId": &id, "path": &id,
                    "maxBytes": {"type": "integer", "minimum": 1},
                    "offset": {"type": "integer", "minimum": 0}
                }
            }),
            write: false,
            call: call_diff,
        },
    ]
}

fn call_watch<'a>(
    ctx: &'a Arc<ExternalMcpContext>,
    _: &'a McpInvocationScope,
    args: Value,
) -> BoxFuture<'a, ResultValue> {
    Box::pin(watch_thread(ctx, args))
}

fn call_diff<'a>(
    ctx: &'a Arc<ExternalMcpContext>,
    _: &'a McpInvocationScope,
    args: Value,
) -> BoxFuture<'a, ResultValue> {
    Box::pin(thread_diff(ctx, args))
}

pub(super) fn valid_id_str(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && s.trim() == s && !s.chars().any(char::is_control)
}

fn required_id(args: &Value, key: &str) -> Result<String, McpError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| valid_id_str(s))
        .map(str::to_owned)
        .ok_or_else(|| error(format!("invalid or missing `{key}`")))
}

fn optional_path(args: &Value, key: &str) -> Result<Option<String>, McpError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| error(format!("invalid `{key}`"))),
    }
}

fn optional_u64(args: &Value, key: &str) -> Result<Option<u64>, McpError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| error(format!("invalid `{key}`"))),
    }
}

fn is_active_run_status(status: &str) -> bool {
    matches!(
        status,
        "queued" | "preparing" | "starting" | "running" | "waiting"
    )
}

fn is_executing_run_status(status: &str) -> bool {
    matches!(status, "preparing" | "starting" | "running" | "waiting")
}

fn is_terminal_run_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back"
    )
}

pub(super) fn is_wake_event(ev: &SequencedEvent) -> bool {
    match ev.event.event_type.as_str() {
        "thread.deleted" | "plan.updated" | "subagent.updated" => true,
        "run.updated" => is_terminal_run_status(ev.event.payload["status"].as_str().unwrap_or("")),
        "runtime-request.updated" => ev.event.payload["status"].as_str() == Some("pending"),
        "turn-item.updated" => {
            matches!(
                ev.event.payload["type"].as_str(),
                Some("approval_request" | "user_input_request")
            ) && matches!(
                ev.event.payload["status"].as_str(),
                Some("pending" | "waiting")
            )
        }
        _ => false,
    }
}

// The snapshot cursor is global. Bound the per-thread event lookup by that cursor
// so a concurrent update cannot be counted before its projection has been read.
fn thread_sequence(ctx: &ExternalMcpContext, tid: &str, upper: u64) -> Result<u64, McpError> {
    ctx.shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
                "SELECT coalesce(max(sequence),0) FROM orchestration_events
         WHERE aggregate_kind='thread' AND application_event_version=2
           AND stream_id=?1 AND sequence<=?2",
                (tid, upper),
                |r| r.get(0),
            )?)
        })
        .map_err(error)
}

fn load_enriched_state_sync(
    ctx: &ExternalMcpContext,
    tid: &str,
    after_sequence: Option<u64>,
) -> Result<Option<WatchState>, McpError> {
    let query = BoundedQuery {
        compact_turn_items: true,
        ..Default::default()
    };
    match load_bounded_thread_snapshot(ctx.shell.sqlite(), tid, 0, &query) {
        Ok(snapshot) => {
            super::validate_thread(ctx, tid, &snapshot["projection"])?;
            let upper = snapshot["snapshotSequence"].as_u64().unwrap_or(0);
            let sequence = thread_sequence(ctx, tid, upper)?;
            let mut state = build_watch_state(tid, &snapshot, sequence, after_sequence);
            enrich(ctx, tid, &mut state.payload)?;
            Ok(Some(state))
        }
        Err(GatewayError::NotFound { .. }) => Ok(None),
        Err(err) => Err(error(err)),
    }
}

async fn load_enriched_state(
    ctx: &Arc<ExternalMcpContext>,
    thread_id: &str,
    after_sequence: Option<u64>,
) -> Result<Option<WatchState>, McpError> {
    let ctx = Arc::clone(ctx);
    let tid = thread_id.to_owned();
    tokio::task::spawn_blocking(move || load_enriched_state_sync(&ctx, &tid, after_sequence))
        .await
        .map_err(error)?
}

fn deleted_watch_payload(thread_id: &str, sequence: u64, after_sequence: Option<u64>) -> Value {
    json!({
        "threadId": thread_id, "status": "deleted", "deleted": true,
        "sequence": sequence, "changed": after_sequence.is_none_or(|a| sequence > a),
        "timedOut": false, "wakeReason": "deleted",
        "activeRun": null, "latestRun": null, "plan": null, "subagents": [],
        "pendingApprovals": [], "desktopConfirmationHint": null, "assistantSummary": null
    })
}

async fn watch_thread(ctx: &Arc<ExternalMcpContext>, args: Value) -> ResultValue {
    let has_single = args.get("threadId").is_some_and(|v| !v.is_null());
    let has_batch = args.get("threadIds").is_some_and(|v| !v.is_null());
    if has_single && has_batch {
        return Err(error("Provide either `threadId` or `threadIds`, not both"));
    }
    if has_batch {
        return batch::watch_threads(ctx, args).await;
    }
    let thread_id = required_id(&args, "threadId")?;
    let wait_ms = optional_u64(&args, "waitMs")?
        .unwrap_or(DEFAULT_WAIT_MS)
        .clamp(0, MAX_WAIT_MS);
    let after_sequence = optional_u64(&args, "afterSequence")?;

    let mut rx = (wait_ms > 0).then(|| ctx.shell.subscribe_thread(&thread_id));
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut state = load_enriched_state(ctx, &thread_id, after_sequence)
        .await?
        .ok_or_else(|| error("Thread unavailable"))?;
    loop {
        let Some(receiver) = rx.as_mut() else {
            return batch::fit_single_watch_budget(state.into_response(false));
        };
        if !state.should_wait() || Instant::now() >= deadline {
            let timed_out = state.should_wait();
            return batch::fit_single_watch_budget(state.into_response(timed_out));
        }
        let (mut timed_out, mut finished, mut deleted_seq) = (false, false, None);
        let mut projection_event = false;
        loop {
            match timeout_at(deadline, receiver.recv()).await {
                Ok(Ok(ev)) => {
                    let ev_seq = u64::try_from(ev.sequence.as_i64()).unwrap_or(0);
                    if ev.event.event_type == "thread.deleted" {
                        deleted_seq = Some(ev_seq.max(state.sequence));
                        break;
                    }
                    if ev_seq > state.sequence && is_wake_event(&ev) {
                        projection_event = matches!(
                            ev.event.event_type.as_str(),
                            "plan.updated" | "subagent.updated"
                        );
                        if ev.event.event_type == "run.updated" {
                            finished = true;
                        }
                        break;
                    }
                }
                Ok(Err(RecvError::Lagged(_))) => break,
                Ok(Err(RecvError::Closed)) => {
                    finished = true;
                    break;
                }
                Err(_) => {
                    timed_out = true;
                    break;
                }
            }
        }
        if let Some(seq) = deleted_seq {
            return Ok(deleted_watch_payload(&thread_id, seq, after_sequence));
        }
        let Some(next) = load_enriched_state(ctx, &thread_id, after_sequence).await? else {
            return Ok(deleted_watch_payload(
                &thread_id,
                thread_sequence(ctx, &thread_id, ctx.shell.current_sequence())?,
                after_sequence,
            ));
        };
        if timed_out || finished || projection_event || next.projection_changed_since(&state) {
            let mut output = next.into_response(timed_out);
            if finished && output["wakeReason"] == "immediate" {
                output["wakeReason"] = json!("terminal");
            }
            return batch::fit_single_watch_budget(output);
        }
        state = next;
    }
}

struct WatchState {
    sequence: u64,
    active: bool,
    has_latest_run: bool,
    has_pending_approval: bool,
    has_pending_question: bool,
    payload: Value,
}

impl WatchState {
    fn projection_changed_since(&self, previous: &Self) -> bool {
        self.payload["plan"] != previous.payload["plan"]
            || self.payload["subagents"] != previous.payload["subagents"]
    }

    fn should_wait(&self) -> bool {
        self.active && !self.has_pending_approval && !self.has_pending_question
    }

    fn into_response(mut self, timed_out: bool) -> Value {
        let reason = if self.has_pending_question {
            "question"
        } else if self.has_pending_approval {
            "approval"
        } else if !self.active {
            if self.has_latest_run {
                "terminal"
            } else {
                "idle"
            }
        } else if timed_out {
            "timeout"
        } else {
            "immediate"
        };
        self.payload["timedOut"] = json!(reason == "timeout");
        self.payload["wakeReason"] = json!(reason);
        self.payload
    }
}

fn summarize_run(run: &Value) -> Value {
    json!({
        "id": run["id"], "ordinal": run["ordinal"], "status": run["status"],
        "providerInstanceId": run["providerInstanceId"], "model": run["modelSelection"]["model"],
        "requestedAt": run["requestedAt"], "startedAt": run["startedAt"], "completedAt": run["completedAt"]
    })
}

fn summarize_subagents(projection: &Value) -> Vec<Value> {
    let Some(rows) = projection["subagents"].as_array() else {
        return Vec::new();
    };
    let (mut active, mut inactive) = (Vec::new(), Vec::new());
    for s in rows {
        if matches!(
            s["status"].as_str(),
            Some("pending" | "running" | "waiting")
        ) {
            active.push(s);
        } else {
            inactive.push(s);
        }
    }
    let skip = inactive
        .len()
        .saturating_sub(MAX_SUBAGENTS_SUMMARY.saturating_sub(active.len()));
    active.into_iter().chain(inactive.into_iter().skip(skip)).take(MAX_SUBAGENTS_SUMMARY).map(|s| {
        let model = s["executedModel"].as_str()
            .or_else(|| s["model"].as_str())
            .or_else(|| s["modelSelection"]["model"].as_str());
        json!({
            "id": s["id"], "title": s["title"], "status": s["status"], "origin": s["origin"],
            "driver": s["driver"], "providerInstanceId": s["providerInstanceId"], "model": model,
            "childThreadId": s["childThreadId"], "progress": s["progress"],
            "startedAt": s["startedAt"], "completedAt": s["completedAt"], "updatedAt": s["updatedAt"]
        })
    }).collect()
}

fn summarize_pending_approvals(projection: &Value) -> (Vec<Value>, bool, bool) {
    let mut by_req = HashMap::new();
    for row in projection["visibleTurnItems"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let item = &row["item"];
        if !matches!(
            item["type"].as_str(),
            Some("approval_request" | "user_input_request")
        ) {
            continue;
        }
        if let Some(id) = item["requestId"].as_str() {
            by_req.insert(id, item);
        }
    }
    let (mut out, mut has_approval, mut has_question) = (Vec::new(), false, false);
    for req in projection["runtimeRequests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["status"] == "pending")
    {
        let is_q = req["kind"].as_str() == Some("user_input");
        if is_q {
            has_question = true;
        } else {
            has_approval = true;
        }
        let item = req["id"]
            .as_str()
            .and_then(|id| by_req.get(id).copied())
            .filter(|item| item["nodeId"] == req["nodeId"]);
        let mut entry = json!({
            "id": req["id"], "nodeId": req["nodeId"], "kind": req["kind"], "status": req["status"],
            "isQuestion": is_q, "createdAt": req["createdAt"], "confirmInDesktop": true
        });
        if let Some(st) = req.pointer("/parentReview/status").and_then(Value::as_str) {
            entry["parentReviewStatus"] = json!(st);
        }
        if let Some(item) = item {
            for key in [
                "title",
                "prompt",
                "command",
                "detail",
                "summary",
                "questions",
                "options",
            ] {
                if let Some(val) = item.get(key)
                    && !val.is_null()
                {
                    if let Some(text) = val.as_str() {
                        entry[key] = json!(truncate_utf8(text, 512).0);
                    } else if val.to_string().len() <= 1024 {
                        entry[key] = val.clone();
                    }
                }
            }
        }
        out.push(entry);
    }
    (out, has_approval, has_question)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    (text[..text.floor_char_boundary(max_bytes)].to_owned(), true)
}

fn summarize_assistant(projection: &Value) -> Value {
    let msgs = projection["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let msg_text = |id: &str| {
        msgs.iter()
            .rev()
            .find(|m| m["id"].as_str() == Some(id))
            .and_then(|m| m["text"].as_str())
    };
    for row in projection["visibleTurnItems"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
    {
        let item = &row["item"];
        if item["type"].as_str() != Some("assistant_message") {
            continue;
        }
        let text = item["text"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| item["markdown"].as_str().filter(|s| !s.is_empty()))
            .or_else(|| item["messageId"].as_str().and_then(msg_text))
            .unwrap_or("");
        let (summary, truncated) = truncate_utf8(text, MAX_ASSISTANT_SUMMARY_BYTES);
        return json!({
            "messageId": item["messageId"], "runId": item["runId"], "status": item["status"],
            "text": summary, "truncated": truncated, "updatedAt": item["updatedAt"]
        });
    }
    if let Some(msg) = msgs
        .iter()
        .rev()
        .find(|m| m["role"].as_str() == Some("assistant"))
    {
        let (summary, truncated) = truncate_utf8(
            msg["text"].as_str().unwrap_or(""),
            MAX_ASSISTANT_SUMMARY_BYTES,
        );
        let status = if msg["streaming"] == true {
            "running"
        } else {
            "completed"
        };
        return json!({
            "messageId": msg["id"], "runId": msg["runId"], "status": status,
            "text": summary, "truncated": truncated, "updatedAt": msg["updatedAt"]
        });
    }
    Value::Null
}

fn build_watch_state(
    thread_id: &str,
    snapshot: &Value,
    sequence: u64,
    after_sequence: Option<u64>,
) -> WatchState {
    let projection = &snapshot["projection"];
    let runs = projection["runs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let latest_run = runs
        .iter()
        .max_by_key(|r| r["ordinal"].as_u64().unwrap_or(0));
    let active_run = runs
        .iter()
        .rev()
        .find(|r| is_executing_run_status(r["status"].as_str().unwrap_or("")))
        .or_else(|| {
            runs.iter()
                .find(|r| is_active_run_status(r["status"].as_str().unwrap_or("")))
        });
    let status = active_run
        .or(latest_run)
        .and_then(|r| r["status"].as_str())
        .unwrap_or("idle");
    let (pending, has_approval, has_question) = summarize_pending_approvals(projection);
    let hint = (!pending.is_empty()).then_some(DESKTOP_CONFIRM_HINT);
    let payload = json!({
        "threadId": thread_id, "status": status, "deleted": false,
        "sequence": sequence, "changed": after_sequence.is_none_or(|a| sequence > a),
        "timedOut": false, "wakeReason": "immediate",
        "activeRun": active_run.map(summarize_run), "latestRun": latest_run.map(summarize_run),
        "plan": Value::Null,
        "subagents": summarize_subagents(projection), "pendingApprovals": pending,
        "desktopConfirmationHint": hint, "assistantSummary": summarize_assistant(projection)
    });
    WatchState {
        sequence,
        active: active_run.is_some(),
        has_latest_run: latest_run.is_some(),
        has_pending_approval: has_approval,
        has_pending_question: has_question,
        payload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_node_cannot_supply_another_requests_options() {
        let options = json!([{"decision":"accept","label":"Allow once"}]);
        let projection = json!({
            "visibleTurnItems":[{"item":{"nodeId":"root","type":"approval_request",
                "requestId":"one","options":options,"prompt":"only one"}}],
            "runtimeRequests":[
                {"id":"one","nodeId":"root","status":"pending","kind":"command"},
                {"id":"two","nodeId":"root","status":"pending","kind":"command"}
            ]
        });
        let (rows, _, _) = summarize_pending_approvals(&projection);
        assert_eq!(rows[0]["options"], options);
        assert!(rows[1].get("options").is_none());
        assert!(rows[1].get("prompt").is_none());
    }

    #[test]
    fn pending_requests_stop_waiting_and_point_to_desktop() {
        for (kind, reason) in [("user_input", "question"), ("command", "approval")] {
            let snapshot = json!({"snapshotSequence":42,"projection":{
                "runs":[{"id":"run","status":"waiting","ordinal":1}],
                "runtimeRequests":[{"id":"req","status":"pending","kind":kind}],
                "messages":[{"role":"assistant","text":"你好".repeat(500)}]
            }});
            let state = build_watch_state("thread", &snapshot, 42, Some(41));
            assert!(!state.should_wait());
            let result = state.into_response(false);
            assert_eq!(result["wakeReason"], reason);
            assert_eq!(result["changed"], true);
            assert_eq!(result["pendingApprovals"][0]["confirmInDesktop"], true);
            assert_eq!(result["assistantSummary"]["truncated"], true);
        }
    }
}
