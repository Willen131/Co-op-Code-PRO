//! Snapshot both views in one transaction. Stopped turns can also drain buffered text.
use super::*;

fn turn_usage_snapshot(progress: &crate::provider_execution::compaction::Progress) -> Value {
    let mut usage = progress.turn_usage();
    // The ledger emits otherUsage only for a complete native child pair.
    if let Some(child) = progress.ledger.other
        && let Some(other) = usage.get_mut("otherUsage")
    {
        if let Some(read) = child.cached_input_tokens {
            other["cachedInputTokens"] = json!(read);
        }
        if let Some(created) = child.cache_creation_tokens {
            other["cacheCreationTokens"] = json!(created);
        }
    }
    usage
}

impl Turn<'_> {
    pub(super) fn usage_model(&self) -> Option<&str> {
        self.compaction
            .ledger
            .models
            .last()
            .map(String::as_str)
            .or_else(|| self.job.effective_selection()["model"].as_str())
            .map(str::trim)
            .filter(|model| !model.is_empty())
    }

    pub(super) fn provider_turn(&self, id: String, status: &str, now: &str) -> Value {
        let job = self.job;
        let native = self
            .turn_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|tid| json!({"driver":job.driver,"nativeId":tid,"strength":"strong"}));
        let mut turn = json!({
            "id":id,"providerThreadId":job.run["providerThreadId"],
            "nodeId":job.node["id"],"runAttemptId":job.attempt["id"],"nativeTurnRef":native,
            "ordinal":job.run["ordinal"].as_u64().unwrap_or(1).max(1),"status":status,
            "startedAt":self.started,"completedAt":(status != "running").then_some(now)
        });
        if let Some(model) = self.usage_model() {
            turn["model"] = json!(model);
        }
        if let Some(mut tokens) = self.compaction.token_usage(now) {
            self.timing.write(&mut tokens, status != "running");
            turn["tokenUsage"] = tokens;
        }
        if self.compaction.has_turn_usage() || self.timing.observed() {
            let mut usage = turn_usage_snapshot(&self.compaction);
            self.timing.write(&mut usage, status != "running");
            turn["turnTokenUsage"] = usage;
        }
        turn
    }

    fn usage_snapshot(
        &mut self,
        interrupted: bool,
        pending: Vec<Value>,
    ) -> Result<Option<CommitCommandInput>, RuntimeError> {
        let Some(id) = self.local_turn_id() else {
            return Ok(None);
        };
        let job = self.job;
        let mut patch = self.compaction.context_patch();
        let sparse = patch["usedTokens"].is_null();
        if !sparse && let Some(model) = self.usage_model() {
            patch["model"] = json!(model);
        }
        let only_context = pending.is_empty()
            && !self.compaction.has_turn_usage()
            && !self.timing.observed()
            && !(interrupted && self.compaction.completed);
        if only_context && patch.as_object().is_none_or(|fields| fields.is_empty()) {
            return Ok(None);
        }
        let now: Option<String> = self
            .sink
            .kernel()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT CASE WHEN ?1 OR EXISTS(
                       SELECT 1 FROM orchestration_v2_projection_provider_threads
                       WHERE thread_id=?2 AND provider_thread_id=?3
                         AND json_type(payload_json,'$.contextUsage.usedTokens')='integer')
                     THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END",
                    (
                        !sparse || !only_context,
                        &job.thread,
                        job.run["providerThreadId"].as_str(),
                    ),
                    |r| r.get(0),
                )?)
            })
            .map_err(error)?;
        let Some(now) = now else { return Ok(None) };
        let provider = json!({
            "id":job.run["providerThreadId"],
            "contextUsage":patch,
            "compacted":self.compaction.completed
        });
        let status = if interrupted {
            "interrupted"
        } else {
            "running"
        };
        let turn = self.provider_turn(id, status, &now);
        Ok(Some(
            self.batch(
                "usage",
                now,
                [
                    ("provider-turn.updated", turn),
                    ("provider-thread.updated", provider),
                ]
                .into_iter()
                .chain(pending.into_iter().map(|item| ("turn-item.updated", item))),
            ),
        ))
    }

    pub(crate) async fn publish_usage(&mut self, force: bool) -> ExecResult {
        if self.compaction.has_usage() {
            self.job.watchdog.touch_activity();
        }
        let Some(reading) = self.compaction.due(force) else {
            return Ok(());
        };
        let Some(mut input) = self
            .usage_snapshot(false, Vec::new())
            .map_err(|_| "cannot read provider usage")?
        else {
            return Ok(());
        };
        input.command_type = "provider.live-usage".into();
        self.sink
            .commit_command(input)
            .await
            .map_err(|_| "cannot persist provider usage")?;
        self.compaction.mark_published(reading);
        Ok(())
    }

    pub(super) async fn stopped_usage(&mut self) -> Result<bool, RuntimeError> {
        let status = self
            .sink
            .kernel()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT (SELECT status FROM orchestration_v2_projection_runs
                 WHERE thread_id=?1 AND run_id=?2)",
                    (&self.job.thread, self.job.run["id"].as_str()),
                    |r| r.get::<_, Option<String>>(0),
                )?)
            })
            .map_err(error)?;
        if status.as_deref() == Some("interrupted") {
            let pending: Vec<_> = self
                .pending_message_text()
                .into_iter()
                .chain(self.slots.pending_text())
                .collect();
            if (self.compaction.has_usage()
                || self.timing.observed()
                || self.compaction.completed
                || !pending.is_empty())
                && let Some(input) = self.usage_snapshot(true, pending)?
            {
                self.sink.merge_interrupted_usage(input).await?;
            }
        }
        Ok(matches!(
            status.as_deref(),
            Some("interrupted" | "cancelled")
        ))
    }
}
