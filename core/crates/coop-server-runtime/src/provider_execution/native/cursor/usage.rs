use super::{Result, TokenBreakdown, Turn, Value};
use crate::provider_execution::compaction::Progress;
use std::collections::HashMap;

fn positive(data: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| data[*key].as_u64().filter(|n| *n > 0))
}

fn context_limit(data: &Value) -> Option<u64> {
    positive(
        data,
        &[
            "contextWindow",
            "contextWindowTokens",
            "context_window",
            "context_window_tokens",
            "contextWindowSize",
        ],
    )
}

pub(super) fn counts(usage: &Value) -> (Option<u64>, Option<u64>, TokenBreakdown) {
    let mut breakdown = TokenBreakdown::parse(usage);
    // Cursor's camelCase totals already include cached tokens. Anthropic's
    // input_tokens counts only the uncached portion of this request.
    if let Some(fresh) = usage["input_tokens"].as_u64()
        && !usage["inputTokens"].is_u64()
    {
        let read = usage["cache_read_input_tokens"]
            .as_u64()
            .or_else(|| usage["cache_read"].as_u64());
        let created = usage["cache_creation_input_tokens"]
            .as_u64()
            .or_else(|| usage["cache_creation"].as_u64());
        breakdown.cached_input_tokens = read.or(breakdown.cached_input_tokens);
        breakdown.cache_creation_tokens = created.or(breakdown.cache_creation_tokens);
        breakdown.input_tokens = fresh
            .checked_add(read.unwrap_or_default())
            .and_then(|value| value.checked_add(created.unwrap_or_default()));
    }
    let used = positive(
        usage,
        &[
            "usedTokens",
            "contextTokens",
            "used_tokens",
            "totalTokens",
            "total_tokens",
        ],
    )
    .or_else(|| {
        breakdown
            .input_tokens?
            .checked_add(breakdown.output_tokens.unwrap_or_default())
    });
    let limit = context_limit(usage).or_else(|| positive(usage, &["maxTokens"]));
    (used, limit, breakdown)
}

#[derive(Default)]
pub(super) struct Meter {
    active: Option<String>,
    messages: HashMap<String, TokenBreakdown>,
    total: TokenBreakdown,
}

impl Meter {
    // Only a distinct request ID establishes a new charge. A streamed message,
    // assistant echo and terminal snapshot can all carry the same counters.
    fn revise(&mut self, id: &str, next: TokenBreakdown) -> Result<TokenBreakdown> {
        if id.len() > 1024 || (self.messages.len() >= 16_384 && !self.messages.contains_key(id)) {
            return Err("Cursor usage identifier limit exceeded".into());
        }
        let current = self.messages.entry(id.to_owned()).or_default();
        let previous = *current;
        current.merge(next);
        for (total, before, after) in [
            (
                &mut self.total.input_tokens,
                previous.input_tokens,
                current.input_tokens,
            ),
            (
                &mut self.total.output_tokens,
                previous.output_tokens,
                current.output_tokens,
            ),
            (
                &mut self.total.cached_input_tokens,
                previous.cached_input_tokens,
                current.cached_input_tokens,
            ),
            (
                &mut self.total.cache_creation_tokens,
                previous.cache_creation_tokens,
                current.cache_creation_tokens,
            ),
            (
                &mut self.total.reasoning_output_tokens,
                previous.reasoning_output_tokens,
                current.reasoning_output_tokens,
            ),
        ] {
            if let Some(count) = after {
                *total = Some(
                    total
                        .unwrap_or_default()
                        .saturating_sub(before.unwrap_or_default())
                        .saturating_add(count),
                );
            }
        }
        Ok(*current)
    }

    pub(super) fn record(&mut self, progress: &mut Progress, frame: &Value) -> Result<bool> {
        let event = &frame["event"];
        let message = if frame["type"] == "stream_event" {
            &event["message"]
        } else {
            &frame["message"]
        };
        let terminal = matches!(frame["type"].as_str(), Some("result" | "error"));
        let id = message["id"]
            .as_str()
            .or_else(|| frame["message_id"].as_str())
            .filter(|id| !id.is_empty() && id.len() <= 1024);
        if event["type"] == "message_start" {
            self.active = id.map(str::to_owned);
        }
        let mut details = TokenBreakdown::default();
        let mut used = None;
        let mut limit = None;
        let mut explicit = None;
        for data in [frame, message, event, &frame["result"]] {
            limit = limit.or_else(|| context_limit(data));
            for key in ["usage", "tokenUsage", "token_usage"] {
                if let Some(value) = data.get(key).filter(|v| v.is_object()) {
                    let (reading, window, breakdown) = counts(value);
                    used = used.or(reading);
                    limit = limit.or(window);
                    explicit = explicit.or_else(|| {
                        positive(value, &["usedTokens", "contextTokens", "used_tokens"])
                    });
                    details.merge(breakdown);
                }
            }
        }
        if limit.is_none() && used.is_none() && details == TokenBreakdown::default() {
            return Ok(false);
        }
        let stream = frame["type"] == "stream_event";
        if terminal {
            if details != TokenBreakdown::default() {
                progress.record_turn_usage(details);
            }
            if !self.messages.is_empty() {
                // The final result aggregates requests, not the latest context.
                progress.record_usage(explicit, limit, TokenBreakdown::default());
                return Ok(true);
            }
        } else if let Some(id) = id
            .map(str::to_owned)
            .or_else(|| stream.then(|| self.active.clone()).flatten())
            && details != TokenBreakdown::default()
        {
            if !self.messages.contains_key(&id) {
                self.active = Some(id.clone());
                progress.reset_breakdown();
            }
            let current = self.revise(&id, details)?;
            progress.record_turn_usage(self.total);
            if self.active.as_deref() != Some(&id) {
                progress.record_usage(None, limit, TokenBreakdown::default());
                return Ok(true);
            }
            details = current;
            used = used.or_else(|| {
                current
                    .input_tokens?
                    .checked_add(current.output_tokens.unwrap_or_default())
            });
        }
        progress.record_usage(explicit.or(used), limit, details);
        Ok(true)
    }

    pub(super) async fn usage(&mut self, state: &mut Turn<'_>, frame: &Value) -> Result {
        if self.record(&mut state.compaction, frame)? {
            state.publish_usage(false).await?;
            state.evaluate_budget(None)?;
        }
        Ok(())
    }
}
