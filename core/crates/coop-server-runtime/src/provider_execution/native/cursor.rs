use super::*;
use crate::provider_execution::{
    compaction::TokenBreakdown,
    events::{PlanStep, ToolSpec, ToolStatus},
};
use coop_provider_cursor::cli::{CliEvent, CliSession, CliTool};

mod usage;
use usage::Meter;

pub(super) fn arguments(job: &Job) -> Result<Vec<String>> {
    let mut args = vec![
        "--print".into(),
        "--output-format".into(),
        "stream-json".into(),
    ];
    if job.access.interaction == coop_primitives::InteractionMode::Plan {
        args.push("--mode=plan".into());
    } else if job.access.read_only {
        args.push("--mode=ask".into());
    } else if full(job) {
        args.push("--force".into());
    }
    if model(job)? != "default" {
        args.extend(["--model".into(), model(job)?.into()]);
    }
    if let Some(id) = &job.resume {
        if id.starts_with('-') || id.contains(char::is_control) {
            return Err("invalid Cursor session".into());
        }
        args.extend(["--resume".into(), id.clone()]);
    }
    Ok(args)
}

pub(super) async fn run(mut pipe: Pipe, job: &Job, state: &mut Turn<'_>) -> Result {
    let prompt_text = if job.requested_compaction() {
        coop_provider_cursor::translate_compact_command(&job.text)
    } else {
        crate::provider_execution::plan_context::provider_prompt(job).into_owned()
    };
    pipe.input
        .write_all(prompt_text.as_bytes())
        .await
        .map_err(|_| "Cursor stdin closed")?;
    drop(pipe.input);
    // Cursor accepts the whole prompt at EOF. The subsequent init is a session
    // announcement, not a second prompt or the start of model output.
    if job.requested_compaction() {
        state.compaction_started();
    } else {
        state.mark_prompt_dispatched();
    }
    let mut session = CliSession::default();
    let mut reply = CursorReply::default();
    let mut meter = Meter::default();
    loop {
        let (frame, _) = required_frame(&mut pipe.output, &mut pipe.partial_frame).await?;
        if frame["isReplay"] == true || frame["is_replay"] == true {
            continue;
        }
        if let Some(parent) = frame["parent_tool_use_id"].as_str() {
            if state.has_started()
                && frame["session_id"]
                    .as_str()
                    .is_none_or(|id| state.thread_id.as_deref() == Some(id))
                && let Some(call) = CliTool::decode(&frame)
                && let Some(id) = call.id
            {
                state
                    .upsert_child_tool(parent, id, tool_spec(&call))
                    .await?;
            }
            continue;
        }
        let event = decode(
            &mut session,
            state,
            &frame,
            job.resume.as_deref(),
            &mut meter,
        )
        .await?;
        if let CliEvent::Started(id) = event {
            running(job, state, id.to_owned()).await?;
            meter.usage(state, &frame).await?;
            continue;
        }
        if !state.has_started() || state.thread_id.is_none() {
            continue;
        }
        if let Some(raw) = reply.questions(&frame)? {
            let request = CliTool::decode(&frame)
                .and_then(|call| call.id)
                .or_else(|| frame["request_id"].as_str())
                .unwrap_or_default();
            state.tool_input_frame(request);
            questions::ask(job, state, &raw).await?;
        }
        match event {
            CliEvent::Text(part) => {
                reply.assistant(state, &frame, &part).await?;
            }
            CliEvent::Completed(result) => {
                if job.requested_compaction() {
                    let text = if result.is_empty() {
                        state.messages.last().map_or("", |(_, body)| body.as_str())
                    } else {
                        result
                    };
                    state.compaction.finish(
                        "cursor",
                        &json!({"summary": if text.is_empty() { "Context compacted" } else { text }}),
                    );
                }
                reply.finish(state, result).await?;
                if job.requested_compaction() {
                    state.compaction_finished();
                }
                return Ok(());
            }
            CliEvent::Other if frame["type"] == "stream_event" => {
                reply.stream(state, &frame["event"]).await?;
            }
            CliEvent::Other if frame["type"] == "tool_call" => {
                if let Some(call) = CliTool::decode(&frame) {
                    reply.tool(state, call).await?;
                }
            }
            CliEvent::Other if frame["type"] == "assistant" => {
                reply.assistant(state, &frame, "").await?;
            }
            CliEvent::Other if matches!(frame["type"].as_str(), Some("thinking" | "reasoning")) => {
                let id = frame["id"].as_str().unwrap_or("cursor-thinking");
                if let Some(delta) = frame["delta"].as_str().or_else(|| frame["text"].as_str()) {
                    reply.last_segment = None;
                    let streaming = frame["delta"].is_string() || frame["subtype"] == "delta";
                    state.reasoning_frame(id, delta, None, streaming).await?;
                }
                if matches!(frame["subtype"].as_str(), Some("completed" | "ended")) {
                    state.complete_reasoning(Some(id)).await?;
                }
            }
            CliEvent::Other if frame["type"] == "system" => match frame["subtype"].as_str() {
                Some("api_retry") => state.retry_started(),
                Some("status") if frame["status"] == "compacting" => state.compaction_started(),
                Some("compact_boundary") => state.compaction_finished(),
                _ => {}
            },
            _ => {}
        }
    }
}

async fn decode<'a>(
    session: &mut CliSession,
    state: &mut Turn<'_>,
    frame: &'a Value,
    resume: Option<&str>,
    meter: &mut Meter,
) -> Result<CliEvent<'a>> {
    let event = session.decode(frame, resume);
    if let Err(err) = &event
        && (matches!(frame["type"].as_str(), Some("result" | "error")) || frame["is_error"] == true)
        && frame["session_id"].as_str().is_none_or(|id| {
            state.thread_id.as_deref().is_none_or(|owner| id == owner)
                && resume.is_none_or(|owner| id == owner)
        })
    {
        state.record_failure(frame, err);
    }
    // Init is recorded once, after running() has bound the session. Reject
    // foreign results before accepting even their final usage or error detail.
    if let Some(native) = state.thread_id.as_deref()
        && !(frame["type"] == "system" && frame["subtype"] == "init")
        && (event.is_ok() || frame["session_id"] == native)
    {
        meter.usage(state, frame).await?;
    }
    event.map_err(ProviderExecError::failed)
}

fn tool_spec(call: &CliTool<'_>) -> ToolSpec {
    let status = if call.failed {
        ToolStatus::Failed
    } else if call.completed {
        ToolStatus::Completed
    } else {
        ToolStatus::Running
    };
    ToolSpec::dynamic(status, call.name, call.input, call.output)
}

#[derive(Default)]
struct CursorReply {
    question_ids: std::collections::HashSet<String>,
    segments: std::collections::HashMap<String, usize>,
    last_segment: Option<usize>,
    text_bytes: usize,
    stream_id: Option<String>,
    tool_block: Option<(Option<u64>, String)>,
    last_flush: Option<std::time::Instant>,
    calls: usize,
    anonymous: std::collections::HashMap<String, std::collections::VecDeque<String>>,
}

impl CursorReply {
    async fn generating(state: &mut Turn<'_>, block: &Value) -> Result {
        let name = block["name"].as_str();
        if let Some(id) = block["id"].as_str().filter(|id| !id.is_empty()) {
            let spec = ToolSpec::dynamic(ToolStatus::Running, name, block.get("input"), None);
            state.upsert_generating_tool(id, spec).await?;
        } else if name.is_some() {
            state.tool_input_frame("");
        }
        Ok(())
    }

    fn questions(&mut self, frame: &Value) -> Result<Option<Value>> {
        let (raw, id) = if frame["type"] == "user_input_request" {
            let id = ["request_id", "requestId", "id"]
                .iter()
                .find_map(|key| frame[*key].as_str());
            (&frame["questions"], id)
        } else if let Some(call) = CliTool::decode(frame)
            && !call.failed
            && !call.completed
            && matches!(
                call.name,
                Some("askQuestion" | "ask_question" | "AskQuestion" | "AskUserQuestion")
            )
            && let Some(input) = call.input
        {
            (&input["questions"], call.id)
        } else {
            return Ok(None);
        };
        let Some(mut list) = raw
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 64)
            .cloned()
        else {
            return Ok(None);
        };
        if let Some(id) = id.filter(|s| !s.trim().is_empty()) {
            if self.question_ids.contains(id) {
                return Ok(None);
            }
            if id.len() > 1024 || self.question_ids.len() >= 1024 {
                return Err("Cursor question limit exceeded".into());
            }
            self.question_ids.insert(id.to_owned());
        }
        for q in &mut list {
            if let Some(multiple) = q["allowMultiple"].as_bool() {
                q["multiSelect"] = json!(multiple);
            }
            if let Some(options) = q.get_mut("options").and_then(Value::as_array_mut) {
                for opt in options {
                    if opt.get("value").is_none() && opt["id"].is_string() {
                        opt["value"] = opt["id"].clone();
                    }
                }
            }
        }
        Ok(Some(Value::Array(list)))
    }

    async fn stream(&mut self, state: &mut Turn<'_>, event: &Value) -> Result {
        match event["type"].as_str() {
            Some("message_start") => {
                state.retry_finished();
                self.tool_block = None;
                self.stream_id = event["message"]["id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 1024)
                    .map(str::to_owned);
            }
            Some("content_block_start") if event["content_block"]["type"] == "tool_use" => {
                Self::generating(state, &event["content_block"]).await?;
                self.tool_block = event["content_block"]["id"]
                    .as_str()
                    .map(|id| (event["index"].as_u64(), id.to_owned()));
            }
            Some("content_block_stop") => {
                self.tool_block = None;
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                if let Some(part) = delta["text"].as_str().filter(|part| !part.is_empty()) {
                    let id = self.stream_id.clone();
                    self.text(state, id.as_deref(), part, true, true).await?;
                } else if let Some(part) = delta["thinking"].as_str() {
                    self.last_segment = None;
                    state
                        .append_reasoning("cursor-thinking", part, None)
                        .await?;
                } else if delta["partial_json"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
                {
                    let key = self
                        .tool_block
                        .as_ref()
                        .filter(|(index, _)| *index == event["index"].as_u64())
                        .map_or("", |(_, id)| id.as_str());
                    state.tool_input_frame(key);
                    state.mark_meaningful_progress();
                }
            }
            Some("message_stop") => {
                state.end_output();
                self.tool_block = None;
                self.stream_id = None;
                state.finish_active_messages().await?;
                state.complete_reasoning(None).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn assistant(&mut self, state: &mut Turn<'_>, frame: &Value, text: &str) -> Result {
        let delta = frame["subtype"] == "delta" || frame["partial"] == true;
        for block in frame["message"]["content"].as_array().into_iter().flatten() {
            if block["type"] == "tool_use" {
                Self::generating(state, block).await?;
            }
            if matches!(block["type"].as_str(), Some("thinking" | "reasoning"))
                && let Some(part) = block["thinking"]
                    .as_str()
                    .or_else(|| block["text"].as_str())
            {
                self.last_segment = None;
                state
                    .reasoning_frame("cursor-thinking", part, block["id"].as_str(), delta)
                    .await?;
            }
        }
        if text.is_empty() {
            return Ok(());
        }
        // An anonymous frame without a stop marker may be the first chunk of a live
        // response. Keep it open only until a new segment, tool, thought or result.
        let native = frame["message"]["id"]
            .as_str()
            .or_else(|| frame["message_id"].as_str())
            .filter(|id| !id.is_empty() && id.len() <= 1024);
        let live = !frame.is_null()
            && (native.is_none() || delta)
            && frame["message"]["stop_reason"].is_null()
            && frame["status"] != "completed";
        self.text(state, native, text, delta, live).await
    }

    async fn text(
        &mut self,
        state: &mut Turn<'_>,
        native: Option<&str>,
        text: &str,
        delta: bool,
        live: bool,
    ) -> Result {
        let existing = native
            .and_then(|key| self.segments.get(key))
            .copied()
            .or_else(|| {
                self.last_segment.filter(|&i| {
                    state.active_message_index() == Some(i)
                        && (native.is_none() || state.messages[i].0 == format!("cursor:{i}"))
                })
            });
        let index = if let Some(index) = existing {
            if let Some(id) = native {
                self.segments.insert(id.to_owned(), index);
            }
            let previous = &mut state.messages[index].1;
            if !delta && previous == text {
                if !live && state.active_message_index() == Some(index) {
                    state.finish_active_messages().await?;
                }
                return Ok(());
            }
            let append =
                delta || (native.is_none() && live && !text.starts_with(previous.as_str()));
            if !append {
                self.text_bytes = self.text_bytes.saturating_sub(previous.len());
            }
            self.text_bytes = self.text_bytes.saturating_add(text.len());
            if self.text_bytes > LIMIT {
                return Err("Cursor output too large".into());
            }
            if append {
                previous.push_str(text);
            } else {
                text.clone_into(previous);
            }
            index
        } else {
            self.text_bytes = self.text_bytes.saturating_add(text.len());
            if self.text_bytes > LIMIT || state.messages.len() >= 16_384 {
                return Err("Cursor output too large".into());
            }
            let index = state.messages.len();
            if let Some(id) = native {
                self.segments.insert(id.to_owned(), index);
            }
            let id = native.map_or_else(|| format!("cursor:{index}"), str::to_owned);
            state.messages.push((id, text.to_owned()));
            self.last_segment = Some(index);
            index
        };
        if live && delta {
            state.partial_if_due(index, &mut self.last_flush).await
        } else if live {
            // Leave anonymous snapshots open for corrections without treating
            // their arrival times as evidence of token streaming.
            state.observe_output();
            state
                .flush_partial_if_due(index, &mut self.last_flush)
                .await
        } else {
            state.complete_message(index).await
        }
    }

    async fn finish(&mut self, state: &mut Turn<'_>, result: &str) -> Result {
        state.end_output();
        // Some CLI versions echo the full response in result, others only the last segment.
        let echo = self.text_bytes == result.len()
            && state
                .messages
                .iter()
                .flat_map(|(_, text)| text.bytes())
                .eq(result.bytes());
        if !result.is_empty() && !echo {
            if let Some(index) = self.last_segment {
                if state.messages[index].1 == result {
                    state.finish_active_messages().await?;
                    return state.complete_reasoning(None).await;
                }
                if self
                    .text_bytes
                    .saturating_sub(state.messages[index].1.len())
                    .saturating_add(result.len())
                    > LIMIT
                {
                    return Err("Cursor output too large".into());
                }
                result.clone_into(&mut state.messages[index].1);
                state.complete_message(index).await?;
            } else if state.messages.last().is_none_or(|(_, text)| text != result) {
                self.assistant(state, &Value::Null, result).await?;
            }
        }
        state.finish_active_messages().await?;
        state.complete_reasoning(None).await
    }

    fn call_id(&mut self, tool: &CliTool<'_>) -> String {
        if let Some(id) = tool.id {
            return id.to_owned();
        }
        let name = tool.name.unwrap_or_default();
        if tool.completed
            && let Some(queue) = self.anonymous.get_mut(name)
            && let Some(id) = queue.pop_front()
        {
            if queue.is_empty() {
                self.anonymous.remove(name);
            }
            return id;
        }
        self.calls += 1;
        let id = format!("cursor:anonymous:{}", self.calls);
        if !tool.completed {
            self.anonymous
                .entry(name.to_owned())
                .or_default()
                .push_back(id.clone());
        }
        id
    }

    async fn tool(&mut self, state: &mut Turn<'_>, call: CliTool<'_>) -> Result {
        if !call.completed {
            self.last_segment = None;
        }
        let id = self.call_id(&call);
        state.upsert_tool_item(&id, tool_spec(&call)).await?;
        if let Some(todos) = call.todos() {
            let steps = todos
                .iter()
                .filter(|todo| {
                    !matches!(
                        todo["status"].as_str(),
                        Some("cancelled" | "canceled" | "skipped")
                    )
                })
                .filter_map(PlanStep::parse)
                .collect();
            state.upsert_todo_plan("cursor", steps, None, None).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
