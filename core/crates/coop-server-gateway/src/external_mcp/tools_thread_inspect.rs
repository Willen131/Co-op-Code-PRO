//! Paginated thread inspection and ceiling-checked prompt resolution for external MCP clients.
//! Thread scope validated via super::thread; DB-authoritative pending prompt checks.

#[path = "thread_history.rs"]
mod thread_history;
use thread_history::*;

use coop_primitives::{InteractionMode, RuntimeMode};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::json;
use std::sync::atomic::Ordering;

use super::*;
use crate::GatewayError;
use crate::auth::random_hex;
use crate::projection_sql_shell::read_application_sequence_conn;

const MAX_READ_BYTES: usize = super::response::SAFE_JSON_BYTES;
const MAX_MESSAGE_TEXT_BYTES: usize = 4_096;
const MAX_CARD_FIELD_BYTES: usize = 512;
const PROMPT_EXTRA_KEYS: [&str; 7] = [
    "questions",
    "options",
    "detail",
    "summary",
    "command",
    "prompt",
    "reason",
];

pub(super) fn tools() -> Vec<Tool> {
    let id = json!({"type":"string","minLength":1});
    vec![
        Tool {
            name: "coop_read_thread",
            description: "Search by query, or read messages, plan, subagents, runs, prompts and checkpoints by threadId.",
            write: false,
            schema: json!({
                "type":"object","additionalProperties":false,
                "oneOf":[{"required":["threadId"]},{"required":["query"],"properties":{"limit":{"maximum":50}}}],
                "properties":{
                    "threadId":&id,"query":{"type":"string","minLength":2},"offset":{"type":"integer","minimum":0},
                    "limit":{"type":"integer","minimum":1,"maximum":100}
                }
            }),
            call: |ctx, scope, args| blocking(ctx, scope, args, read_thread),
        },
        Tool {
            name: "coop_resolve_prompt",
            description: "Answer a prompt within permission limits. Cancel a question with decision=cancel and no answers. Direct approvals require desktop confirmation.",
            write: true,
            schema: json!({
                "type":"object","additionalProperties":false,"required":["threadId","requestId"],
                "properties":{
                    "threadId":&id,"requestId":&id,
                    "decision":{"type":"string","enum":["accept","acceptForSession","acceptAlways","decline","cancel"]},
                    "answers":{"type":"object"}
                }
            }),
            call: |ctx, scope, args| blocking(ctx, scope, args, resolve_prompt),
        },
    ]
}

fn blocking<'a>(
    ctx: &Arc<ExternalMcpContext>,
    scope: &McpInvocationScope,
    args: Value,
    operation: fn(&ExternalMcpContext, &McpInvocationScope, Value) -> ResultValue,
) -> coop_mcp::registry::BoxFuture<'a, ResultValue> {
    let (ctx, scope) = (Arc::clone(ctx), scope.clone());
    Box::pin(async move {
        tokio::task::spawn_blocking(move || operation(&ctx, &scope, args))
            .await
            .map_err(|_| error("Thread inspect worker unavailable"))?
    })
}

fn forbidden(reason: impl Into<String>) -> McpError {
    McpError::Forbidden {
        reason: reason.into(),
    }
}

fn gateway_err(err: GatewayError) -> McpError {
    match err {
        GatewayError::Forbidden { reason } => McpError::Forbidden { reason },
        GatewayError::BadRequest { reason } => McpError::InvalidRequest { reason },
        _ => error("Prompt response refused."),
    }
}

fn valid_id<'a>(raw: &'a str, field: &str) -> Result<&'a str, McpError> {
    if raw.is_empty() || raw.len() > 256 || raw.trim() != raw || raw.chars().any(char::is_control) {
        return Err(error(format!("Invalid `{field}`")));
    }
    Ok(raw)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        (text.to_owned(), false)
    } else {
        (text[..text.floor_char_boundary(max_bytes)].to_owned(), true)
    }
}

fn parse_json(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or(Value::Null)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadArgs {
    thread_id: Option<String>,
    query: Option<String>,
    offset: Option<u64>,
    limit: Option<u64>,
}

pub(super) fn attach_pending(ctx: &ExternalMcpContext, s: &direct::Session, result: &mut Value) {
    let after = s.read_sequence.load(Ordering::Relaxed);
    let count = ctx.shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT count(*) FROM orchestration_events
             WHERE aggregate_kind='thread' AND stream_id=?1 AND sequence>?3
               AND event_type='message.updated' AND json_extract(payload_json,'$.runId')=?2
               AND json_extract(payload_json,'$.role')='user'
               AND json_extract(payload_json,'$.id')<>(SELECT json_extract(payload_json,'$.userMessageId')
                 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2)",
            (&s.thread, &s.run, after), |row| row.get::<_, u64>(0),
        )?)
    });
    // A notification read must never cause a committed edit or command to be retried.
    match count {
        Ok(n) => {
            result["pendingUserMessages"] = json!(n);
            if n > 0 {
                result["pendingUserMessagesHint"] = json!("Read with coop_direct_session(action=\"progress\").");
            }
        }
        Err(err) => tracing::warn!(%err, "Direct follow-up count unavailable"),
    }
}

pub(super) fn progress_page(
    ctx: &ExternalMcpContext,
    s: &direct::Session,
    after: Option<i64>,
    sequence: i64,
) -> ResultValue {
    let cursor = after.unwrap_or_else(|| s.read_sequence.load(Ordering::Relaxed));
    let (messages, next) = ctx.shell.sqlite().read(|db| {
        let mut stmt = db.prepare(
            "SELECT sequence,json_extract(payload_json,'$.id'),json_extract(payload_json,'$.text')
             FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1
               AND sequence>?3 AND sequence<=?4 AND event_type='message.updated'
               AND json_extract(payload_json,'$.runId')=?2 AND json_extract(payload_json,'$.role')='user'
               AND json_extract(payload_json,'$.id')<>(SELECT json_extract(payload_json,'$.userMessageId')
                 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2)
             ORDER BY sequence LIMIT 33")?;
        let mut rows = stmt.query((&s.thread, &s.run, cursor, sequence))?;
        let mut messages = vec![];
        let mut remaining = super::response::SAFE_JSON_BYTES - 768;
        let mut last = cursor;
        while let Some(row) = rows.next()? {
            let mut text: String = row.get(2)?;
            let mut item = json!({"messageId":row.get::<_, String>(1)?,"text":"","truncated":false});
            let overhead = item.to_string().len() + 1;
            let budget = remaining.saturating_sub(overhead);
            let bytes = super::response::encoded_prefix(&text, budget);
            if !messages.is_empty() && (messages.len() >= 32 || bytes < text.len()) {
                return Ok((messages, Some(last)));
            }
            if bytes < text.len() {
                item["truncated"] = json!(true);
                text.truncate(bytes);
            }
            item["text"] = Value::String(text);
            remaining = remaining.saturating_sub(item.to_string().len() + 1);
            messages.push(item);
            last = row.get(0)?;
        }
        Ok((messages, None))
    }).map_err(error)?;
    // Explicitly replaying an older page must not move the unread cursor backwards.
    s.read_sequence.fetch_max(next.unwrap_or(sequence), Ordering::Relaxed);
    Ok(json!({"threadId":s.thread,"runId":s.run,"status":"running","stopped":false,
        "stopRequested":false,"userMessages":messages,"sequence":sequence,"nextAfterSequence":next}))
}

fn thread_status(runs: &[Value]) -> &str {
    runs.iter()
        .find(|r| {
            matches!(
                r["status"].as_str(),
                Some("preparing" | "starting" | "running" | "waiting")
            )
        })
        .or_else(|| runs.iter().find(|r| r["status"].as_str() == Some("queued")))
        .or_else(|| runs.first())
        .and_then(|r| r["status"].as_str())
        .unwrap_or("idle")
}

fn refresh_cursor(payload: &mut Value, offset: u64, total: u64) {
    let returned = payload["messages"].as_array().map_or(0, Vec::len) as u64;
    let end = offset.saturating_add(returned);
    let has_more = end < total;
    payload["returned"] = json!(returned);
    payload["hasMore"] = json!(has_more);
    payload["nextOffset"] = if has_more { json!(end) } else { Value::Null };
}

fn fit_read_budget(mut payload: Value, offset: u64, total: u64) -> ResultValue {
    while !super::response::fits(&payload)? {
        if let Some(msgs) = payload["messages"].as_array_mut()
            && msgs.len() > 1
        {
            msgs.pop();
            payload["truncated"] = json!(true);
            refresh_cursor(&mut payload, offset, total);
            continue;
        }
        if ["checkpoints", "recentRuns", "recentErrors", "subagents"]
            .iter()
            .any(|k| {
                payload[*k]
                    .as_array_mut()
                    .is_some_and(|rows| rows.pop().is_some())
            })
        {
            payload["truncated"] = json!(true);
            continue;
        }
        let cut = payload["messages"]
            .as_array()
            .and_then(|m| m.first())
            .and_then(|m| m["text"].as_str())
            .filter(|t| !t.is_empty())
            .map(|t| truncate_utf8(t, t.len() / 2).0);
        if let Some(cut) = cut {
            if let Some(msg) = payload["messages"]
                .as_array_mut()
                .and_then(|m| m.first_mut())
            {
                msg["text"] = json!(cut);
                msg["textTruncated"] = json!(true);
            }
            payload["truncated"] = json!(true);
            continue;
        }
        if let Some(prompts) = payload["pendingPrompts"].as_array_mut()
            && !prompts.is_empty()
        {
            let mut stripped = false;
            for p in prompts.iter_mut() {
                if let Some(obj) = p.as_object_mut() {
                    for k in PROMPT_EXTRA_KEYS {
                        stripped |= obj.remove(k).is_some();
                    }
                }
            }
            if !stripped {
                prompts.pop();
            }
            payload["truncated"] = json!(true);
            continue;
        }
        if payload
            .get_mut("plan")
            .and_then(|plan| plan.get_mut("steps"))
            .and_then(Value::as_array_mut)
            .and_then(Vec::pop)
            .is_none()
        {
            break;
        }
        payload["truncated"] = json!(true);
    }
    Ok(payload)
}

fn read_thread(ctx: &ExternalMcpContext, _: &McpInvocationScope, args: Value) -> ResultValue {
    let input: ReadArgs = serde_json::from_value(args).map_err(error)?;
    let offset = input.offset.unwrap_or(0).min(i64::MAX as u64);
    let limit = input.limit.unwrap_or(20).clamp(1, 100);
    let thread_id = match (input.thread_id.as_deref(), input.query.as_deref()) {
        (Some(id), None) => valid_id(id, "threadId")?,
        (None, Some(q)) if q.trim().chars().count() >= 2 && limit <= 50 => {
            return search(ctx, q.trim(), limit);
        }
        _ => {
            return Err(error(
                "Provide threadId or query (2+ characters, limit <= 50)",
            ));
        }
    };
    let projection = super::thread(ctx, thread_id)?;
    let row = &projection["thread"];
    let min_seq = ctx.shell.current_sequence();
    let (seq, total, messages, runs, errors, prompts, checkpoints) = ctx
        .shell
        .sqlite()
        .read(|conn| {
            let seq = read_application_sequence_conn(conn).max(min_seq);
            let (total, messages) = query_messages(conn, thread_id, offset, limit)?;
            Ok((
                seq,
                total,
                messages,
                query_recent_runs(conn, thread_id)?,
                query_recent_errors(conn, thread_id)?,
                query_pending_prompts(conn, thread_id)?,
                query_checkpoints(conn, thread_id)?,
            ))
        })
        .map_err(error)?;
    let mut payload = json!({
        "threadId": thread_id, "projectId": row["projectId"], "title": row["title"],
        "runtimeMode": row["runtimeMode"], "interactionMode": row["interactionMode"],
        "providerInstanceId": row["providerInstanceId"], "status": thread_status(&runs), "sequence": seq,
        "offset": offset, "limit": limit, "returned": 0, "totalMessages": total,
        "nextOffset": Value::Null, "hasMore": false, "truncated": false,
        "messages": messages, "recentRuns": runs, "recentErrors": errors,
        "pendingPrompts": prompts, "checkpoints": checkpoints,
    });
    tools_watch::enrich(ctx, thread_id, &mut payload)?;
    refresh_cursor(&mut payload, offset, total);
    fit_read_budget(payload, offset, total)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolveArgs {
    thread_id: String,
    request_id: String,
    decision: Option<String>,
    answers: Option<Value>,
}

struct PendingRequest {
    kind: String,
    item_type: Option<String>,
    item_request_kind: Option<String>,
    full_access_override: bool,
    options: Option<Value>,
}

fn ceilings(scope: &McpInvocationScope) -> Result<(RuntimeMode, InteractionMode), McpError> {
    if !can_operate(scope) {
        return Err(forbidden("Client lacks orchestration operate permissions"));
    }
    let client = scope
        .client
        .as_ref()
        .ok_or_else(|| forbidden("Missing client scope"))?;
    let runtime = serde_json::from_value(json!(client.narrowed_runtime_mode))
        .map_err(|_| forbidden("Invalid client runtime mode ceiling"))?;
    let interaction = serde_json::from_value(json!(client.narrowed_interaction_mode))
        .map_err(|_| forbidden("Invalid client interaction mode ceiling"))?;
    Ok((runtime, interaction))
}

fn required_mode_for_approval(kind: &str) -> Option<RuntimeMode> {
    match kind {
        "file-change" => Some(RuntimeMode::AutoAcceptEdits),
        "command" | "file-read" => Some(RuntimeMode::Auto),
        "permission" => Some(RuntimeMode::FullAccess),
        _ => None,
    }
}

fn validate_answers(answers: &Value) -> Result<(), McpError> {
    let map = answers
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| error("`answers` must be a non-empty object"))?;
    for (k, raw) in map {
        if k.trim().is_empty() {
            return Err(error("Answer question id must not be empty"));
        }
        let val = raw.get("answers").unwrap_or(raw);
        if !val.is_string()
            && !val
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
        {
            return Err(error("Invalid answer value"));
        }
    }
    Ok(())
}

fn load_pending_request(
    ctx: &ExternalMcpContext,
    thread_id: &str,
    request_id: &str,
) -> Result<PendingRequest, McpError> {
    let row = ctx
        .shell
        .sqlite()
        .read(|conn| {
            let req = conn.query_row(
            "SELECT kind, status, payload_json FROM orchestration_v2_projection_runtime_requests
             WHERE thread_id = ?1 AND runtime_request_id = ?2
               AND status = json_extract(payload_json, '$.status')
               AND node_id = json_extract(payload_json, '$.nodeId')
               AND kind = json_extract(payload_json, '$.kind')",
            (thread_id, request_id),
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        ).optional()?;
            let Some((kind, status, raw_req)) = req else {
                return Ok(None);
            };
            let item = conn
                .query_row(
                    "SELECT type, payload_json FROM orchestration_v2_projection_turn_items
             WHERE thread_id = ?1 AND type IN ('approval_request', 'user_input_request')
               AND json_extract(payload_json, '$.requestId') = ?2 LIMIT 1",
                    (thread_id, request_id),
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            Ok(Some((kind, status, raw_req, item)))
        })
        .map_err(error)?;
    let Some((kind, status, raw_req, item)) = row else {
        return Err(error("Pending runtime request not found"));
    };
    let req_payload = parse_json(&raw_req);
    if req_payload["id"] != request_id
        || req_payload.get("threadId").is_some_and(|t| t != thread_id)
    {
        return Err(forbidden("Runtime request owner mismatch"));
    }
    if status != "pending" {
        return Err(error("Runtime request is no longer pending"));
    }
    let (item_type, item_request_kind, full_access_override, options) = match item {
        Some((ty, raw_item)) => {
            let item_payload = parse_json(&raw_item);
            if item_payload.is_object() && item_payload["nodeId"] != req_payload["nodeId"] {
                return Err(forbidden("Runtime request item mismatch"));
            }
            (
                Some(ty),
                item_payload["requestKind"].as_str().map(str::to_owned),
                !item_payload["fullAccessOverride"].is_null(),
                item_payload.get("options").cloned(),
            )
        }
        None => (None, None, false, None),
    };
    Ok(PendingRequest {
        kind,
        item_type,
        item_request_kind,
        full_access_override,
        options,
    })
}

fn authorize_prompt(
    pending: &PendingRequest,
    client_runtime: RuntimeMode,
    decision: Option<&str>,
    has_answers: bool,
) -> Result<(), McpError> {
    if pending.kind == "user_input" {
        if pending
            .item_type
            .as_deref()
            .is_some_and(|t| t != "user_input_request")
        {
            return Err(forbidden("Prompt kind mismatch"));
        }
        if !matches!((decision, has_answers), (None, true) | (Some("cancel"), false)) {
            return Err(forbidden("Provide answers or cancel the question"));
        }
        return Ok(());
    }
    if pending.item_type.as_deref() != Some("approval_request")
        || pending.item_request_kind.as_deref() != Some(pending.kind.as_str())
        || pending.full_access_override
    {
        return Err(forbidden("Approval requires direct desktop confirmation"));
    }
    if has_answers || decision.is_none() {
        return Err(forbidden("Approval prompts require a decision"));
    }
    let required = required_mode_for_approval(&pending.kind)
        .ok_or_else(|| forbidden("Unsupported approval request kind"))?;
    if client_runtime == RuntimeMode::ApprovalRequired || client_runtime < required {
        return Err(forbidden("Approval exceeds caller runtime mode ceiling"));
    }
    if matches!(decision, Some("acceptAlways" | "acceptForSession"))
        && (client_runtime < RuntimeMode::FullAccess
            || !pending
                .options
                .as_ref()
                .and_then(Value::as_array)
                .is_some_and(|options| options.iter().any(|opt| opt["decision"].as_str() == decision)))
    {
        return Err(forbidden(
            "Persistent approvals require full access and an explicit option",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn session_approval_requires_both_full_access_and_an_offered_decision() {
    let mut pending = PendingRequest {
        kind: "command".to_owned(),
        item_type: Some("approval_request".to_owned()),
        item_request_kind: Some("command".to_owned()),
        full_access_override: false,
        options: None,
    };
    let session = Some("acceptForSession");
    assert!(authorize_prompt(&pending, RuntimeMode::FullAccess, session, false).is_err());
    pending.options = Some(json!([
        {"decision":"acceptForSession","label":"Always allow this session"}
    ]));
    assert!(authorize_prompt(&pending, RuntimeMode::Auto, session, false).is_err());
    assert!(authorize_prompt(&pending, RuntimeMode::FullAccess, session, false).is_ok());
    assert!(authorize_prompt(&pending, RuntimeMode::FullAccess, Some("acceptAlways"), false).is_err());
}

fn resolve_prompt(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    args: Value,
) -> ResultValue {
    let (client_runtime, client_interaction) = ceilings(scope)?;
    let input: ResolveArgs = serde_json::from_value(args).map_err(error)?;
    let thread_id = valid_id(&input.thread_id, "threadId")?;
    let request_id = valid_id(&input.request_id, "requestId")?;
    if request_id.starts_with("direct-approval:") {
        return Err(forbidden("Direct approvals require desktop confirmation"));
    }
    let decision = input.decision.as_deref();
    if decision.is_none() && input.answers.is_none() {
        return Err(error("Provide `decision` or `answers`"));
    }
    if let Some(d) = decision
        && !matches!(
            d,
            "accept" | "acceptForSession" | "acceptAlways" | "decline" | "cancel"
        )
    {
        return Err(error("Invalid decision"));
    }
    if let Some(answers) = input.answers.as_ref() {
        validate_answers(answers)?;
    }
    let projection = super::thread(ctx, thread_id)?;
    let row = &projection["thread"];
    if row["id"] != thread_id || !row["deletedAt"].is_null() || !row["archivedAt"].is_null() {
        return Err(error("Thread unavailable"));
    }
    let target_runtime = serde_json::from_value::<RuntimeMode>(row["runtimeMode"].clone())
        .map_err(|_| forbidden("Invalid thread runtime mode"))?;
    let target_interaction =
        serde_json::from_value::<InteractionMode>(row["interactionMode"].clone())
            .map_err(|_| forbidden("Invalid thread interaction mode"))?;
    if target_runtime > client_runtime || target_interaction > client_interaction {
        return Err(forbidden("Thread modes exceed client ceiling"));
    }
    let pending = load_pending_request(ctx, thread_id, request_id)?;
    authorize_prompt(&pending, client_runtime, decision, input.answers.is_some())?;
    let mut cmd = json!({
        "type": "runtime-request.respond", "commandId": format!("mcp:resolve:{}", random_hex(16)),
        "maxRuntimeModeCeiling":client_runtime, "expectedRequestKind":pending.kind,
        "threadId": thread_id, "requestId": request_id,
    });
    if pending.kind == "user_input" {
        if let Some(answers) = input.answers {
            cmd["answers"] = answers;
        }
    } else if let Some(d) = decision {
        cmd["decision"] = json!(d);
    }
    let result = if pending.kind == "user_input" && decision == Some("cancel") {
        ctx.shell.dismiss_mcp_question(thread_id, request_id, client_runtime)?
    } else {
        ctx.shell.dispatch_command(&cmd).map_err(gateway_err)?
    };
    let mut out = json!({
        "threadId": thread_id, "requestId": request_id, "kind": pending.kind,
        "status": "resolved", "sequence": result["sequence"],
    });
    if let Some(d) = decision {
        out["decision"] = json!(d);
    }
    Ok(out)
}
