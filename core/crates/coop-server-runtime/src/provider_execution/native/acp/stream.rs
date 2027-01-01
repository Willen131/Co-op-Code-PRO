//! Per-prompt ACP projection. Message ids can span many chunks and tool updates
//! can omit all fields other than their stable call id and terminal status.
use super::*;
use crate::provider_execution::compaction::TokenBreakdown;
use crate::provider_execution::events::{PlanStep, ToolKind, ToolSpec, ToolStatus};
use std::time::Instant;

const MAX_SEGMENTS: usize = 16_384;
const MAX_NATIVE_ID: usize = 1024;
const INPUT_WAIT: &str = "acp:waiting_for_input";
const MAX_TOOL_ERROR_BYTES: usize = 4096;

// Most load/resume history arrives before dispatch. A provider can also mark
// replayed notifications explicitly after the prompt is already in flight.
pub(super) fn is_replay(frame: &Value) -> bool {
    let params = &frame["params"];
    [frame, params, &params["update"], &params["toolCall"]]
        .into_iter()
        .any(|scope| {
            [scope, &scope["_meta"]]
                .into_iter()
                .any(|v| v["replay"] == true || v["isReplay"] == true)
        })
}

#[derive(Default)]
pub(super) struct Stream {
    last_flush: Option<Instant>,
    bytes: usize,
    anonymous_calls: usize,
    tool_bodies: std::collections::HashSet<String>,
    waiting_for_input: bool,
    pub(super) compaction_usage: TokenBreakdown,
    pub(super) measured: bool,
}

fn text(block: &Value) -> Option<&str> {
    match block["type"].as_str() {
        Some("content") => block["content"]["text"].as_str(),
        Some("diff") => block["patch"]["text"]
            .as_str()
            .or_else(|| block["newText"].as_str()),
        _ => block["text"].as_str(),
    }
}

fn thought_key(update: &Value) -> &str {
    update["messageId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or("acp:thought")
}

fn tool_status(status: &Value) -> ToolStatus {
    match status.as_str() {
        Some("completed" | "success") => ToolStatus::Completed,
        Some("failed" | "error") => ToolStatus::Failed,
        Some("cancelled" | "canceled") => ToolStatus::Cancelled,
        Some("interrupted") => ToolStatus::Interrupted,
        _ => ToolStatus::Running,
    }
}

fn tool_snapshot(update: &Value) -> Option<Value> {
    if let Some(raw) = update.get("rawOutput").filter(|v| match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Array(a) => !a.is_empty(),
        _ => true,
    }) {
        return Some(raw.clone());
    }
    let content = update["content"].as_array().filter(|c| !c.is_empty())?;
    // A text snapshot remains appendable when the next frame is an incremental chunk.
    let mut snapshot = String::new();
    for block in content {
        let Some(part) = text(block) else {
            return Some(update["content"].clone());
        };
        snapshot.push_str(part);
    }
    (!snapshot.trim().is_empty()).then_some(Value::String(snapshot))
}

fn tool_output(update: &Value, has_body: bool) -> Option<Value> {
    if let Some(snapshot) = tool_snapshot(update) {
        return Some(snapshot);
    }
    if has_body
        || !matches!(
            tool_status(&update["status"]),
            ToolStatus::Failed | ToolStatus::Cancelled | ToolStatus::Interrupted
        )
    {
        return None;
    }
    let error = &update["error"];
    let message = [
        error,
        &error["message"],
        &error["detail"],
        &update["errorMessage"],
        &update["message"],
        &update["statusMessage"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|s| !s.is_empty())?;
    Some(Value::String(
        message[..message.floor_char_boundary(MAX_TOOL_ERROR_BYTES)].to_owned(),
    ))
}

fn tool_spec(update: &Value, has_body: bool) -> ToolSpec {
    let field = |key: &str| {
        update[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let name = field("toolName");
    let title = field("title");
    let kind =
        field("kind").filter(|kind| kind != "other" || update["sessionUpdate"] == "tool_call");
    let input = update.get("rawInput").filter(|v| !v.is_null()).cloned();
    let locations = update
        .get("locations")
        .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
        .cloned();
    let output = tool_output(update, has_body);
    let kind = if title.is_none() && kind.is_none() && locations.is_none() && input.is_none() {
        ToolKind::Dynamic {
            name,
            input,
            output,
        }
    } else {
        ToolKind::Acp {
            name,
            title,
            kind,
            locations,
            input,
            output,
        }
    };
    ToolSpec {
        status: tool_status(&update["status"]),
        kind,
    }
}

impl Stream {
    pub(super) fn finish_timing(&mut self, state: &mut Turn<'_>) {
        self.resume_input(state);
        state.retry_finished();
        if state.compaction.active {
            state.compaction_finished();
        }
        state.end_output();
    }

    fn resume_input(&mut self, state: &mut Turn<'_>) {
        if std::mem::take(&mut self.waiting_for_input) {
            state.approval_finished(INPUT_WAIT);
        }
    }

    pub(super) fn retrying(&mut self, ctx: &mut Prompt<'_, '_>, frame: &Value) {
        // Registry agents may send only attempt/delayMs on the dedicated pipe.
        if let Some(id) = ctx.state.thread_id.as_deref()
            && requests::matches_owner(frame, id)
        {
            self.resume_input(ctx.state);
            ctx.state.retry_started();
        }
    }

    async fn message(&mut self, ctx: &mut Prompt<'_, '_>, update: &Value) -> Result {
        let complete = update["sessionUpdate"] == "agent_message";
        let full;
        let part = if complete {
            let content = &update["content"];
            full = content
                .as_array()
                .map_or(std::slice::from_ref(content), Vec::as_slice)
                .iter()
                .filter_map(text)
                .collect::<Vec<_>>()
                .join("\n");
            full.as_str()
        } else if update["content"]["type"] == "text" {
            text(&update["content"]).ok_or("missing ACP text")?
        } else {
            return Ok(());
        };
        if part.is_empty() {
            return if complete {
                ctx.state.finish_active_messages().await
            } else {
                Ok(())
            };
        }
        let native_id = update["messageId"].as_str().filter(|id| !id.is_empty());
        if native_id.is_some_and(|id| id.len() > MAX_NATIVE_ID) {
            return Err("ACP message id too long".into());
        }
        self.resume_input(ctx.state);
        if let Some(index) = ctx.state.active_message_index()
            && native_id.is_some_and(|id| id != ctx.state.messages[index].0)
        {
            ctx.state.complete_message(index).await?;
        }
        let index = if let Some(index) = ctx.state.active_message_index() {
            index
        } else {
            let index = ctx.state.messages.len();
            if index >= MAX_SEGMENTS {
                return Err("too many ACP message segments".into());
            }
            let id = native_id.map_or_else(
                || format!("{}:{}:{index}", ctx.driver, ctx.job.attempt["id"]),
                str::to_owned,
            );
            ctx.state.messages.push((id, String::new()));
            index
        };
        let body = &mut ctx.state.messages[index].1;
        if complete {
            self.bytes = self.bytes.saturating_sub(body.len());
            body.clear();
        }
        self.bytes = self.bytes.saturating_add(part.len());
        if self.bytes > LIMIT {
            return Err("provider output too large".into());
        }
        append(body, part)?;
        if complete {
            ctx.state.complete_message(index).await
        } else {
            ctx.state.partial_if_due(index, &mut self.last_flush).await
        }
    }

    async fn tool(&mut self, state: &mut Turn<'_>, update: &Value) -> Result {
        let fallback;
        let key = if let Some(id) = update["toolCallId"].as_str().filter(|id| !id.is_empty()) {
            id
        } else {
            // Some older agents omit ids. Never reuse an anonymous key across starts.
            if update["sessionUpdate"] == "tool_call" {
                self.anonymous_calls += 1;
            } else if self.anonymous_calls == 0 {
                return Ok(());
            }
            fallback = format!("acp:anonymous:{}", self.anonymous_calls);
            &fallback
        };
        if update["sessionUpdate"] == "tool_call_content_chunk" {
            if let Some(delta) = text(&update["content"]) {
                state.append_item_output(key, delta).await?;
                if !delta.trim().is_empty()
                    && key.len() <= MAX_NATIVE_ID
                    && self.tool_bodies.len() < MAX_SEGMENTS
                {
                    self.tool_bodies.insert(key.to_owned());
                }
            }
            return Ok(());
        }
        let delta = update["outputDelta"]
            .as_str()
            .or_else(|| update["rawOutputDelta"].as_str())
            .filter(|s| !s.is_empty());
        if let Some(delta) = delta {
            state.append_item_output(key, delta).await?;
        }
        let body = delta.is_some_and(|s| !s.trim().is_empty()) || self.tool_bodies.contains(key);
        let spec = tool_spec(update, body);
        if spec.status != ToolStatus::Running {
            self.tool_bodies.remove(key);
        } else if key.len() <= MAX_NATIVE_ID
            && self.tool_bodies.len() < MAX_SEGMENTS
            && (body
                || matches!(
                    &spec.kind,
                    ToolKind::Acp {
                        output: Some(_),
                        ..
                    } | ToolKind::Dynamic {
                        output: Some(_),
                        ..
                    }
                ))
        {
            self.tool_bodies.insert(key.to_owned());
        }
        // Pending calls and sparse argument snapshots can precede execution.
        // An explicit running status or tool output takes precedence over input.
        let pending = matches!(update["status"].as_str(), None | Some("pending"));
        if pending
            && (delta.is_some()
                || (!update["rawOutput"].is_null() && update["rawOutput"] != "")
                || update["content"].as_array().is_some_and(|a| !a.is_empty()))
        {
            return state.upsert_executing_tool_output(key, spec).await;
        }
        if update["sessionUpdate"] == "tool_call" {
            self.resume_input(state);
        }
        if pending
            && update["sessionUpdate"] == "tool_call_update"
            && (state.tool_input_changed(key, &update["rawInput"])
                || ["rawInputDelta", "inputDelta"]
                    .iter()
                    .any(|key| update[*key].as_str().is_some_and(|s| !s.is_empty())))
        {
            state.tool_input_frame(key);
        }
        if pending {
            state.upsert_generating_tool(key, spec).await
        } else {
            state.upsert_tool_item(key, spec).await
        }
    }

    pub(super) async fn handle(&mut self, ctx: &mut Prompt<'_, '_>, u: &Value) -> Result {
        if ctx.job.access.tagged_read_only {
            acp_session::check_mode(u, None)?;
        }
        match u["sessionUpdate"].as_str() {
            Some("agent_message_chunk" | "agent_message") => self.message(ctx, u).await?,
            Some("agent_thought_chunk") => {
                if let Some(delta) = text(&u["content"]).filter(|s| !s.is_empty()) {
                    self.resume_input(ctx.state);
                    ctx.state
                        .append_reasoning(thought_key(u), delta, None)
                        .await?;
                }
            }
            Some("tool_call" | "tool_call_update" | "tool_call_content_chunk") => {
                self.tool(ctx.state, u).await?;
            }
            Some("plan" | "plan_update" | "plan_removed") => {
                let plan = u.get("plan").filter(|p| p.is_object()).unwrap_or(u);
                let removed = u["sessionUpdate"] == "plan_removed";
                if !removed && !plan["entries"].is_array() {
                    return Ok(());
                }
                let steps = plan["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(PlanStep::parse)
                    .collect();
                let key = plan["id"]
                    .as_str()
                    .or_else(|| u["planId"].as_str())
                    .unwrap_or("acp");
                ctx.state
                    .upsert_todo_plan(
                        key,
                        steps,
                        plan["explanation"].as_str(),
                        if removed {
                            Some("superseded")
                        } else {
                            plan["status"].as_str()
                        },
                    )
                    .await?;
            }
            Some("usage_update") => {
                self.record_update(&mut ctx.state.compaction, u);
                usage::publish(ctx.state).await?;
            }
            Some("state_update") => {
                match u["state"].as_str() {
                    Some("retrying") => self.retrying(ctx, u),
                    Some("waiting_for_input" | "waiting" | "paused") => {
                        self.waiting_for_input = true;
                        ctx.state.approval_started(INPUT_WAIT);
                    }
                    Some("running") => {
                        ctx.state.retry_finished();
                        self.resume_input(ctx.state);
                    }
                    Some("idle") => ctx.state.end_output(),
                    _ => {}
                }
                if matches!(u["state"].as_str(), Some("error" | "failed"))
                    || matches!(u["stopReason"].as_str(), Some("error" | "failed"))
                    || !u["error"].is_null()
                {
                    return Err(acp_session::failure(ctx.state, u, "ACP session failed"));
                }
            }
            Some("error") => return Err(acp_session::failure(ctx.state, u, "ACP session failed")),
            Some("compaction_update" | "compaction_summary_chunk") => {
                let active = ctx.state.compaction.active;
                ctx.state.finish_active_messages().await?;
                ctx.state.complete_reasoning(None).await?;
                compact(ctx, u, &mut self.compaction_usage).await?;
                // Progress rejects stale ids and duplicate completions. Only
                // accepted transitions may change the prompt's pause interval.
                match (active, ctx.state.compaction.active) {
                    (false, true) => ctx.state.compaction_started(),
                    (true, false) => ctx.state.compaction_finished(),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }
}

async fn compact(ctx: &mut Prompt<'_, '_>, u: &Value, pending: &mut TokenBreakdown) -> Result {
    if u["sessionUpdate"] == "compaction_summary_chunk" {
        if !ctx.state.compaction.active && !ctx.state.compaction.completed {
            ctx.state.compact_update(ctx.driver, u, false).await?;
        }
        if ctx.state.compaction.active
            && (u["compactionId"].is_null() || ctx.state.compaction.matches_id(u))
            && let Some(part) = u["content"]["text"].as_str().filter(|s| !s.is_empty())
        {
            append(&mut ctx.state.compaction.summary, part)?;
            ctx.job.watchdog.touch_activity();
        }
        return Ok(());
    }
    match u["status"].as_str() {
        Some("completed") => {
            let previous = ctx
                .state
                .compaction
                .completed
                .then_some(ctx.state.compaction.index);
            ctx.state.compact_update(ctx.driver, u, true).await?;
            let progress = &mut ctx.state.compaction;
            if progress.completed && previous != Some(progress.index) {
                let mut cost = std::mem::take(pending);
                cost.merge(TokenBreakdown::parse(&u["usage"]));
                if cost != Default::default() {
                    progress.ledger.add_compaction(cost);
                }
            }
        }
        Some("failed" | "cancelled") => {
            ctx.state.compact_update(ctx.driver, u, false).await?;
            return Err(acp_session::failure(
                ctx.state,
                u,
                "ACP context compaction failed",
            ));
        }
        Some("started" | "running" | "in_progress" | "inProgress" | "pending") => {
            ctx.state.compact_update(ctx.driver, u, false).await?;
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
#[path = "stream/timing_tests.rs"]
mod timing_tests;

#[cfg(test)]
#[path = "stream/prompt_tests.rs"]
mod prompt_tests;

#[cfg(test)]
#[path = "stream/tests.rs"]
mod tests;
