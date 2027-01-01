//! Correlated Codex notifications collected both before and after turn/start acknowledges.
use super::super::{Job, compaction::Progress, events::PlanStep, native::questions};
use super::{
    AsyncRead, BufReader, InboundFrame, JsonRpcRouter, MAX_OUTPUT, Result, Turn, items,
    messages::MessageIndex, read_pending,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

const MAX_PLANS: usize = 128;
const MAX_ID_BYTES: usize = 1024;

pub(super) fn buffer_early(method: &str) -> bool {
    matches!(
        method,
        "error"
            | "item/agentMessage/delta"
            | "item/plan/delta"
            | "turn/plan/updated"
            | "item/reasoning/delta"
            | "item/reasoning/textDelta"
            | "item/reasoning/summaryTextDelta"
            | "item/commandExecution/outputDelta"
            | "item/fileChange/outputDelta"
            | "item/toolCall/outputDelta"
            | "item/mcpToolCall/progress"
            | "item/started"
            | "item/completed"
            | "turn/completed"
            | "thread/tokenUsage/updated"
    )
}

// A stop may already be committed. Let terminal publication merge only this turn's
// final readings without reopening its running state or executing reverse requests.
pub(super) async fn drain_usage(
    rpc: &JsonRpcRouter,
    output: &mut BufReader<impl AsyncRead + Unpin>,
    partial: &mut Vec<u8>,
    thread: &str,
    turn: &str,
    progress: &mut Progress,
    meter: &mut super::usage::Meter,
) {
    while let Ok(frame) = read_pending(rpc, output, partial).await {
        let InboundFrame::Notification {
            method,
            params: Some(v),
            ..
        } = frame
        else {
            continue;
        };
        if v["threadId"] != thread || v["isReplay"] == true {
            continue;
        }
        match method.as_str() {
            "thread/tokenUsage/updated" if v["turnId"] == turn => {
                meter.record(progress, &v["tokenUsage"]);
            }
            "turn/completed" if v["turn"]["id"] == turn => {
                progress.record_cost(None, v["turn"]["durationMs"].as_u64());
                if v["turn"]["tokenUsage"].is_object() {
                    meter.record(progress, &v["turn"]["tokenUsage"]);
                }
                break;
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct Proposal {
    text: String,
    last_flush: Option<Instant>,
    dirty: bool,
}

#[derive(Default)]
pub(super) struct Updates {
    pub(super) meter: super::usage::Meter,
    messages: MessageIndex,
    closed_reasoning: HashSet<String>,
    proposals: HashMap<String, Option<Proposal>>,
    plan_bytes: usize,
}

fn key(raw: &Value) -> Result<&str> {
    raw.as_str()
        .filter(|id| !id.trim().is_empty() && id.len() <= MAX_ID_BYTES)
        .ok_or_else(|| "invalid Codex item id".into())
}

impl Updates {
    async fn proposal(
        &mut self,
        state: &mut Turn<'_>,
        id: &str,
        text: &str,
        done: bool,
    ) -> Result<()> {
        if !done && text.is_empty() {
            return Ok(());
        }
        if self.proposals.len() >= MAX_PLANS && !self.proposals.contains_key(id) {
            return Err("too many Codex plans".into());
        }
        let slot = self
            .proposals
            .entry(id.to_owned())
            .or_insert_with(|| Some(Proposal::default()));
        let Some(plan) = slot else { return Ok(()) };
        self.plan_bytes = self.plan_bytes.saturating_add(text.len());
        if self.plan_bytes > MAX_OUTPUT {
            return Err("Codex plan output limit exceeded".into());
        }
        if done {
            let final_text = if text.is_empty() { &plan.text } else { text };
            if !final_text.trim().is_empty() {
                state.observe_output();
                state.upsert_proposed_plan(id, final_text, true).await?;
            }
            state.end_output();
            *slot = None;
            return Ok(());
        }
        state.stream_frame();
        plan.text.push_str(text);
        plan.dirty = true;
        if plan
            .last_flush
            .is_none_or(|last| last.elapsed() >= super::FLUSH_INTERVAL)
        {
            state.upsert_proposed_plan(id, &plan.text, false).await?;
            plan.last_flush = Some(Instant::now());
            plan.dirty = false;
        }
        Ok(())
    }

    pub(super) async fn flush(&self, state: &mut Turn<'_>) -> Result<()> {
        for (id, slot) in &self.proposals {
            if let Some(plan) = slot.as_ref().filter(|plan| plan.dirty) {
                state.upsert_proposed_plan(id, &plan.text, false).await?;
            }
        }
        Ok(())
    }

    async fn item(
        &mut self,
        job: &Job,
        state: &mut Turn<'_>,
        item: &Value,
        done: bool,
    ) -> Result<()> {
        if item["type"] == "collabAgentToolCall" {
            state.compaction.ledger.has_subagents = true;
        }
        match item["type"].as_str() {
            Some("contextCompaction") => state.compact_update("codex", item, done).await?,
            Some("agentMessage") if done => {
                let id = key(&item["id"])?;
                if !self.messages.accepts(id) {
                    return Ok(());
                }
                let text = match &item["text"] {
                    Value::String(text) => text.as_str(),
                    Value::Null => "",
                    _ => return Err("invalid Codex message text".into()),
                };
                let prompts = item["questions"]
                    .as_array()
                    .filter(|qs| item["delivery"] == "async" && !qs.is_empty());
                let body = prompts.and_then(|qs| super::messages::without_question_list(text, qs));
                if let Some(index) =
                    self.messages
                        .complete(&mut state.messages, id, body.unwrap_or(text))?
                {
                    state.complete_message(index).await?;
                }
                if prompts.is_some() {
                    state.model_action();
                    state.finish_active_messages().await?;
                    state.complete_reasoning(None).await?;
                    questions::ask_message(job, state, &item["questions"]).await?;
                }
            }
            Some("plan") if done => {
                self.proposal(
                    state,
                    key(&item["id"])?,
                    item["text"].as_str().unwrap_or_default(),
                    true,
                )
                .await?;
            }
            Some("reasoning") if done => {
                let id = key(&item["id"])?;
                if self.closed_reasoning.len() >= super::messages::MAX_ITEMS
                    && !self.closed_reasoning.contains(id)
                {
                    return Err("too many Codex reasoning items".into());
                }
                if self.closed_reasoning.insert(id.to_owned()) {
                    if ["summary", "content"].iter().any(|field| {
                        item[*field].as_array().is_some_and(|parts| {
                            parts
                                .iter()
                                .any(|part| part.as_str().is_some_and(|s| !s.is_empty()))
                        })
                    }) {
                        state.observe_output();
                    }
                    state.complete_reasoning(Some(id)).await?;
                }
            }
            _ => {
                if let Some(spec) = items::tool(item, done) {
                    state.upsert_tool_item(key(&item["id"])?, spec).await?;
                }
            }
        }
        Ok(())
    }

    pub(super) async fn apply(
        &mut self,
        job: &Job,
        state: &mut Turn<'_>,
        method: &str,
        v: &Value,
    ) -> Result<()> {
        match method {
            "error" if v["willRetry"] == true => state.retry_started(),
            "item/started" | "item/completed" => {
                self.item(job, state, &v["item"], method == "item/completed")
                    .await?
            }
            "turn/plan/updated" => {
                let Some(plan) = v["plan"].as_array() else {
                    return Ok(());
                };
                let steps = plan.iter().filter_map(PlanStep::parse).collect();
                state
                    .upsert_todo_plan(key(&v["turnId"])?, steps, v["explanation"].as_str(), None)
                    .await?;
            }
            "item/plan/delta" => {
                let delta = v["delta"].as_str().ok_or("missing Codex plan delta")?;
                self.proposal(state, key(&v["itemId"])?, delta, false)
                    .await?;
            }
            "thread/tokenUsage/updated" => {
                self.meter.record(&mut state.compaction, &v["tokenUsage"]);
                state.publish_usage(false).await?;
                state.evaluate_budget(None)?;
            }
            "item/agentMessage/delta" => {
                let id = key(&v["itemId"])?;
                let delta = v["delta"].as_str().ok_or("missing Codex delta")?;
                if !delta.is_empty() && self.messages.accepts(id) {
                    if state.active_message_index().is_none() {
                        state.complete_reasoning(None).await?;
                    }
                    state.stream_frame();
                }
                if let Some(index) = self.messages.delta(&mut state.messages, id, delta)? {
                    state.partial(index).await?;
                    self.messages.mark_published();
                }
            }
            "item/reasoning/delta"
            | "item/reasoning/textDelta"
            | "item/reasoning/summaryTextDelta" => {
                let id = key(&v["itemId"])?;
                if self.closed_reasoning.contains(id) {
                    return Ok(());
                }
                let delta = v["delta"].as_str().ok_or("missing Codex reasoning delta")?;
                let field = if method == "item/reasoning/summaryTextDelta" {
                    "summaryIndex"
                } else {
                    "contentIndex"
                };
                let part = format!("{field}:{}", v[field].as_u64().unwrap_or_default());
                state.append_reasoning(id, delta, Some(&part)).await?;
            }
            "item/mcpToolCall/progress" => {
                if let Some(message) = v["message"].as_str().filter(|s| !s.is_empty()) {
                    state
                        .append_item_output(key(&v["itemId"])?, message)
                        .await?;
                }
            }
            "item/commandExecution/outputDelta"
            | "item/fileChange/outputDelta"
            | "item/toolCall/outputDelta" => {
                let delta = v["delta"].as_str().ok_or("missing Codex output delta")?;
                state.append_item_output(key(&v["itemId"])?, delta).await?;
            }
            _ => {}
        }
        Ok(())
    }
}
