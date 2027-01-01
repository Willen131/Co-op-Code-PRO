//! One streaming assistant message per run. A segment keeps its original position.
use super::*;

impl Turn<'_> {
    pub(crate) fn active_message_index(&self) -> Option<usize> {
        self.active_message
    }

    pub(crate) async fn partial_if_due(
        &mut self,
        index: usize,
        last_flush: &mut Option<Instant>,
    ) -> ExecResult {
        if !self.completed_messages.contains(&index)
            && self.messages.get(index).is_some_and(|(_, s)| !s.is_empty())
        {
            if self.active_message != Some(index) {
                self.finish_active_messages().await?;
                self.complete_reasoning(None).await?;
            }
            self.stream_frame();
        }
        self.flush_partial_if_due(index, last_flush).await
    }

    pub(crate) async fn flush_partial_if_due(
        &mut self,
        index: usize,
        last_flush: &mut Option<Instant>,
    ) -> ExecResult {
        if self.active_message != Some(index)
            || last_flush.is_none_or(|t| t.elapsed() >= FLUSH_INTERVAL)
        {
            self.partial(index).await?;
            *last_flush = Some(Instant::now());
        } else {
            self.job.watchdog.touch_activity();
        }
        Ok(())
    }

    pub(crate) async fn partial(&mut self, index: usize) -> ExecResult {
        if self.completed_messages.contains(&index) {
            // A late provider correction may replace the final text, never reopen the dot.
            return self.write_message(index, false).await;
        }
        if self.active_message != Some(index) {
            self.finish_active_messages().await?;
            self.complete_reasoning(None).await?;
        }
        self.write_message(index, true).await
    }

    pub(crate) async fn complete_message(&mut self, index: usize) -> ExecResult {
        if self
            .messages
            .get(index)
            .is_some_and(|(_, text)| !text.is_empty())
        {
            self.observe_output();
        }
        if self.active_message != Some(index) && !self.completed_messages.contains(&index) {
            self.finish_active_messages().await?;
            self.complete_reasoning(None).await?;
        }
        self.write_message(index, false).await
    }

    pub(crate) async fn finish_active_messages(&mut self) -> ExecResult {
        if let Some(index) = self.active_message {
            self.end_output();
            self.write_message(index, false).await?;
        }
        Ok(())
    }

    async fn write_message(&mut self, index: usize, streaming: bool) -> ExecResult {
        self.job.watchdog.touch_activity();
        let (now, ordinal) = self
            .item_position(self.message_positions.get(&index).copied())
            .map_err(|_| "cannot determine streaming message position")?;
        let message = self
            .message_pair(index, ordinal, &now, streaming)
            .ok_or("missing streaming message")?;
        let batch = self.batch("message", now, message);
        self.sink
            .commit_command(batch)
            .await
            .map_err(|_| "cannot persist streaming message")?;
        self.message_positions.insert(index, ordinal);
        if !self.messages[index].1.trim_start().is_empty() {
            self.assistant_output = Some(index);
        } else if self.assistant_output == Some(index) {
            self.assistant_output = None;
        }
        if streaming {
            self.active_message = Some(index);
            self.published_message_bytes = self.messages[index].1.len();
        } else {
            self.completed_messages.insert(index);
            if self.active_message == Some(index) {
                self.active_message = None;
            }
        }
        self.meaningful_progress = true;
        Ok(())
    }

    pub(super) fn pending_message_text(&self) -> Option<Value> {
        let index = self.active_message?;
        let (_, text) = self.messages.get(index)?;
        (text.len() > self.published_message_bytes).then(|| {
            json!({
                "id":format!("assistant:{}:message:{index}", self.nonce),
                "type":"assistant_message","text":text,
            })
        })
    }

    pub(super) fn message_pair(
        &self,
        index: usize,
        ordinal: i64,
        now: &str,
        streaming: bool,
    ) -> Option<[(&'static str, Value); 2]> {
        let (native, text) = self.messages.get(index)?;
        let job = self.job;
        let id = format!("{}:message:{index}", self.nonce);
        let message = json!({
            "id":id,"threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],
            "role":"assistant","text":text,"createdBy":"agent","creationSource":"provider",
            "attachments":[],"streaming":streaming,"createdAt":self.started.as_deref().unwrap_or(now),"updatedAt":now
        });
        let item = json!({
            "id":format!("assistant:{id}"),"type":"assistant_message","messageId":id,
            "threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],"providerThreadId":job.run["providerThreadId"],
            "providerTurnId":self.local_turn_id(),"nativeItemRef":null,"nativeItemId":native,"parentItemId":null,
            "ordinal":ordinal,"status":if streaming {"running"} else {"completed"},"title":null,
            "startedAt":self.started,"completedAt":(!streaming).then_some(now),"updatedAt":now,
            "text":text,"attachments":[],"streaming":streaming
        });
        Some([("message.updated", message), ("turn-item.updated", item)])
    }
}
