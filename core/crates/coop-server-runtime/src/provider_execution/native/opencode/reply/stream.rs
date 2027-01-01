//! Both v1 prompt endpoints share the same event and authoritative final-part projection.
use super::*;

#[derive(Default)]
pub(in super::super) struct Parts {
    assistants: HashSet<String>,
    tool_calls: HashMap<String, String>,
    text: HashMap<String, usize>,
    hidden: HashSet<String>,
    finished: HashSet<String>,
    published: Option<Instant>,
    bytes: usize,
}

impl Parts {
    async fn text(&mut self, state: &mut Turn<'_>, id: &str, data: &Value, done: bool) -> Result {
        let snapshot = data["text"].as_str();
        let value = snapshot
            .or_else(|| data["delta"].as_str())
            .unwrap_or_default();
        if self.finished.contains(id) && snapshot.is_none() {
            return Ok(());
        }
        if value.is_empty() && !self.text.contains_key(id) {
            return Ok(());
        }
        let index = *self.text.entry(id.to_owned()).or_insert_with(|| {
            let index = state.messages.len();
            state.messages.push((id.to_owned(), String::new()));
            index
        });
        let text = &mut state.messages[index].1;
        if snapshot.is_some() {
            if self.finished.contains(id) && value == *text {
                return Ok(());
            }
            self.bytes = self.bytes.saturating_sub(text.len());
            text.clear();
        }
        self.bytes = self.bytes.saturating_add(value.len());
        if self.bytes > LIMIT {
            return Err("OpenCode output too large".into());
        }
        append(text, value)?;
        if done || self.finished.contains(id) {
            self.finished.insert(id.to_owned());
            state.complete_message(index).await
        } else if snapshot.is_some() || value.is_empty() {
            if !value.is_empty() {
                state.observe_output();
            }
            state.flush_partial_if_due(index, &mut self.published).await
        } else {
            state.partial_if_due(index, &mut self.published).await
        }
    }
}

impl Reply {
    pub(in super::super) async fn final_parts(
        &mut self,
        state: &mut Turn<'_>,
        response: &Value,
        mid: &str,
    ) -> Result {
        for (index, part) in response["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let fallback;
            let id = if let Some(id) = part["id"].as_str() {
                id
            } else {
                fallback = format!("{mid}:{index}");
                &fallback
            };
            self.v1_part(state, id, part, true).await?;
        }
        state.finish_active_messages().await?;
        state.complete_reasoning(None).await
    }

    async fn v1_part(
        &mut self,
        state: &mut Turn<'_>,
        id: &str,
        part: &Value,
        done: bool,
    ) -> Result {
        if id.is_empty()
            || id.len() > 1024
            || (self.v1.text.len() >= MAX_PARTS && !self.v1.text.contains_key(id))
        {
            return Err("invalid OpenCode part id or too many parts".into());
        }
        if part["ignored"] == true || part["synthetic"] == true {
            if self.v1.hidden.len() >= MAX_PARTS {
                return Err("too many hidden OpenCode parts".into());
            }
            self.v1.hidden.insert(id.to_owned());
            return Ok(());
        }
        match part["type"].as_str() {
            Some("reasoning") => self.reason(state, id, part, done).await,
            Some("text") => self.v1.text(state, id, part, done).await,
            Some("tool") => {
                let tool = &part["state"];
                let status = match tool["status"].as_str() {
                    Some("completed") => ToolStatus::Completed,
                    Some("error" | "failed") => ToolStatus::Failed,
                    Some("cancelled" | "canceled") => ToolStatus::Cancelled,
                    _ => ToolStatus::Running,
                };
                let output = tool
                    .get("output")
                    .filter(|v| !v.is_null())
                    .or_else(|| tool.get("error"));
                let spec =
                    ToolSpec::dynamic(status, part["tool"].as_str(), tool.get("input"), output);
                let todos = tool
                    .pointer("/metadata/todos")
                    .unwrap_or(&tool["input"]["todos"]);
                if self.v1.tool_calls.len() >= MAX_PARTS && !self.v1.tool_calls.contains_key(id) {
                    return Err("too many OpenCode tool parts".into());
                }
                // Sparse updates can omit callID. Keep the same key through completion.
                let key = self
                    .v1
                    .tool_calls
                    .entry(id.to_owned())
                    .or_insert_with(|| {
                        part["callID"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(id)
                            .to_owned()
                    })
                    .clone();
                self.tool(state, &key, spec, todos, tool["status"] == "pending")
                    .await
            }
            Some("step-start") => {
                state.retry_finished();
                Ok(())
            }
            Some("step-finish") => {
                state.end_output();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub(in super::super) async fn v1_event(
        &mut self,
        state: &mut Turn<'_>,
        session: &str,
        event: &Value,
    ) -> Result {
        let p = &event["properties"];
        match event["type"].as_str() {
            Some("message.updated") => {
                let info = &p["info"];
                if info["sessionID"] == session && info["role"] == "assistant" {
                    if info["id"]
                        .as_str()
                        .is_some_and(|id| self.prior_messages.contains(id))
                    {
                        return Ok(());
                    }
                    if info["summary"] == true {
                        if info["time"]["completed"].is_number() {
                            state.compaction_finished();
                        } else {
                            state.compaction_started();
                        }
                        return Ok(());
                    }
                    if let Some(id) = info["id"].as_str() {
                        if self.v1.assistants.len() >= MAX_PARTS || id.len() > 1024 {
                            return Err("too many OpenCode messages or invalid id".into());
                        }
                        self.v1.assistants.insert(id.to_owned());
                    }
                    self.usage.record(state, info).await?;
                }
            }
            Some("session.error") if p["sessionID"] == session => {
                state.end_output();
                let detail = extract_json_error(&p["error"])
                    .or_else(|| extract_json_error(p))
                    .unwrap_or_else(|| "OpenCode execution failed".to_owned());
                state.record_failure(p, &detail);
                return Err(ProviderExecError::failed(detail));
            }
            Some("session.status") if p["sessionID"] == session => {
                match p["status"]["type"].as_str() {
                    Some("retry") => state.retry_started(),
                    Some("busy") => state.retry_finished(),
                    Some("idle") => state.end_output(),
                    _ => {}
                }
            }
            Some("session.idle") if p["sessionID"] == session => state.end_output(),
            Some("session.compacted") if p["sessionID"] == session => state.compaction_finished(),
            Some("todo.updated") if p["sessionID"] == session => {
                self.todos(state, &p["todos"]).await?;
            }
            Some("message.part.updated" | "message.part.delta") => {
                let part = p.get("part").unwrap_or(p);
                if part["sessionID"] != session
                    || part["messageID"]
                        .as_str()
                        .is_some_and(|mid| !self.v1.assistants.contains(mid))
                {
                    return Ok(());
                }
                if event["type"] == "message.part.updated"
                    && let Some(id) = part["id"].as_str()
                {
                    self.v1_part(state, id, part, part["time"]["end"].is_number())
                        .await?;
                } else if p["field"] == "state.raw"
                    && p["delta"].as_str().is_some_and(|delta| !delta.is_empty())
                    && let Some(key) = p["partID"]
                        .as_str()
                        .and_then(|id| self.v1.tool_calls.get(id))
                {
                    state.tool_input_frame(key);
                } else if p["field"] == "text"
                    && let Some(id) = p["partID"].as_str()
                {
                    if self.v1.hidden.contains(id) || id.is_empty() {
                        return Ok(());
                    }
                    if self.reasoning.contains_key(id) {
                        self.reason(state, id, p, false).await?;
                    } else if self.v1.text.contains_key(id)
                        || (id.len() <= 1024 && self.v1.text.len() < MAX_PARTS)
                    {
                        self.v1.text(state, id, p, false).await?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Default)]
pub(in super::super) struct Events {
    decoder: rpc::SseDecoder,
    line: Vec<u8>,
    size: usize,
}

impl Events {
    const MAX_LINE_CAPACITY: usize = 64 * 1024;

    pub(in super::super) fn frames(&mut self, bytes: &[u8]) -> Result<Vec<rpc::SseFrame>> {
        self.size = self.size.saturating_add(bytes.len());
        if self.size > LIMIT {
            self.line = Vec::new();
            return Err("OpenCode event too large".into());
        }
        if !bytes.ends_with(b"\n") {
            self.line.extend_from_slice(bytes);
            return Ok(Vec::new());
        }
        // Complete lines already have a contiguous buffer in the HTTP chunk.
        let line = if self.line.is_empty() {
            bytes
        } else {
            self.line.extend_from_slice(bytes);
            self.line.as_slice()
        };
        if line == b"\n" || line == b"\r\n" {
            self.size = 0;
        }
        let frames = std::str::from_utf8(line)
            .map(|line| self.decoder.push(line))
            .map_err(|_| ProviderExecError::from("invalid SSE text"));
        if self.line.capacity() > Self::MAX_LINE_CAPACITY {
            self.line = Vec::new();
        } else {
            self.line.clear();
        }
        frames
    }

    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Value>> {
        self.frames(bytes)?
            .into_iter()
            .map(|frame| {
                serde_json::from_str(&frame.data)
                    .map_err(|_| ProviderExecError::from("invalid OpenCode event"))
            })
            .collect()
    }
}

pub(in super::super) async fn stream_v1_async(
    server: &Server,
    mut stream: Response,
    session: &str,
    job: &Job,
    state: &mut Turn<'_>,
    reply: &mut Reply,
) -> Result {
    let mut events = Events::default();
    loop {
        let chunk = stream
            .chunk()
            .await
            .map_err(|_| "OpenCode stream failed")?
            .ok_or("OpenCode stream closed")?;
        for bytes in chunk.split_inclusive(|b| *b == b'\n') {
            for event in events.push(bytes)? {
                let p = &event["properties"];
                let kind = event["type"].as_str();
                v1_interaction(server, session, job, state, &event).await?;
                reply.v1_event(state, session, &event).await?;
                if p["sessionID"] == session
                    && (kind == Some("session.idle")
                        || (kind == Some("session.status") && p["status"]["type"] == "idle"))
                {
                    return Ok(());
                }
            }
        }
    }
}

pub(in super::super) async fn stream_v1(
    server: &Server,
    job: &Job,
    mut stream: Response,
    session: &str,
    state: &mut Turn<'_>,
    reply: &mut Reply,
    request: impl std::future::Future<Output = Result<Value>>,
) -> Result<Value> {
    tokio::pin!(request);
    let mut events = Events::default();
    loop {
        // Only race network reads: dropping a pending projection write loses its receipt.
        let chunk = tokio::select! {
            response = &mut request => return response,
            chunk = stream.chunk() => match chunk {
                Ok(Some(bytes)) => bytes,
                _ => return request.await,
            }
        };
        for bytes in chunk.split_inclusive(|b| *b == b'\n') {
            for event in events.push(bytes)? {
                v1_interaction(server, session, job, state, &event).await?;
                reply.v1_event(state, session, &event).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_large_line_releases_storage_and_preserves_next_event() -> Result {
        let mut events = Events::default();
        let payload = "a".repeat(Events::MAX_LINE_CAPACITY + 1);
        assert!(events.frames(b"data: ")?.is_empty());
        assert!(events.frames(payload.as_bytes())?.is_empty());
        assert!(events.frames(b"\r\n")?.is_empty());
        assert_eq!(events.line.capacity(), 0);
        assert_eq!(events.frames(b"\n")?[0].data, payload);
        assert!(events.frames(b"data: next\n")?.is_empty());
        assert_eq!(events.frames(b"\n")?[0].data, "next");
        assert_eq!(events.line.capacity(), 0);
        Ok(())
    }
}
